//! Reads and writes the encoded frames of WebM files.

use core::fmt;
use std::ffi::{c_char, c_int, CStr, CString};
use std::path::Path;
use std::time::Duration;
use std::{ptr, slice};

use xmf_sys::{
    XmfWebMAttachment, XmfWebMChapter, XmfWebMFrame, XmfWebMReader, XmfWebMReader_AddKey, XmfWebMReader_Close,
    XmfWebMReader_GetAttachment, XmfWebMReader_GetAttachmentCount, XmfWebMReader_GetChapter,
    XmfWebMReader_GetChapterCount, XmfWebMReader_GetDuration, XmfWebMReader_GetKeyId, XmfWebMReader_GetTag,
    XmfWebMReader_GetTagCount, XmfWebMReader_GetTrack, XmfWebMReader_GetTrackCount, XmfWebMReader_NextFrame,
    XmfWebMReader_Open, XmfWebMReader_ReadAttachment, XmfWebMReader_Refresh, XmfWebMReader_Seek,
    XmfWebMReader_SetTrackEnabled, XmfWebMTag, XmfWebMTrackInfo, XmfWebMWriter, XmfWebMWriter_AddChapter,
    XmfWebMWriter_AddTag, XmfWebMWriter_AddTrack, XmfWebMWriter_Finish, XmfWebMWriter_Free, XmfWebMWriter_New,
    XmfWebMWriter_SetBipBuffer, XmfWebMWriter_SetCuesRoom, XmfWebMWriter_SetFileName, XmfWebMWriter_WriteFrame,
    XmfWebMWriter_WriteText, XMF_WEBM_AUDIO, XMF_WEBM_CODEC_AV1, XMF_WEBM_CODEC_CAPTIONS, XMF_WEBM_CODEC_DESCRIPTIONS,
    XMF_WEBM_CODEC_H264, XMF_WEBM_CODEC_METADATA, XMF_WEBM_CODEC_OPUS, XMF_WEBM_CODEC_OTHER, XMF_WEBM_CODEC_SRT,
    XMF_WEBM_CODEC_SUBTITLES, XMF_WEBM_CODEC_VORBIS, XMF_WEBM_CODEC_VP8, XMF_WEBM_CODEC_VP9,
    XMF_WEBM_ENCODING_ENCRYPTED, XMF_WEBM_ENCODING_NONE, XMF_WEBM_ERROR_ARGUMENT, XMF_WEBM_ERROR_CANCELLED,
    XMF_WEBM_ERROR_DIFFERENT_AUDIO, XMF_WEBM_ERROR_DIFFERENT_KEY, XMF_WEBM_ERROR_DIFFERENT_VIDEO,
    XMF_WEBM_ERROR_ENCODED, XMF_WEBM_ERROR_INCOMPLETE_FILE, XMF_WEBM_ERROR_INVALID_FILE, XMF_WEBM_ERROR_NOTHING,
    XMF_WEBM_ERROR_NOT_HIDDEN, XMF_WEBM_ERROR_NO_FRAME, XMF_WEBM_ERROR_NO_ROOM, XMF_WEBM_ERROR_NO_VIDEO,
    XMF_WEBM_ERROR_OPEN, XMF_WEBM_ERROR_ORDER, XMF_WEBM_ERROR_READ, XMF_WEBM_ERROR_SIGNATURE,
    XMF_WEBM_ERROR_TOO_MUCH_WAITING, XMF_WEBM_ERROR_TRACK, XMF_WEBM_ERROR_UNSUPPORTED, XMF_WEBM_ERROR_WRITE,
    XMF_WEBM_ERROR_WRONG_KEY, XMF_WEBM_KEY_FRAME, XMF_WEBM_TAG_NOT_DEFAULT, XMF_WEBM_TEXT, XMF_WEBM_TRACK_DISABLED,
    XMF_WEBM_TRACK_FORCED, XMF_WEBM_TRACK_INTERLACED, XMF_WEBM_TRACK_NOT_DEFAULT, XMF_WEBM_TRACK_TRANSPARENT,
    XMF_WEBM_VIDEO,
};

