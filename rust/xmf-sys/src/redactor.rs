use std::ffi::c_void;
use std::mem::size_of;

pub type XmfRedactor = c_void;

/// Receives the progress, and returns `false` to cancel. It must not unwind.
pub type XmfRedactorProgress = Option<unsafe extern "C" fn(context: *mut c_void, done: u64, total: u64) -> bool>;

/// Nothing of the content stays. This is the only one for a secret.
pub const XMF_REDACT_BLACK: u32 = 0;
/// The content is blurred, and a program can read text again.
pub const XMF_REDACT_BLUR_NOT_SAFE: u32 = 1;
/// The content becomes squares, and a program can read text again.
pub const XMF_REDACT_SQUARES_NOT_SAFE: u32 = 2;

/// Area to hide during a time.
///
/// The default value has the right `struct_size`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct XmfRedactArea {
    pub struct_size: u32,
    /// [`XMF_REDACT_BLACK`], or one of the others.
    pub style: u32,
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    /// Size of the pictures that the area is for, or 0 for the one that the file tells.
    pub picture_width: u32,
    pub picture_height: u32,
    /// In nanoseconds.
    pub start: u64,
    /// In nanoseconds. It can be `u64::MAX`.
    pub end: u64,
}

impl Default for XmfRedactArea {
    fn default() -> Self {
        Self {
            #[allow(clippy::cast_possible_truncation)] // It is small.
            struct_size: size_of::<Self>() as u32,
            style: XMF_REDACT_BLACK,
            x: 0,
            y: 0,
            width: 0,
            height: 0,
            picture_width: 0,
            picture_height: 0,
            start: 0,
            end: 0,
        }
    }
}
