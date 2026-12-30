//! Reads and writes the encoded frames of WebM files.

use core::fmt;
use std::ffi::{c_char, c_int, CStr, CString};
use std::path::Path;
use std::time::Duration;
use std::{ptr, slice};

use xmf_sys::{
    XmfWebMFrame, XmfWebMReader, XmfWebMReader_Close, XmfWebMReader_GetDuration, XmfWebMReader_GetTrack,
    XmfWebMReader_GetTrackCount, XmfWebMReader_NextFrame, XmfWebMReader_Open, XmfWebMReader_Refresh,
    XmfWebMReader_Seek, XmfWebMTrackInfo, XmfWebMWriter, XmfWebMWriter_AddTrack, XmfWebMWriter_Finish,
    XmfWebMWriter_Free, XmfWebMWriter_New, XmfWebMWriter_SetBipBuffer, XmfWebMWriter_SetCuesRoom,
    XmfWebMWriter_SetFileName, XmfWebMWriter_WriteFrame, XMF_WEBM_AUDIO, XMF_WEBM_CODEC_AV1, XMF_WEBM_CODEC_OPUS,
    XMF_WEBM_CODEC_OTHER, XMF_WEBM_CODEC_VORBIS, XMF_WEBM_CODEC_VP8, XMF_WEBM_CODEC_VP9, XMF_WEBM_ERROR_ARGUMENT,
    XMF_WEBM_ERROR_INCOMPLETE_FILE, XMF_WEBM_ERROR_INVALID_FILE, XMF_WEBM_ERROR_NO_FRAME, XMF_WEBM_ERROR_OPEN,
    XMF_WEBM_ERROR_ORDER, XMF_WEBM_ERROR_READ, XMF_WEBM_ERROR_TOO_MUCH_WAITING, XMF_WEBM_ERROR_WRITE,
    XMF_WEBM_KEY_FRAME, XMF_WEBM_VIDEO,
};

use crate::xmf::bip_buffer::BipBuffer;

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
    /// The frame is older than the previous one of its track, or than the last picture. The next frames can
    /// still be written.
    Order,
    /// There is nothing to write.
    NoFrame,
    /// Too many frames wait for one of another track. The next frames can still be written.
    TooMuchWaiting,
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
            WebmError::Order => "the frame is older than the previous one, or than the last picture",
            WebmError::NoFrame => "there is no frame to write",
            WebmError::TooMuchWaiting => "too many frames wait for another track",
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
            XMF_WEBM_ERROR_ORDER => Err(Self::Order),
            XMF_WEBM_ERROR_NO_FRAME => Err(Self::NoFrame),
            XMF_WEBM_ERROR_TOO_MUCH_WAITING => Err(Self::TooMuchWaiting),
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
    ///
    /// To write, Opus and Vorbis need it, and it is made from the first frame for VP9 and AV1 when it is empty.
    pub codec_private: Vec<u8>,
    pub name: Option<String>,
    /// Language, such as `fr-CA` or `fre`. It is usually English when it is absent.
    pub language: Option<String>,
    /// Time between two frames, when it is constant and known.
    pub default_duration: Option<Duration>,
    pub kind: WebmTrackKind,
}

impl WebmTrack {
    /// Creates a video track.
    pub fn video(codec: WebmCodec, width: u32, height: u32) -> Self {
        let kind = WebmTrackKind::Video {
            width,
            height,
            display_size: None,
            colors: None,
        };
        Self::new(codec, kind)
    }

    /// Creates an audio track.
    pub fn audio(codec: WebmCodec, sampling_frequency: f64, channels: u32) -> Self {
        let kind = WebmTrackKind::Audio {
            sampling_frequency,
            channels,
            codec_delay: Duration::ZERO,
            seek_pre_roll: Duration::ZERO,
        };
        Self::new(codec, kind)
    }

    fn new(codec: WebmCodec, kind: WebmTrackKind) -> Self {
        Self {
            codec,
            codec_private: Vec::new(),
            name: None,
            language: None,
            default_duration: None,
            kind,
        }
    }

    /// Sets the colors of a video track. Without them, players guess. Does nothing for an audio track.
    #[must_use]
    pub fn with_colors(mut self, new: WebmColors) -> Self {
        if let WebmTrackKind::Video { colors, .. } = &mut self.kind {
            *colors = Some(new);
        }
        self
    }
}

/// Colors of a video track, as codes of ITU-T H.273 where 2 means unknown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WebmColors {
    pub primaries: u32,
    pub transfer: u32,
    pub matrix: u32,
    /// Whether the colors use the full range, when it is known.
    pub is_full_range: Option<bool>,
}

