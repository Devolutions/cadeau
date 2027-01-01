use std::ffi::{c_char, c_int, c_void};
use std::mem::size_of;
use std::ptr;

pub type XmfWebMReader = c_void;
pub type XmfWebMWriter = c_void;
pub type XmfWebMChanges = c_void;

pub const XMF_WEBM_ERROR_OPEN: c_int = -1001;
pub const XMF_WEBM_ERROR_INVALID_FILE: c_int = -1002;
pub const XMF_WEBM_ERROR_WRITE: c_int = -1003;
/// The file ends in the middle of its headers.
pub const XMF_WEBM_ERROR_INCOMPLETE_FILE: c_int = -1004;
pub const XMF_WEBM_ERROR_READ: c_int = -1005;
pub const XMF_WEBM_ERROR_ARGUMENT: c_int = -1006;
pub const XMF_WEBM_ERROR_INTERNAL: c_int = -1007;
/// The frame is older than the previous one.
pub const XMF_WEBM_ERROR_ORDER: c_int = -1008;
pub const XMF_WEBM_ERROR_NO_FRAME: c_int = -1009;
/// Too many frames wait for one of another track.
pub const XMF_WEBM_ERROR_TOO_MUCH_WAITING: c_int = -1010;
/// The frame is compressed or encrypted.
pub const XMF_WEBM_ERROR_ENCODED: c_int = -1011;
/// There is nothing to copy.
pub const XMF_WEBM_ERROR_NOTHING: c_int = -1012;
/// The video tracks are too different to be joined.
pub const XMF_WEBM_ERROR_DIFFERENT_VIDEO: c_int = -1013;
/// The audio tracks are too different to be joined.
pub const XMF_WEBM_ERROR_DIFFERENT_AUDIO: c_int = -1014;
pub const XMF_WEBM_ERROR_NO_VIDEO: c_int = -1015;
pub const XMF_WEBM_ERROR_WRONG_KEY: c_int = -1016;
pub const XMF_WEBM_ERROR_DIFFERENT_KEY: c_int = -1017;
/// The library was built without this function.
pub const XMF_WEBM_ERROR_UNSUPPORTED: c_int = -1018;
pub const XMF_WEBM_ERROR_TRACK: c_int = -1019;
pub const XMF_WEBM_ERROR_CANCELLED: c_int = -1020;
pub const XMF_WEBM_ERROR_NOT_HIDDEN: c_int = -1021;
pub const XMF_WEBM_ERROR_SIGNATURE: c_int = -1022;
pub const XMF_WEBM_ERROR_NO_ROOM: c_int = -1023;

pub const XMF_WEBM_CONTAINER_WEBM: u32 = 1;
pub const XMF_WEBM_CONVERT_LEAVE_OUT_TRACKS: u32 = 1;

pub const XMF_WEBM_PROBLEM_UNFINISHED: u32 = 1;
pub const XMF_WEBM_PROBLEM_TRUNCATED: u32 = 2;
pub const XMF_WEBM_PROBLEM_NO_INDEX: u32 = 3;
pub const XMF_WEBM_PROBLEM_WRONG_INDEX: u32 = 4;
pub const XMF_WEBM_PROBLEM_DAMAGED_HEADER: u32 = 5;
pub const XMF_WEBM_PROBLEM_DAMAGED_DATA: u32 = 6;
pub const XMF_WEBM_PROBLEM_MISSING_KEY_FRAME: u32 = 7;
pub const XMF_WEBM_PROBLEM_WRONG_TIME: u32 = 8;
pub const XMF_WEBM_PROBLEM_ANOTHER_RECORDING: u32 = 9;
pub const XMF_WEBM_PROBLEM_SOUND_GAP: u32 = 10;
pub const XMF_WEBM_PROBLEM_INVALID_PICTURE: u32 = 11;
pub const XMF_WEBM_PROBLEM_EXTRA_BYTES: u32 = 12;

/// Also decodes the pictures.
pub const XMF_WEBM_CHECK_PICTURES: u32 = 1;
/// Leaves out the pictures that are damaged, up to the next key frame.
pub const XMF_WEBM_LEAVE_OUT_DAMAGED_PICTURES: u32 = 2;