use crate::xmf::bip_buffer::BipBuffer;
use crate::xmf::encryption::EncryptionKey;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum WebmError {
    BadArgument,
    /// The file cannot be opened.
    Open,
    /// The file does not have the right format, or it is damaged.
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
    /// The frame is compressed or encrypted. See [`WebmTrack::encoding`].
    Encoded,
    /// There is nothing to copy.
    Nothing,
    /// The video tracks are too different to be joined.
    DifferentVideo,
    /// The audio tracks are too different to be joined.
    DifferentAudio,
    /// The file has no video.
    NoVideo,
    /// The key is not the one of the file.
    WrongKey,
    /// The files do not have the same key, or only one of them is encrypted.
    DifferentKey,
    /// The library was built without this function.
    Unsupported,
    /// The output cannot have one of the video or audio tracks.
    Track,
    /// The application cancelled the work.
    Cancelled,
    /// An area is not black in the copy, some sound is not silent, or the list of the events has something else. The copy was removed.
    NotHidden,
    /// The file is not signed, was changed or is damaged, or another key signed it.
    Signature,
    /// The file has no room for the changes, or was not finished. A copy of it can be changed. See
    /// [`WebmChanges::apply`](crate::xmf::webm_edit::WebmChanges::apply).
    NoRoom,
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
            WebmError::Encoded => "the frame is compressed or encrypted",
            WebmError::Nothing => "there is nothing to copy",
            WebmError::DifferentVideo => "the video tracks are too different",
            WebmError::DifferentAudio => "the audio tracks are too different",
            WebmError::NoVideo => "the file has no video",
            WebmError::WrongKey => "the key is not the one of the file",
            WebmError::DifferentKey => "the files are not encrypted with the same key",
            WebmError::Unsupported => "the library was built without this function",
            WebmError::Track => "the output cannot have one of the tracks",
            WebmError::Cancelled => "the work was cancelled",
            WebmError::NotHidden => "an area, some sound or a text is not hidden in the copy",
            WebmError::Signature => "the file is not signed with this key, or was changed",
            WebmError::NoRoom => "the file has no room for the changes, or was not finished",
            WebmError::Unexpected => "an unexpected error happened",
        })
    }
}

impl WebmError {
    /// Returns the value of a call that gives a negative number when it fails.
    pub(super) fn check(result: c_int) -> Result<c_int, Self> {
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
            XMF_WEBM_ERROR_ENCODED => Err(Self::Encoded),
            XMF_WEBM_ERROR_NOTHING => Err(Self::Nothing),
            XMF_WEBM_ERROR_DIFFERENT_VIDEO => Err(Self::DifferentVideo),
            XMF_WEBM_ERROR_DIFFERENT_AUDIO => Err(Self::DifferentAudio),
            XMF_WEBM_ERROR_NO_VIDEO => Err(Self::NoVideo),
            XMF_WEBM_ERROR_WRONG_KEY => Err(Self::WrongKey),
            XMF_WEBM_ERROR_DIFFERENT_KEY => Err(Self::DifferentKey),
            XMF_WEBM_ERROR_UNSUPPORTED => Err(Self::Unsupported),
            XMF_WEBM_ERROR_TRACK => Err(Self::Track),
            XMF_WEBM_ERROR_CANCELLED => Err(Self::Cancelled),
            XMF_WEBM_ERROR_NOT_HIDDEN => Err(Self::NotHidden),
            XMF_WEBM_ERROR_SIGNATURE => Err(Self::Signature),
            XMF_WEBM_ERROR_NO_ROOM => Err(Self::NoRoom),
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
    /// WebVTT text to show on the picture, for people who do not know the language.
    Subtitles,
    /// WebVTT text to show on the picture, for people who cannot hear the sound.
    Captions,
    /// WebVTT text that describes the picture, to be read aloud.
    Descriptions,
    /// WebVTT text for programs, such as the events of a recording. Players do not show it.
    Metadata,
    /// Frames with start codes, and with their parameter sets before the key frames.
    ///
    /// [`Mp4Reader`](crate::xmf::mp4::Mp4Reader) has them, and [`WebmReader`] for Matroska files (`.mkv`). They cannot be written
    /// to WebM files.
    H264,
    /// Subtitles of Matroska files (`.mkv`), in the format of SRT files: their frames only have text, with tags such as `<i>`. They
    /// cannot be written to WebM files.
    Srt,
    /// Another codec, with its name in the file.
    Other(String),
}

/// Why the frames of a track cannot be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum WebmEncoding {
    /// They are compressed, or stored in an unknown way. This is only possible in Matroska files.
    Compressed,
    /// They are encrypted. [`WebmReader::add_key`] can give their key.
    Encrypted,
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
    /// Whether the track is meant to be used.
    pub is_enabled: bool,
    /// Whether players can choose this track by themselves.
    pub is_default: bool,
    /// Whether these are subtitles to show even when the user did not ask for them.
    pub is_forced: bool,
    pub kind: WebmTrackKind,
    /// When this is set, the frames of the track cannot be read, nor such a track written.
    pub encoding: Option<WebmEncoding>,
}

