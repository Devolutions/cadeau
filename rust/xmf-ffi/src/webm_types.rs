//! See `XmfWebMTypes.h`.

use core::ffi::{c_char, c_int};
use core::mem::size_of;

pub(crate) const ERROR_OPEN: c_int = -1001;
pub(crate) const ERROR_INVALID_FILE: c_int = -1002;
pub(crate) const ERROR_WRITE: c_int = -1003;
pub(crate) const ERROR_INCOMPLETE_FILE: c_int = -1004;
pub(crate) const ERROR_READ: c_int = -1005;
pub(crate) const ERROR_ARGUMENT: c_int = -1006;
pub(crate) const ERROR_INTERNAL: c_int = -1007;
pub(crate) const ERROR_ORDER: c_int = -1008;
pub(crate) const ERROR_NO_FRAME: c_int = -1009;
pub(crate) const ERROR_TOO_MUCH_WAITING: c_int = -1010;
pub(crate) const ERROR_ENCODED: c_int = -1011;
pub(crate) const ERROR_NOTHING: c_int = -1012;
pub(crate) const ERROR_DIFFERENT_VIDEO: c_int = -1013;
pub(crate) const ERROR_DIFFERENT_AUDIO: c_int = -1014;
pub(crate) const ERROR_NO_VIDEO: c_int = -1015;
pub(crate) const ERROR_WRONG_KEY: c_int = -1016;
pub(crate) const ERROR_DIFFERENT_KEY: c_int = -1017;
pub(crate) const ERROR_UNSUPPORTED: c_int = -1018;
pub(crate) const ERROR_TRACK: c_int = -1019;
pub(crate) const ERROR_CANCELLED: c_int = -1020;
pub(crate) const ERROR_NOT_HIDDEN: c_int = -1021;
pub(crate) const ERROR_SIGNATURE: c_int = -1022;
pub(crate) const ERROR_NO_ROOM: c_int = -1023;

pub(crate) const VIDEO: u32 = 1;
pub(crate) const AUDIO: u32 = 2;
pub(crate) const TEXT: u32 = 3;

pub(crate) const KEY_FRAME: u32 = 1;

pub(crate) const TRACK_DISABLED: u32 = 1;
pub(crate) const TRACK_NOT_DEFAULT: u32 = 2;
pub(crate) const TRACK_FORCED: u32 = 4;
pub(crate) const TRACK_INTERLACED: u32 = 8;
pub(crate) const TRACK_TRANSPARENT: u32 = 16;

pub(crate) const TAG_NOT_DEFAULT: u32 = 1;

/// ID of the transparency, among the data that goes with a frame.
pub(crate) const ALPHA_ID: u64 = 1;

/// Settings of a track.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct XmfWebMTrackInfo {
    pub struct_size: u32,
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
    pub encoding: u32,
    pub flags: u32,
}

/// Encoded frame.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct XmfWebMFrame {
    pub struct_size: u32,
    pub track: u32,
    pub flags: u32,
    pub reserved: u32,
    pub time: u64,
    pub duration: u64,
    pub discard_padding: i64,
    pub data: *const u8,
    pub size: usize,
    pub alpha: *const u8,
    pub alpha_size: usize,
}

/// Chapter of a file.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct XmfWebMChapter {
    pub struct_size: u32,
    pub reserved: u32,
    pub start: u64,
    pub end: u64,
    pub title: *const c_char,
    pub language: *const c_char,
    pub id: *const c_char,
}

/// Name and value about a file or a track.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct XmfWebMTag {
    pub struct_size: u32,
    pub track: u32,
    pub name: *const c_char,
    pub value: *const c_char,
    pub language: *const c_char,
    pub data: *const u8,
    pub data_size: usize,
    pub flags: u32,
}

/// File that is inside another one.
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

/// Reads the size that the caller set at the start of a structure. Returns `None` if it has no room for `T`.
///
/// # Safety
///
/// `structure` must be null or readable for that size, which is a `u32`.
pub(crate) unsafe fn checked_size<T>(structure: *const T) -> Option<u32> {
    if structure.is_null() {
        return None;
    }
    // SAFETY: It is not null, and the caller guarantees the rest.
    let size = unsafe { structure.cast::<u32>().read() };
    usize::try_from(size)
        .ok()
        .filter(|size| *size >= size_of::<T>())
        .map(|_| size)
}
