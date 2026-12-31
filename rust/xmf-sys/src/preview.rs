use std::ffi::c_void;
use std::mem::size_of;
use std::ptr;

pub type XmfPreview = c_void;

/// The last key frame at or before the time.
pub const XMF_PREVIEW_KEY_FRAME: u32 = 0;
/// What the screen shows at this time.
pub const XMF_PREVIEW_EXACT: u32 = 1;

/// Picture of a recording.
///
/// The default value has the right `struct_size`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct XmfPreviewPicture {
    pub struct_size: u32,
    pub width: u32,
    pub height: u32,
    /// Bytes between the starts of two rows.
    pub step: u32,
    /// In nanoseconds.
    pub time: u64,
    /// Blue, green, red and 255. Valid until the next call with the same preview.
    pub data: *const u8,
}

impl Default for XmfPreviewPicture {
    fn default() -> Self {
        Self {
            #[allow(clippy::cast_possible_truncation)] // It is small.
            struct_size: size_of::<Self>() as u32,
            width: 0,
            height: 0,
            step: 0,
            time: 0,
            data: ptr::null(),
        }
    }
}
