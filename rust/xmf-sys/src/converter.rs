use std::ffi::c_void;

pub type XmfConverter = c_void;

/// Receives the progress, and returns `false` to cancel. It must not unwind.
pub type XmfConverterProgress = Option<unsafe extern "C" fn(context: *mut c_void, done: u64, total: u64) -> bool>;

/// The name of the new file tells the format, or else the codec.
pub const XMF_CONVERTER_FORMAT_AUTO: u32 = 0;
/// WebM cannot have H.264.
pub const XMF_CONVERTER_FORMAT_WEBM: u32 = 1;
pub const XMF_CONVERTER_FORMAT_MP4: u32 = 2;
pub const XMF_CONVERTER_FORMAT_MATROSKA: u32 = 3;

pub const XMF_CONVERTER_LOSS_SOUND: u32 = 1;
/// Events, subtitles and other texts.
pub const XMF_CONVERTER_LOSS_TEXT: u32 = 2;
pub const XMF_CONVERTER_LOSS_CHAPTERS: u32 = 4;
pub const XMF_CONVERTER_LOSS_TAGS: u32 = 8;
/// All the video tracks except the first one.
pub const XMF_CONVERTER_LOSS_OTHER_VIDEO: u32 = 16;
pub const XMF_CONVERTER_LOSS_TRANSPARENCY: u32 = 32;
/// Colors of each pixel, or more than 8 bits.
pub const XMF_CONVERTER_LOSS_COLORS: u32 = 64;
pub const XMF_CONVERTER_LOSS_ATTACHMENTS: u32 = 128;