impl WebmTrack {
    /// Copies what a reader gave.
    ///
    /// # Safety
    ///
    /// The texts and the data of `info` must be valid.
    pub(super) unsafe fn from_info(info: &XmfWebMTrackInfo) -> Self {
        // SAFETY: It is null, or a null-terminated string.
        let codec_id = unsafe { text(info.codec_id) };
        // SAFETY: Same as above.
        let name = unsafe { text(info.name) };
        // SAFETY: Same as above.
        let language = unsafe { text(info.language) };
        let codec_private = if info.codec_private.is_null() {
            Vec::new()
        } else {
            // SAFETY: The data has this size.
            unsafe { slice::from_raw_parts(info.codec_private, info.codec_private_size) }.to_vec()
        };
        Self {
            codec: match info.codec {
                XMF_WEBM_CODEC_VP8 => WebmCodec::Vp8,
                XMF_WEBM_CODEC_VP9 => WebmCodec::Vp9,
                XMF_WEBM_CODEC_AV1 => WebmCodec::Av1,
                XMF_WEBM_CODEC_OPUS => WebmCodec::Opus,
                XMF_WEBM_CODEC_VORBIS => WebmCodec::Vorbis,
                XMF_WEBM_CODEC_SUBTITLES => WebmCodec::Subtitles,
                XMF_WEBM_CODEC_CAPTIONS => WebmCodec::Captions,
                XMF_WEBM_CODEC_DESCRIPTIONS => WebmCodec::Descriptions,
                XMF_WEBM_CODEC_METADATA => WebmCodec::Metadata,
                XMF_WEBM_CODEC_H264 => WebmCodec::H264,
                XMF_WEBM_CODEC_SRT => WebmCodec::Srt,
                _ => WebmCodec::Other(codec_id.unwrap_or_default()),
            },
            codec_private,
            name,
            language,
            default_duration: known_duration(info.default_duration),
            is_enabled: info.flags & XMF_WEBM_TRACK_DISABLED == 0,
            is_default: info.flags & XMF_WEBM_TRACK_NOT_DEFAULT == 0,
            is_forced: info.flags & XMF_WEBM_TRACK_FORCED != 0,
            kind: match info.kind {
                XMF_WEBM_VIDEO => WebmTrackKind::Video {
                    width: info.width,
                    height: info.height,
                    display_size: (info.display_width > 0).then_some((info.display_width, info.display_height)),
                    colors: colors(info),
                    is_interlaced: info.flags & XMF_WEBM_TRACK_INTERLACED != 0,
                    is_transparent: info.flags & XMF_WEBM_TRACK_TRANSPARENT != 0,
                },
                XMF_WEBM_TEXT => WebmTrackKind::Text,
                _ => WebmTrackKind::Audio {
                    sampling_frequency: info.sampling_frequency,
                    channels: info.channels,
                    codec_delay: Duration::from_nanos(info.codec_delay),
                    seek_pre_roll: Duration::from_nanos(info.seek_pre_roll),
                },
            },
            encoding: match info.encoding {
                XMF_WEBM_ENCODING_NONE => None,
                XMF_WEBM_ENCODING_ENCRYPTED => Some(WebmEncoding::Encrypted),
                _ => Some(WebmEncoding::Compressed),
            },
        }
    }

