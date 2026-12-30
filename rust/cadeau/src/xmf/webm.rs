//! Reads the encoded frames of WebM files.

use core::fmt;
use std::ffi::{c_char, c_int, CStr, CString};
use std::path::Path;
use std::slice;
use std::time::Duration;

use xmf_sys::{
    XmfWebMFrame, XmfWebMReader, XmfWebMReader_Close, XmfWebMReader_GetDuration, XmfWebMReader_GetTrack,
    XmfWebMReader_GetTrackCount, XmfWebMReader_NextFrame, XmfWebMReader_Open, XmfWebMReader_Refresh,
    XmfWebMReader_Seek, XmfWebMTrackInfo, XMF_WEBM_CODEC_AV1, XMF_WEBM_CODEC_OPUS, XMF_WEBM_CODEC_VORBIS,
    XMF_WEBM_CODEC_VP8, XMF_WEBM_CODEC_VP9, XMF_WEBM_ERROR_ARGUMENT, XMF_WEBM_ERROR_INCOMPLETE_FILE,
    XMF_WEBM_ERROR_INVALID_FILE, XMF_WEBM_ERROR_OPEN, XMF_WEBM_ERROR_READ, XMF_WEBM_ERROR_WRITE, XMF_WEBM_KEY_FRAME,
    XMF_WEBM_VIDEO,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum WebmError {
    BadArgument,
    /// The file cannot be opened.
    Open,
    /// The file is not a WebM file, or it is damaged.
    InvalidFile,
    /// The file ends in the middle of its headers. If it is still being written, try again later.
    IncompleteFile,
    Read,
    Write,
    Unexpected,
}

impl std::error::Error for WebmError {}

impl fmt::Display for WebmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            WebmError::BadArgument => "bad argument",
            WebmError::Open => "failed to open the file",
            WebmError::InvalidFile => "the file is invalid or damaged",
            WebmError::IncompleteFile => "the headers of the file are incomplete",
            WebmError::Read => "failed to read the file",
            WebmError::Write => "failed to write the file",
            WebmError::Unexpected => "an unexpected error happened",
        })
    }
}

impl WebmError {
    /// Returns the value of a call that gives a negative number when it fails.
    fn check(result: c_int) -> Result<c_int, Self> {
        match result {
            0.. => Ok(result),
            XMF_WEBM_ERROR_ARGUMENT => Err(Self::BadArgument),
            XMF_WEBM_ERROR_OPEN => Err(Self::Open),
            XMF_WEBM_ERROR_INVALID_FILE => Err(Self::InvalidFile),
            XMF_WEBM_ERROR_INCOMPLETE_FILE => Err(Self::IncompleteFile),
            XMF_WEBM_ERROR_READ => Err(Self::Read),
            XMF_WEBM_ERROR_WRITE => Err(Self::Write),
            _ => Err(Self::Unexpected),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum WebmCodec {
    Vp8,
    Vp9,
    Av1,
    Opus,
    Vorbis,
    /// Another codec, with its name in the file.
    Other(String),
}

/// Settings of a track.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct WebmTrack {
    pub codec: WebmCodec,
    /// Data that the decoder needs before the first frame.
    pub codec_private: Vec<u8>,
    pub name: Option<String>,
    /// Language, such as `fr-CA` or `fre`. It is usually English when it is absent.
    pub language: Option<String>,
    /// Time between two frames, when it is constant and known.
    pub default_duration: Option<Duration>,
    pub kind: WebmTrackKind,
}

#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum WebmTrackKind {
    #[non_exhaustive]
    Video {
        width: u32,
        height: u32,
        /// Size at which players show the pictures, when it is not the same.
        display_size: Option<(u32, u32)>,
        /// Whether the colors use the full range, when it is known.
        is_full_range: Option<bool>,
    },
    #[non_exhaustive]
    Audio {
        sampling_frequency: f64,
        channels: u32,
        /// Sound to remove from the start.
        codec_delay: Duration,
        /// Sound to decode before it is right, after a seek.
        seek_pre_roll: Duration,
    },
}

/// Encoded frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct WebmFrame<'a> {
    /// Position of its track in [`WebmReader::tracks`].
    pub track: usize,
    pub time: Duration,
    /// How long it lasts, when it is known.
    pub duration: Option<Duration>,
    /// Whether decoding can start there.
    pub is_keyframe: bool,
    /// Nanoseconds to remove from the end of the decoded sound, or from its start if negative.
    pub discard_padding: i64,
    pub data: &'a [u8],
}

/// Reads the frames of a WebM file, from the start or from any time.
///
/// The file may be cut short, or be a recording that is still being written. It does not need an index.
#[derive(Debug)]
pub struct WebmReader {
    // INVARIANT: A valid pointer returned by `XmfWebMReader_Open`, which is owned.
    ptr: *mut XmfWebMReader,
    tracks: Vec<WebmTrack>,
}

// SAFETY: A reader can be used from any thread, by one at a time.
unsafe impl Send for WebmReader {}