/// Also counts sound below -60 dBFS as silence.
pub const XMF_WEBM_SHORTEN_QUIET_SOUND: u32 = 1;

pub const XMF_WEBM_VIDEO: u32 = 1;
pub const XMF_WEBM_AUDIO: u32 = 2;
pub const XMF_WEBM_TEXT: u32 = 3;

pub const XMF_WEBM_CODEC_OTHER: u32 = 0;
pub const XMF_WEBM_CODEC_VP8: u32 = 1;
pub const XMF_WEBM_CODEC_VP9: u32 = 2;
pub const XMF_WEBM_CODEC_AV1: u32 = 3;
pub const XMF_WEBM_CODEC_OPUS: u32 = 4;
pub const XMF_WEBM_CODEC_VORBIS: u32 = 5;
pub const XMF_WEBM_CODEC_SUBTITLES: u32 = 6;
pub const XMF_WEBM_CODEC_CAPTIONS: u32 = 7;
pub const XMF_WEBM_CODEC_DESCRIPTIONS: u32 = 8;
pub const XMF_WEBM_CODEC_METADATA: u32 = 9;
/// Frames with start codes, and with their parameter sets before the key frames.
pub const XMF_WEBM_CODEC_H264: u32 = 10;
/// Subtitles in the format of SRT files.
pub const XMF_WEBM_CODEC_SRT: u32 = 11;

pub const XMF_WEBM_ENCODING_NONE: u32 = 0;
pub const XMF_WEBM_ENCODING_COMPRESSED: u32 = 1;
pub const XMF_WEBM_ENCODING_ENCRYPTED: u32 = 2;

/// Flag of [`XmfWebMFrame`]: decoding can start there.
pub const XMF_WEBM_KEY_FRAME: u32 = 1;

/// Flags of [`XmfWebMTrackInfo`].
pub const XMF_WEBM_TRACK_DISABLED: u32 = 1;
pub const XMF_WEBM_TRACK_NOT_DEFAULT: u32 = 2;
pub const XMF_WEBM_TRACK_FORCED: u32 = 4;
pub const XMF_WEBM_TRACK_INTERLACED: u32 = 8;
pub const XMF_WEBM_TRACK_TRANSPARENT: u32 = 16;

/// Flag of [`XmfWebMTag`]: another tag with the same name is the original one.
pub const XMF_WEBM_TAG_NOT_DEFAULT: u32 = 1;

#[allow(clippy::cast_possible_truncation)] // The structures are small.
const fn struct_size<T>() -> u32 {
    size_of::<T>() as u32
}

/// Settings of a track. Those that do not apply to it are zero or null.
///
/// The default value has the right `struct_size`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct XmfWebMTrackInfo {
    pub struct_size: u32,
    /// `XMF_WEBM_VIDEO`, `XMF_WEBM_AUDIO` or `XMF_WEBM_TEXT`; `type` in C.
    pub kind: u32,
    pub codec: u32,
    pub width: u32,
    pub height: u32,
    pub display_width: u32,
    pub display_height: u32,
    pub color_primaries: u32,
    pub color_transfer: u32,
    pub color_matrix: u32,
    pub color_range: u32,
    pub channels: u32,
    pub sampling_frequency: f64,
    pub codec_delay: u64,
    pub seek_pre_roll: u64,
    pub default_duration: u64,
    pub codec_private: *const u8,
    pub codec_private_size: usize,
    pub codec_id: *const c_char,
    pub name: *const c_char,
    pub language: *const c_char,
    /// `XMF_WEBM_ENCODING_NONE`, unless the frames of this track cannot be read.
    pub encoding: u32,
    pub flags: u32,
}

impl Default for XmfWebMTrackInfo {
    fn default() -> Self {
        Self {
            struct_size: struct_size::<Self>(),
            kind: 0,
            codec: 0,
            width: 0,
            height: 0,
            display_width: 0,
            display_height: 0,
            color_primaries: 0,
            color_transfer: 0,
            color_matrix: 0,
            color_range: 0,
            channels: 0,
            sampling_frequency: 0.0,
            codec_delay: 0,
            seek_pre_roll: 0,
            default_duration: 0,
            codec_private: ptr::null(),
            codec_private_size: 0,
            codec_id: ptr::null(),
            name: ptr::null(),
            language: ptr::null(),
            encoding: 0,
            flags: 0,
        }
    }
}