    /// Creates a video track.
    pub fn video(codec: WebmCodec, width: u32, height: u32) -> Self {
        let kind = WebmTrackKind::Video {
            width,
            height,
            display_size: None,
            colors: None,
            is_interlaced: false,
            is_transparent: false,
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

    /// Creates a text track, such as [`WebmCodec::Metadata`] for events. See [`WebmCue`].
    pub fn text(codec: WebmCodec) -> Self {
        Self::new(codec, WebmTrackKind::Text)
    }

    fn new(codec: WebmCodec, kind: WebmTrackKind) -> Self {
        Self {
            codec,
            codec_private: Vec::new(),
            name: None,
            language: None,
            default_duration: None,
            is_enabled: true,
            is_default: true,
            is_forced: false,
            kind,
            encoding: None,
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

    /// Tells that the pictures of a VP8 or VP9 track have transparency: see [`WebmFrame::alpha`]. Does nothing for the other kinds.
    #[must_use]
    pub fn with_transparency(mut self) -> Self {
        if let WebmTrackKind::Video { is_transparent, .. } = &mut self.kind {
            *is_transparent = true;
        }
        self
    }
}

/// Colors of a video track, as codes of ITU-T H.273 where 2 means unknown.
///
/// Set all of them, or none: with only some, Chrome and Edge can stop after the first picture.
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
        is_interlaced: bool,
        /// Whether the pictures have transparency: see [`WebmFrame::alpha`].
        is_transparent: bool,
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
    Text,
}

/// Content of a frame of a text track.
///
/// In subtitles and captions, players take `&` and `<` as the start of WebVTT markup: write `&amp;` and `&lt;`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct WebmCue<'a> {
    /// Name of the cue, usually empty.
    pub identifier: &'a str,
    /// WebVTT settings that place the text on the picture, such as `line:0`, usually empty.
    pub settings: &'a str,
    pub text: &'a str,
}

impl<'a> WebmCue<'a> {
    /// Reads the data of a frame. Returns `None` if it is not a cue in UTF-8.
    pub fn parse(data: &'a [u8]) -> Option<Self> {
        fn split_line(text: &str) -> Option<(&str, &str)> {
            let (line, rest) = text.split_at(text.find(['\r', '\n'])?);
            Some((line, rest.strip_prefix("\r\n").or_else(|| rest.get(1..))?))
        }
        let (identifier, rest) = split_line(std::str::from_utf8(data).ok()?)?;
        let (settings, text) = split_line(rest)?;
        Some(Self {
            identifier,
            settings,
            text,
        })
    }
}

/// Named moment of a file, that players show as a mark to seek to.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct WebmChapter {
    pub start: Duration,
    /// End, or `None` if this is where the next chapter starts.
    pub end: Option<Duration>,
    pub title: Option<String>,
    /// Language of the title, such as `fr-CA` or `fre`. It is English when it is absent.
    pub language: Option<String>,
    /// Name for programs, such as the identifier of a [cue](WebmCue).
    pub id: Option<String>,
}

impl WebmChapter {
    pub fn new(start: Duration, title: &str) -> Self {
        Self {
            start,
            end: None,
            title: Some(title.to_owned()),
            language: None,
            id: None,
        }
    }

    /// Calls a function with the structure for C, whose texts live until the end of the call.
    pub(super) fn with_raw(&self, call: impl FnOnce(&XmfWebMChapter) -> c_int) -> Result<(), WebmError> {
        let title = self.title.as_deref().map(to_text).transpose()?;
        let language = self.language.as_deref().map(to_text).transpose()?;
        let id = self.id.as_deref().map(to_text).transpose()?;
        let raw = XmfWebMChapter {
            start: nanoseconds(self.start),
            end: self.end.map_or(0, nanoseconds),
            title: or_null(&title),
            language: or_null(&language),
            id: or_null(&id),
            ..XmfWebMChapter::default()
        };
        WebmError::check(call(&raw))?;
        Ok(())
    }
}

/// Name and value about a file or a track.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct WebmTag {
    /// Position of the track in [`WebmReader::tracks`], or `None` for the whole file.
    pub track: Option<usize>,
    /// Name, usually in capitals. Matroska defines some of them, such as `TITLE` and `COMMENT`.
    pub name: String,
    /// Value, which is empty when there is `data`, and only then.
    pub value: String,
    /// Value that is not a text.
    pub data: Vec<u8>,
    /// Language of the value, such as `fr-CA` or `fre`, when it is known.
    pub language: Option<String>,
    /// Whether this is the original one of the tags with this name, and not a translation for example.
    pub is_default: bool,
}

impl WebmTag {
    /// # Safety
    ///
    /// The structure must come from a reader that is still open and did not change.
    pub(crate) unsafe fn from_raw(tag: &XmfWebMTag) -> Self {
        let data = if tag.data.is_null() {
            Vec::new()
        } else {
            // SAFETY: The caller guarantees that the data has this size.
            unsafe { slice::from_raw_parts(tag.data, tag.data_size) }.to_vec()
        };
        Self {
            track: (tag.track as usize).checked_sub(1),
            // SAFETY: The caller guarantees that it is null, or a null-terminated string.
            name: unsafe { text(tag.name) }.unwrap_or_default(),
            // SAFETY: Same as above.
            value: unsafe { text(tag.value) }.unwrap_or_default(),
            data,
            // SAFETY: Same as above.
            language: unsafe { text(tag.language) },
            is_default: tag.flags & XMF_WEBM_TAG_NOT_DEFAULT == 0,
        }
    }
}

/// File that is inside a Matroska file (`.mkv`), such as a cover or a font.
///
/// Do not trust what is here, since it comes from the file. The name can be a path, such as `..\..\program.exe`: do not write to the
/// path that it gives, choose a name instead.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct WebmAttachment {
    pub name: Option<String>,
    /// Type of the content, such as `image/png`. The content can be something else.
    pub media_type: Option<String>,
    pub description: Option<String>,
    /// Bytes of the content.
    pub size: u64,
}