impl WebmReader {
    /// Opens a file. Other programs can still write to it.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, WebmError> {
        let path = path.as_ref().to_str().and_then(|path| CString::new(path).ok());
        let path = path.ok_or(WebmError::BadArgument)?;
        let mut error = 0;
        // SAFETY: The path is a null-terminated string, and the error is writable.
        let ptr = unsafe { XmfWebMReader_Open(path.as_ptr(), &mut error) };
        if ptr.is_null() {
            WebmError::check(error)?;
            return Err(WebmError::Unexpected);
        }
        let mut reader = Self {
            ptr,
            tracks: Vec::new(),
        };
        // SAFETY: The reader is valid.
        let count = unsafe { XmfWebMReader_GetTrackCount(reader.ptr) };
        reader.tracks = (1..=count)
            .map(|number| reader.track(number))
            .collect::<Result<_, _>>()?;
        Ok(reader)
    }

    fn track(&self, number: u32) -> Result<WebmTrack, WebmError> {
        let mut info = XmfWebMTrackInfo::default();
        // SAFETY: The reader is valid, and the structure has its size.
        WebmError::check(unsafe { XmfWebMReader_GetTrack(self.ptr, number, &mut info) })?;

        // SAFETY: It is null, or a null-terminated string that lives as long as the reader.
        let codec_id = unsafe { text(info.codec_id) };
        // SAFETY: Same as above.
        let name = unsafe { text(info.name) };
        // SAFETY: Same as above.
        let language = unsafe { text(info.language) };
        let codec_private = if info.codec_private.is_null() {
            Vec::new()
        } else {
            // SAFETY: The data has this size, and lives as long as the reader.
            unsafe { slice::from_raw_parts(info.codec_private, info.codec_private_size) }.to_vec()
        };
        Ok(WebmTrack {
            codec: match info.codec {
                XMF_WEBM_CODEC_VP8 => WebmCodec::Vp8,
                XMF_WEBM_CODEC_VP9 => WebmCodec::Vp9,
                XMF_WEBM_CODEC_AV1 => WebmCodec::Av1,
                XMF_WEBM_CODEC_OPUS => WebmCodec::Opus,
                XMF_WEBM_CODEC_VORBIS => WebmCodec::Vorbis,
                _ => WebmCodec::Other(codec_id.unwrap_or_default()),
            },
            codec_private,
            name,
            language,
            default_duration: known_duration(info.default_duration),
            kind: if info.kind == XMF_WEBM_VIDEO {
                WebmTrackKind::Video {
                    width: info.width,
                    height: info.height,
                    display_size: (info.display_width > 0).then_some((info.display_width, info.display_height)),
                    is_full_range: (info.color_range > 0).then_some(info.color_range == 2),
                }
            } else {
                WebmTrackKind::Audio {
                    sampling_frequency: info.sampling_frequency,
                    channels: info.channels,
                    codec_delay: Duration::from_nanos(info.codec_delay),
                    seek_pre_roll: Duration::from_nanos(info.seek_pre_roll),
                }
            },
        })
    }

    /// Returns the video and audio tracks. Others are ignored.
    pub fn tracks(&self) -> &[WebmTrack] {
        &self.tracks
    }

    /// Returns the duration, or `None` if the file does not tell it, like a recording that is not finished.
    pub fn duration(&self) -> Option<Duration> {
        // SAFETY: The reader is valid.
        known_duration(unsafe { XmfWebMReader_GetDuration(self.ptr) })
    }

    /// Reads the next frame, or returns `None` at the end of the file. The frames are in the order of the file.
    ///
    /// After [`WebmError::InvalidFile`], the next call continues after the damaged part if it can be found, and otherwise
    /// returns `None`.
    pub fn next_frame(&mut self) -> Result<Option<WebmFrame<'_>>, WebmError> {
        let mut frame = XmfWebMFrame::default();
        // SAFETY: The reader is valid, and the structure has its size.
        if WebmError::check(unsafe { XmfWebMReader_NextFrame(self.ptr, &mut frame) })? == 0 {
            return Ok(None);
        }
        // SAFETY: The data has this size. It is valid until the next call, which needs this borrow of the reader to end.
        let data = unsafe { slice::from_raw_parts(frame.data, frame.size) };
        Ok(Some(WebmFrame {
            track: frame.track as usize - 1,
            time: Duration::from_nanos(frame.time),
            duration: known_duration(frame.duration),
            is_keyframe: frame.flags & XMF_WEBM_KEY_FRAME != 0,
            discard_padding: frame.discard_padding,
            data,
        }))
    }

    /// Moves to the last keyframe at or before `time`, or to the first one if they are all later, and returns its time.
    ///
    /// It is a keyframe of the first video track, or of the first audio track when there is no video. Without keyframes, this
    /// moves to the start and returns `None`.
    pub fn seek(&mut self, time: Duration) -> Result<Option<Duration>, WebmError> {
        let time = u64::try_from(time.as_nanos()).unwrap_or(u64::MAX);
        let mut key_time = 0;
        // SAFETY: The reader is valid, and the time is writable.
        let found = WebmError::check(unsafe { XmfWebMReader_Seek(self.ptr, time, &mut key_time) })?;
        Ok((found > 0).then_some(Duration::from_nanos(key_time)))
    }

    /// Looks for what was added to a file that is still being written, so that [`next_frame`](Self::next_frame) can return
    /// it. The position does not change.
    pub fn refresh(&mut self) -> Result<(), WebmError> {
        // SAFETY: The reader is valid.
        WebmError::check(unsafe { XmfWebMReader_Refresh(self.ptr) })?;
        Ok(())
    }
}

impl Drop for WebmReader {
    fn drop(&mut self) {
        // SAFETY: The reader is owned, and not used again.
        unsafe { XmfWebMReader_Close(self.ptr) };
    }
}

fn known_duration(nanoseconds: u64) -> Option<Duration> {
    (nanoseconds > 0).then_some(Duration::from_nanos(nanoseconds))
}

/// Copies a text. Characters that are not valid are replaced.
///
/// # Safety
///
/// `text` must be null or a null-terminated string.
unsafe fn text(text: *const c_char) -> Option<String> {
    if text.is_null() {
        return None;
    }
    // SAFETY: Same contract.
    Some(unsafe { CStr::from_ptr(text) }.to_string_lossy().into_owned())
}