impl WebmColors {
    /// Those of the recorder: BT.709 with the transfer function of sRGB, and the full range.
    pub const RECORDER: Self = Self {
        primaries: 1,
        transfer: 13,
        matrix: 1,
        is_full_range: Some(true),
    };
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
        /// Colors, when they are known.
        colors: Option<WebmColors>,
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

impl<'a> WebmFrame<'a> {
    /// Creates a frame that is not a keyframe, for the track at a position in [`WebmReader::tracks`].
    pub fn new(track: usize, time: Duration, data: &'a [u8]) -> Self {
        Self {
            track,
            time,
            duration: None,
            is_keyframe: false,
            discard_padding: 0,
            data,
        }
    }

    /// Tells whether decoding can start there. It does not matter for sound.
    #[must_use]
    pub fn with_keyframe(mut self, is_keyframe: bool) -> Self {
        self.is_keyframe = is_keyframe;
        self
    }

    /// Tells how long the frame lasts.
    #[must_use]
    pub fn with_duration(mut self, duration: Duration) -> Self {
        self.duration = Some(duration);
        self
    }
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
                    colors: colors(&info),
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
        let mut key_time = 0;
        // SAFETY: The reader is valid, and the time is writable.
        let found = WebmError::check(unsafe { XmfWebMReader_Seek(self.ptr, nanoseconds(time), &mut key_time) })?;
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

/// Writes encoded frames to a WebM file or stream, such as those of [`VpxEncoder`](crate::xmf::vpx::VpxEncoder).
///
/// Without [`finish`](Self::finish), the last frames can be missing from the file, and so are its duration and its index.
/// [`webm_remux`](crate::xmf::muxer::webm_remux) can add these.
#[derive(Debug)]
pub struct WebmWriter {
    // INVARIANT: A valid pointer returned by `XmfWebMWriter_New`, which is owned.
    ptr: *mut XmfWebMWriter,
}

// SAFETY: A writer can be used from any thread, by one at a time.
unsafe impl Send for WebmWriter {}

impl WebmWriter {
    /// Writes to a file. It is created with the first frame, and replaces an existing one.
    pub fn to_file(path: impl AsRef<Path>) -> Result<Self, WebmError> {
        let path = path.as_ref().to_str().and_then(|path| CString::new(path).ok());
        let path = path.ok_or(WebmError::BadArgument)?;
        let writer = Self::new()?;
        // SAFETY: The writer is valid, and the path is a null-terminated string.
        WebmError::check(unsafe { XmfWebMWriter_SetFileName(writer.ptr, path.as_ptr()) })?;
        Ok(writer)
    }

    /// Writes a live stream to a buffer. It has no duration.
    pub fn to_buffer(buffer: &BipBuffer) -> Result<Self, WebmError> {
        let writer = Self::new()?;
        // SAFETY: Both are valid. The writer keeps its own access to the buffer.
        WebmError::check(unsafe { XmfWebMWriter_SetBipBuffer(writer.ptr, buffer.as_ptr()) })?;
        Ok(writer)
    }

    fn new() -> Result<Self, WebmError> {
        // SAFETY: FFI call with no outstanding precondition.
        let ptr = unsafe { XmfWebMWriter_New() };
        if ptr.is_null() {
            return Err(WebmError::Unexpected);
        }
        Ok(Self { ptr })
    }

    /// Keeps room at the start of the file for the index of the keyframes, in bytes, up to 16 MiB. 65536 is a good value.
    ///
    /// Players can then seek as soon as they have the start of the file, for instance over HTTP.
    pub fn set_cues_room(&mut self, size: u32) -> Result<(), WebmError> {
        // SAFETY: The writer is valid.
        WebmError::check(unsafe { XmfWebMWriter_SetCuesRoom(self.ptr, size) })?;
        Ok(())
    }