impl WebmTag {
    /// Creates a tag about the whole file.
    pub fn new(name: &str, value: &str) -> Self {
        Self {
            track: None,
            name: name.to_owned(),
            value: value.to_owned(),
            data: Vec::new(),
            language: None,
            is_default: true,
        }
    }

    /// Calls a function with the structure for C, whose values live until the end of the call.
    pub(super) fn with_raw(&self, call: impl FnOnce(&XmfWebMTag) -> c_int) -> Result<(), WebmError> {
        let (name, value) = (to_text(&self.name)?, to_text(&self.value)?);
        let language = self.language.as_deref().map(to_text).transpose()?;
        let raw = XmfWebMTag {
            track: self.track.map_or(Ok(0), track_number)?,
            name: name.as_ptr(),
            value: value.as_ptr(),
            language: or_null(&language),
            data: self.data.as_ptr(),
            data_size: self.data.len(),
            flags: if self.is_default { 0 } else { XMF_WEBM_TAG_NOT_DEFAULT },
            ..XmfWebMTag::default()
        };
        WebmError::check(call(&raw))?;
        Ok(())
    }
}

/// Encoded frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct WebmFrame<'a> {
    /// Position of its track in [`WebmReader::tracks`].
    pub track: usize,
    pub time: Duration,
    /// How long it lasts, when it is known. Most files only tell it for text.
    pub duration: Option<Duration>,
    /// Whether decoding can start there.
    pub is_keyframe: bool,
    /// Nanoseconds to remove from the end of the decoded sound, or from its start if negative.
    pub discard_padding: i64,
    pub data: &'a [u8],
    /// Transparency of a VP8 or VP9 picture, for [`VideoDecoder::decode_with_alpha`](crate::xmf::decoder::VideoDecoder::decode_with_alpha).
    /// This is another packet of the same codec, whose Y plane is the alpha.
    pub alpha: Option<&'a [u8]>,
}

impl<'a> WebmFrame<'a> {
    /// # Safety
    ///
    /// `frame` must come from a reader that does not change during `'a`.
    pub(super) unsafe fn from_raw(frame: &XmfWebMFrame) -> Self {
        Self {
            track: frame.track as usize - 1,
            time: Duration::from_nanos(frame.time),
            duration: known_duration(frame.duration),
            is_keyframe: frame.flags & XMF_WEBM_KEY_FRAME != 0,
            discard_padding: frame.discard_padding,
            // SAFETY: The data has this size, and the caller guarantees the rest.
            data: unsafe { slice::from_raw_parts(frame.data, frame.size) },
            // SAFETY: Same as above, when there is some.
            alpha: (!frame.alpha.is_null()).then(|| unsafe { slice::from_raw_parts(frame.alpha, frame.alpha_size) }),
        }
    }

    /// Creates a frame that is not a keyframe, for the track at a position in [`WebmReader::tracks`].
    pub fn new(track: usize, time: Duration, data: &'a [u8]) -> Self {
        Self {
            track,
            time,
            duration: None,
            is_keyframe: false,
            discard_padding: 0,
            data,
            alpha: None,
        }
    }

    /// Gives the transparency of the picture. The track must be [transparent](WebmTrack::with_transparency).
    #[must_use]
    pub fn with_alpha(mut self, alpha: Option<&'a [u8]>) -> Self {
        self.alpha = alpha;
        self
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
        reader.tracks = reader.read_tracks()?;
        Ok(reader)
    }

    fn read_tracks(&self) -> Result<Vec<WebmTrack>, WebmError> {
        // SAFETY: The reader is valid.
        let count = unsafe { XmfWebMReader_GetTrackCount(self.ptr) };
        (1..=count).map(|number| self.track(number)).collect()
    }

    fn track(&self, number: u32) -> Result<WebmTrack, WebmError> {
        let mut info = XmfWebMTrackInfo::default();
        // SAFETY: The reader is valid, and the structure has its size.
        WebmError::check(unsafe { XmfWebMReader_GetTrack(self.ptr, number, &mut info) })?;

        // SAFETY: The reader is valid, so what the structure points to is too.
        Ok(unsafe { WebmTrack::from_info(&info) })
    }

    /// Returns the video, audio and WebVTT tracks. Others are ignored.
    pub fn tracks(&self) -> &[WebmTrack] {
        &self.tracks
    }