/// Encoded frame. Times are in nanoseconds.
///
/// The default value has the right `struct_size`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct XmfWebMFrame {
    pub struct_size: u32,
    /// 1 for the first track.
    pub track: u32,
    pub flags: u32,
    pub reserved: u32,
    pub time: u64,
    /// 0 if it is unknown.
    pub duration: u64,
    pub discard_padding: i64,
    pub data: *const u8,
    pub size: usize,
    /// Transparency of a picture, or null.
    pub alpha: *const u8,
    pub alpha_size: usize,
}

impl Default for XmfWebMFrame {
    fn default() -> Self {
        Self {
            struct_size: struct_size::<Self>(),
            track: 0,
            flags: 0,
            reserved: 0,
            time: 0,
            duration: 0,
            discard_padding: 0,
            data: ptr::null(),
            size: 0,
            alpha: ptr::null(),
            alpha_size: 0,
        }
    }
}

/// Named moment of a file. Times are in nanoseconds.
///
/// The default value has the right `struct_size`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct XmfWebMChapter {
    pub struct_size: u32,
    pub reserved: u32,
    pub start: u64,
    /// 0 if the chapter ends where the next one starts.
    pub end: u64,
    pub title: *const c_char,
    pub language: *const c_char,
    /// Name for programs.
    pub id: *const c_char,
}

/// File that is inside another one. Its name can be a path, so do not trust it.
///
/// The default value has the right `struct_size`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct XmfWebMAttachment {
    pub struct_size: u32,
    pub reserved: u32,
    pub name: *const c_char,
    pub media_type: *const c_char,
    pub description: *const c_char,
    pub size: u64,
}

impl Default for XmfWebMAttachment {
    fn default() -> Self {
        Self {
            struct_size: struct_size::<Self>(),
            reserved: 0,
            name: ptr::null(),
            media_type: ptr::null(),
            description: ptr::null(),
            size: 0,
        }
    }
}

impl Default for XmfWebMChapter {
    fn default() -> Self {
        Self {
            struct_size: struct_size::<Self>(),
            reserved: 0,
            start: 0,
            end: 0,
            title: ptr::null(),
            language: ptr::null(),
            id: ptr::null(),
        }
    }
}

/// Name and value about a file or a track.
///
/// The default value has the right `struct_size`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct XmfWebMTag {
    pub struct_size: u32,
    /// 0 for the whole file, 1 for the first track.
    pub track: u32,
    pub name: *const c_char,
    /// Null if the value is not a text.
    pub value: *const c_char,
    pub language: *const c_char,
    /// Value that is not a text, or null.
    pub data: *const u8,
    pub data_size: usize,
    pub flags: u32,
}

/// Key of an encrypted MP4 file.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct XmfMp4Key {
    pub id: [u8; 16],
    pub key: [u8; 16],
}

/// Part of a recording.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct XmfWebMPart {
    pub start: u64,
    pub end: u64,
}

/// Something wrong in a file.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct XmfWebMProblem {
    pub kind: u32,
    pub reserved: u32,
    pub offset: u64,
    pub size: u64,
    pub time: u64,
    pub duration: u64,
}

/// What the signatures of a file prove.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct XmfWebMSignatureInfo {
    pub struct_size: u32,
    pub has_end: u32,
    pub time: u64,
}

impl Default for XmfWebMSignatureInfo {
    fn default() -> Self {
        Self {
            struct_size: struct_size::<Self>(),
            has_end: 0,
            time: 0,
        }
    }
}

impl Default for XmfWebMTag {
    fn default() -> Self {
        Self {
            struct_size: struct_size::<Self>(),
            track: 0,
            name: ptr::null(),
            value: ptr::null(),
            language: ptr::null(),
            data: ptr::null(),
            data_size: 0,
            flags: 0,
        }
    }
}