    /// Adds a track, and returns its position for [`WebmFrame::track`]. This is only possible before the first frame.
    ///
    /// When `codec_private` is empty, the frames of other tracks wait in memory for the first one of this track: for a second at
    /// most with VP9, and without limit with AV1.
    pub fn add_track(&mut self, track: &WebmTrack) -> Result<usize, WebmError> {
        let to_text = |text: &str| CString::new(text).map_err(|_| WebmError::BadArgument);
        let name = track.name.as_deref().map(to_text).transpose()?;
        let language = track.language.as_deref().map(to_text).transpose()?;
        let codec_id = match &track.codec {
            WebmCodec::Other(id) => Some(to_text(id)?),
            _ => None,
        };
        let text = |text: &Option<CString>| text.as_ref().map_or(ptr::null(), |text| text.as_ptr());

        let mut info = XmfWebMTrackInfo {
            codec: match track.codec {
                WebmCodec::Vp8 => XMF_WEBM_CODEC_VP8,
                WebmCodec::Vp9 => XMF_WEBM_CODEC_VP9,
                WebmCodec::Av1 => XMF_WEBM_CODEC_AV1,
                WebmCodec::Opus => XMF_WEBM_CODEC_OPUS,
                WebmCodec::Vorbis => XMF_WEBM_CODEC_VORBIS,
                WebmCodec::Other(_) => XMF_WEBM_CODEC_OTHER,
            },
            default_duration: track.default_duration.map_or(0, nanoseconds),
            codec_private: track.codec_private.as_ptr(),
            codec_private_size: track.codec_private.len(),
            codec_id: text(&codec_id),
            name: text(&name),
            language: text(&language),
            ..XmfWebMTrackInfo::default()
        };
        match &track.kind {
            WebmTrackKind::Video {
                width,
                height,
                display_size,
                colors,
            } => {
                info.kind = XMF_WEBM_VIDEO;
                (info.width, info.height) = (*width, *height);
                (info.display_width, info.display_height) = display_size.unwrap_or_default();
                if let Some(colors) = colors {
                    info.color_primaries = colors.primaries;
                    info.color_transfer = colors.transfer;
                    info.color_matrix = colors.matrix;
                    info.color_range = colors.is_full_range.map_or(0, |is_full| if is_full { 2 } else { 1 });
                }
            }
            WebmTrackKind::Audio {
                sampling_frequency,
                channels,
                codec_delay,
                seek_pre_roll,
            } => {
                info.kind = XMF_WEBM_AUDIO;
                (info.sampling_frequency, info.channels) = (*sampling_frequency, *channels);
                (info.codec_delay, info.seek_pre_roll) = (nanoseconds(*codec_delay), nanoseconds(*seek_pre_roll));
            }
        }
        // SAFETY: The writer is valid. The structure has its size, and what it points to lives until the end of the call.
        let number = WebmError::check(unsafe { XmfWebMWriter_AddTrack(self.ptr, &info) })?;
        usize::try_from(number - 1).map_err(|_| WebmError::Unexpected)
    }

    /// Writes a frame.
    ///
    /// The frames of a track must come in the order of their times, or with the same time. A frame must not be older than
    /// the last picture either, or than the last frame when there is no video. Such a frame gives [`WebmError::Order`].
    ///
    /// The duration is only used for the duration of the file. Without it, the file ends when its last frame starts.
    pub fn write_frame(&mut self, frame: &WebmFrame<'_>) -> Result<(), WebmError> {
        let track = u32::try_from(frame.track).ok().and_then(|track| track.checked_add(1));
        let raw = XmfWebMFrame {
            track: track.ok_or(WebmError::BadArgument)?,
            flags: if frame.is_keyframe { XMF_WEBM_KEY_FRAME } else { 0 },
            time: nanoseconds(frame.time),
            duration: frame.duration.map_or(0, nanoseconds),
            discard_padding: frame.discard_padding,
            data: frame.data.as_ptr(),
            size: frame.data.len(),
            ..XmfWebMFrame::default()
        };
        // SAFETY: The writer is valid. The structure has its size, and the data lives until the end of the call.
        WebmError::check(unsafe { XmfWebMWriter_WriteFrame(self.ptr, &raw) })?;
        Ok(())
    }

    /// Completes and closes the output.
    pub fn finish(self) -> Result<(), WebmError> {
        // SAFETY: The writer is valid.
        WebmError::check(unsafe { XmfWebMWriter_Finish(self.ptr) })?;
        Ok(())
    }
}

impl Drop for WebmWriter {
    fn drop(&mut self) {
        // SAFETY: The writer is owned, and not used again.
        unsafe { XmfWebMWriter_Free(self.ptr) };
    }
}

fn colors(info: &XmfWebMTrackInfo) -> Option<WebmColors> {
    let codes = [
        info.color_primaries,
        info.color_transfer,
        info.color_matrix,
        info.color_range,
    ];
    (codes != [0; 4]).then_some(WebmColors {
        primaries: info.color_primaries,
        transfer: info.color_transfer,
        matrix: info.color_matrix,
        is_full_range: (info.color_range > 0).then_some(info.color_range == 2),
    })
}

/// Returns the largest value for times of more than 584 years.
fn nanoseconds(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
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