    /// Returns the ID of the key of a track, or `None` if it is not encrypted. `track` is 1 for the first one of
    /// [`tracks`](Self::tracks).
    pub fn key_id(&self, track: u32) -> Result<Option<Vec<u8>>, WebmError> {
        let mut size = 0;
        // SAFETY: The reader is valid. A null pointer only asks for the size.
        WebmError::check(unsafe { XmfWebMReader_GetKeyId(self.ptr, track, ptr::null_mut(), &mut size) })?;
        let mut id = vec![0; usize::try_from(size).map_err(|_| WebmError::Unexpected)?];
        // SAFETY: The reader is valid, and there is room for this size.
        WebmError::check(unsafe { XmfWebMReader_GetKeyId(self.ptr, track, id.as_mut_ptr(), &mut size) })?;
        Ok(Some(id).filter(|id| !id.is_empty()))
    }

    /// Gives a key, so that [`next_frame`](Self::next_frame) decrypts the frames of the tracks that have it. Call it once for each key,
    /// and before the first frame. A second key with the same ID replaces the first one.
    ///
    /// This does not tell whether the key is right. [`next_frame`](Self::next_frame) does, with [`WebmError::WrongKey`]. In a file
    /// without video, a wrong key gives noise instead.
    pub fn add_key(&mut self, key: &EncryptionKey) -> Result<(), WebmError> {
        let (key, id, id_size) = key.as_raw();
        // SAFETY: The reader is valid, the key has 16 bytes, and the ID has this size.
        WebmError::check(unsafe { XmfWebMReader_AddKey(self.ptr, key, id, id_size) })?;
        self.tracks = self.read_tracks()?;
        Ok(())
    }

    /// Returns the duration, or `None` if the file does not tell it, like a recording that is not finished.
    pub fn duration(&self) -> Option<Duration> {
        // SAFETY: The reader is valid.
        known_duration(unsafe { XmfWebMReader_GetDuration(self.ptr) })
    }

    /// Returns the chapters.
    pub fn chapters(&self) -> Result<Vec<WebmChapter>, WebmError> {
        // SAFETY: The reader is valid.
        let count = unsafe { XmfWebMReader_GetChapterCount(self.ptr) };
        let get = |index| {
            let mut chapter = XmfWebMChapter::default();
            // SAFETY: The reader is valid, and the structure has its size.
            WebmError::check(unsafe { XmfWebMReader_GetChapter(self.ptr, index, &mut chapter) })?;
            Ok(WebmChapter {
                start: Duration::from_nanos(chapter.start),
                end: known_duration(chapter.end),
                // SAFETY: It is null, or a null-terminated string that lives until the reader changes.
                title: unsafe { text(chapter.title) },
                // SAFETY: Same as above.
                language: unsafe { text(chapter.language) },
                // SAFETY: Same as above.
                id: unsafe { text(chapter.id) },
            })
        };
        (0..count).map(get).collect()
    }

    /// Returns the tags of the file and of its tracks. Those about a chapter, or about another tag, are left out.
    pub fn tags(&self) -> Result<Vec<WebmTag>, WebmError> {
        // SAFETY: The reader is valid.
        let count = unsafe { XmfWebMReader_GetTagCount(self.ptr) };
        let get = |index| {
            let mut tag = XmfWebMTag::default();
            // SAFETY: The reader is valid, and the structure has its size.
            WebmError::check(unsafe { XmfWebMReader_GetTag(self.ptr, index, &mut tag) })?;
            // SAFETY: What the structure points to lives until the reader changes.
            Ok(unsafe { WebmTag::from_raw(&tag) })
        };
        (0..count).map(get).collect()
    }

    /// Returns the files that are inside this one. WebM files have none, but other Matroska files can.
    pub fn attachments(&self) -> Result<Vec<WebmAttachment>, WebmError> {
        // SAFETY: The reader is valid.
        let count = unsafe { XmfWebMReader_GetAttachmentCount(self.ptr) };
        let get = |index| {
            let mut attachment = XmfWebMAttachment::default();
            // SAFETY: The reader is valid, and the structure has its size.
            WebmError::check(unsafe { XmfWebMReader_GetAttachment(self.ptr, index, &mut attachment) })?;
            Ok(WebmAttachment {
                // SAFETY: It is null, or a null-terminated string that lives until the reader changes.
                name: unsafe { text(attachment.name) },
                // SAFETY: Same as above.
                media_type: unsafe { text(attachment.media_type) },
                // SAFETY: Same as above.
                description: unsafe { text(attachment.description) },
                size: attachment.size,
            })
        };
        (0..count).map(get).collect()
    }

    /// Reads a part of the file at a position in [`attachments`](Self::attachments), from `offset`.
    ///
    /// Returns how many bytes of `buffer` were filled. This is less than its size at the end of the content only, and 0 after it. The
    /// next frame stays the same.
    pub fn read_attachment(&mut self, index: usize, offset: u64, buffer: &mut [u8]) -> Result<usize, WebmError> {
        let index = u32::try_from(index).map_err(|_| WebmError::BadArgument)?;
        let mut count = 0;
        // SAFETY: The reader is valid, and the buffer has this size.
        let result = unsafe {
            XmfWebMReader_ReadAttachment(self.ptr, index, offset, buffer.as_mut_ptr(), buffer.len(), &mut count)
        };
        WebmError::check(result)?;
        Ok(count)
    }

    /// Skips the frames of the track at a position in [`tracks`](Self::tracks), or returns them again.
    ///
    /// The data of the skipped frames is not read. To look for a text in a file, disable the other tracks.
    pub fn set_track_enabled(&mut self, track: usize, is_enabled: bool) -> Result<(), WebmError> {
        // SAFETY: The reader is valid.
        WebmError::check(unsafe { XmfWebMReader_SetTrackEnabled(self.ptr, track_number(track)?, is_enabled) })?;
        Ok(())
    }

    /// Reads the next frame, or returns `None` at the end of the file. The frames are in the order of the file.
    ///
    /// After [`WebmError::Encoded`], the next call continues after the frame that is compressed or encrypted. To ignore such
    /// frames, [disable](Self::set_track_enabled) their track.
    ///
    /// After [`WebmError::InvalidFile`], the next call continues after the damaged part if it can be found, and otherwise
    /// returns `None`. After [`WebmError::Read`], it tries to read the same frame again.
    pub fn next_frame(&mut self) -> Result<Option<WebmFrame<'_>>, WebmError> {
        let mut frame = XmfWebMFrame::default();
        // SAFETY: The reader is valid, and the structure has its size.
        if WebmError::check(unsafe { XmfWebMReader_NextFrame(self.ptr, &mut frame) })? == 0 {
            return Ok(None);
        }
        // SAFETY: The frame is valid until the next call, which needs this borrow of the reader to end.
        Ok(Some(unsafe { WebmFrame::from_raw(&frame) }))
    }

    /// Moves to the last keyframe at or before `time`, or to the first one if they are all later, and returns its time.
    ///
    /// It is a keyframe of the first video track, or of the first audio track when there is no video. Without keyframes, this
    /// moves to the start and returns `None`. A text that started before the keyframe is not returned after this.
    pub fn seek(&mut self, time: Duration) -> Result<Option<Duration>, WebmError> {
        let mut key_time = 0;
        // SAFETY: The reader is valid, and the time is writable.
        let found = WebmError::check(unsafe { XmfWebMReader_Seek(self.ptr, nanoseconds(time), &mut key_time) })?;
        Ok((found > 0).then_some(Duration::from_nanos(key_time)))
    }

    /// Looks for what was added to a file that is still being written, so that [`next_frame`](Self::next_frame) can return
    /// it. The position does not change. The duration, the chapters and the tags can also change.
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
        if track.encoding.is_some() {
            return Err(WebmError::BadArgument);
        }
        let name = track.name.as_deref().map(to_text).transpose()?;
        let language = track.language.as_deref().map(to_text).transpose()?;
        let codec_id = match &track.codec {
            WebmCodec::Other(id) => Some(to_text(id)?),
            _ => None,
        };

        let mut info = XmfWebMTrackInfo {
            codec: match track.codec {
                WebmCodec::Vp8 => XMF_WEBM_CODEC_VP8,
                WebmCodec::Vp9 => XMF_WEBM_CODEC_VP9,
                WebmCodec::Av1 => XMF_WEBM_CODEC_AV1,
                WebmCodec::Opus => XMF_WEBM_CODEC_OPUS,
                WebmCodec::Vorbis => XMF_WEBM_CODEC_VORBIS,
                WebmCodec::Subtitles => XMF_WEBM_CODEC_SUBTITLES,
                WebmCodec::Captions => XMF_WEBM_CODEC_CAPTIONS,
                WebmCodec::Descriptions => XMF_WEBM_CODEC_DESCRIPTIONS,
                WebmCodec::Metadata => XMF_WEBM_CODEC_METADATA,
                WebmCodec::H264 => XMF_WEBM_CODEC_H264,
                WebmCodec::Srt => XMF_WEBM_CODEC_SRT,
                WebmCodec::Other(_) => XMF_WEBM_CODEC_OTHER,
            },
            default_duration: track.default_duration.map_or(0, nanoseconds),
            codec_private: track.codec_private.as_ptr(),
            codec_private_size: track.codec_private.len(),
            codec_id: or_null(&codec_id),
            name: or_null(&name),
            language: or_null(&language),
            ..XmfWebMTrackInfo::default()
        };
        let mut set = |flag, is_set| {
            if is_set {
                info.flags |= flag;
            }
        };
        set(XMF_WEBM_TRACK_DISABLED, !track.is_enabled);
        set(XMF_WEBM_TRACK_NOT_DEFAULT, !track.is_default);
        set(XMF_WEBM_TRACK_FORCED, track.is_forced);
        match &track.kind {
            WebmTrackKind::Video {
                width,
                height,
                display_size,
                colors,
                is_interlaced,
                is_transparent,
            } => {
                set(XMF_WEBM_TRACK_TRANSPARENT, *is_transparent);
                set(XMF_WEBM_TRACK_INTERLACED, *is_interlaced);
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
            WebmTrackKind::Text => info.kind = XMF_WEBM_TEXT,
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
    /// The duration is stored for text. For the other frames, it is only used for the duration of the file: without it, the
    /// file ends when its last frame starts.
    pub fn write_frame(&mut self, frame: &WebmFrame<'_>) -> Result<(), WebmError> {
        let raw = XmfWebMFrame {
            track: track_number(frame.track)?,
            flags: if frame.is_keyframe { XMF_WEBM_KEY_FRAME } else { 0 },
            time: nanoseconds(frame.time),
            duration: frame.duration.map_or(0, nanoseconds),
            discard_padding: frame.discard_padding,
            data: frame.data.as_ptr(),
            size: frame.data.len(),
            alpha: frame.alpha.map_or(ptr::null(), <[u8]>::as_ptr),
            alpha_size: frame.alpha.map_or(0, <[u8]>::len),
            ..XmfWebMFrame::default()
        };
        // SAFETY: The writer is valid. The structure has its size, and the data lives until the end of the call.
        WebmError::check(unsafe { XmfWebMWriter_WriteFrame(self.ptr, &raw) })?;
        Ok(())
    }

    /// Writes a text of the text track at a position in the file, with the same order as [`write_frame`](Self::write_frame).
    ///
    /// Without a duration, players may not show it. See [`WebmCue`] for the characters that need care.
    ///
    /// The texts of a track of metadata are events. A finished file also has a list of them at its end, for players: a program
    /// that changes the text of an event without making another file must change both.
    pub fn write_text(
        &mut self,
        track: usize,
        time: Duration,
        duration: Option<Duration>,
        text: &str,
    ) -> Result<(), WebmError> {
        let (track, text) = (track_number(track)?, to_text(text)?);
        let (time, duration) = (nanoseconds(time), duration.map_or(0, nanoseconds));
        // SAFETY: The writer is valid, and the text is a null-terminated string.
        WebmError::check(unsafe { XmfWebMWriter_WriteText(self.ptr, track, time, duration, text.as_ptr()) })?;
        Ok(())
    }

    /// Adds a chapter, at any time and in any order.
    ///
    /// They are written by [`finish`](Self::finish), hence are lost without it, and nothing tells where they are in a live
    /// stream. For events, a text track is safer.
    pub fn add_chapter(&mut self, chapter: &WebmChapter) -> Result<(), WebmError> {
        // SAFETY: The writer is valid, and `with_raw` gives a valid structure.
        chapter.with_raw(|raw| unsafe { XmfWebMWriter_AddChapter(self.ptr, raw) })
    }

    /// Adds a tag. Those that come after the first frame are written by [`finish`](Self::finish), like the chapters.
    pub fn add_tag(&mut self, tag: &WebmTag) -> Result<(), WebmError> {
        // SAFETY: The writer is valid, and `with_raw` gives a valid structure.
        tag.with_raw(|raw| unsafe { XmfWebMWriter_AddTag(self.ptr, raw) })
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

/// Returns the number of the track at a position.
pub(crate) fn track_number(track: usize) -> Result<u32, WebmError> {
    let number = u32::try_from(track).ok().and_then(|track| track.checked_add(1));
    number.ok_or(WebmError::BadArgument)
}

pub(super) fn to_text(text: &str) -> Result<CString, WebmError> {
    CString::new(text).map_err(|_| WebmError::BadArgument)
}

pub(super) fn or_null(text: &Option<CString>) -> *const c_char {
    text.as_ref().map_or(ptr::null(), |text| text.as_ptr())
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
pub(super) fn nanoseconds(duration: Duration) -> u64 {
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
