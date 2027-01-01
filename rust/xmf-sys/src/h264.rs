use std::ffi::c_void;
use std::mem::size_of;
use std::ptr;

use crate::XmfArea;

pub type XmfH264Encoder = c_void;

pub type XmfH264Joiner = c_void;

/// One picture, in which 2x2 pixels share a color.
pub const XMF_H264_420: u32 = 0;
/// Two pictures that have all the colors.
pub const XMF_H264_444: u32 = 1;
/// Same as [`XMF_H264_444`], with fewer bits.
pub const XMF_H264_444_V2: u32 = 2;

pub const XMF_H264_MAIN_PICTURE: u32 = 0;
pub const XMF_H264_SECOND_PICTURE: u32 = 1;

/// The second picture comes with each main one that needs it.
pub const XMF_H264_SECOND_AT_ONCE: u32 = 0;
/// After large changes, it comes only when they stay.
pub const XMF_H264_SECOND_LATE: u32 = 1;
/// It does not come.
pub const XMF_H264_SECOND_NEVER: u32 = 2;

pub const XMF_H264_MAIN_CHROMA_DETECT: u32 = 0;
pub const XMF_H264_MAIN_CHROMA_AVERAGE: u32 = 1;
pub const XMF_H264_MAIN_CHROMA_FIRST: u32 = 2;

/// Makes a key frame.
pub const XMF_H264_KEY_FRAME: u32 = 1;
/// Replaces the whole picture in parts.
pub const XMF_H264_REFRESH: u32 = 2;

/// Settings of an encoder. For all of them except the size, 0 is the usual value.
///
/// The default value has the right `struct_size`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct XmfH264EncoderConfig {
    pub struct_size: u32,
    pub width: u32,
    pub height: u32,
    /// [`XMF_H264_444_V2`], or one of the others.
    pub colors: u32,
    /// Whether the stream says which columns and rows at the edges to hide.
    pub cropping: u32,
    /// Bits per second, or 0 to give everything the quality of `min_quantizer`.
    pub bitrate: u32,
    pub frame_rate: u32,
    /// Best quality, from 12 to 51.
    pub min_quantizer: u32,
    /// Lowest quality, up to 51.
    pub max_quantizer: u32,
    /// In bytes, from 1000.
    pub max_frame_size: u32,
    /// In bytes, from 1000.
    pub max_slice_size: u32,
    pub cabac: u32,
    pub threads: u32,
    /// Whether large changes have all their colors only when they stay the same for a short time.
    pub late_colors: u32,
    pub max_areas: u32,
}

impl Default for XmfH264EncoderConfig {
    fn default() -> Self {
        Self {
            #[allow(clippy::cast_possible_truncation)] // It is small.
            struct_size: size_of::<Self>() as u32,
            width: 0,
            height: 0,
            colors: 0,
            cropping: 0,
            bitrate: 0,
            frame_rate: 0,
            min_quantizer: 0,
            max_quantizer: 0,
            max_frame_size: 0,
            max_slice_size: 0,
            cabac: 0,
            threads: 0,
            late_colors: 0,
            max_areas: 0,
        }
    }
}

/// Part of an image that was at another place in the previous one.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct XmfMovedArea {
    pub from_x: u32,
    pub from_y: u32,
    /// Where it is now.
    pub to: XmfArea,
}

/// What the caller knows about an image.
///
/// The default value has the right `struct_size`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct XmfH264FrameOptions {
    pub struct_size: u32,
    /// [`XMF_H264_KEY_FRAME`] and [`XMF_H264_REFRESH`].
    pub flags: u32,
    /// Null if this is not known.
    pub changed: *const XmfArea,
    pub changed_count: usize,
    pub moved: *const XmfMovedArea,
    pub moved_count: usize,
}

impl Default for XmfH264FrameOptions {
    fn default() -> Self {
        Self {
            #[allow(clippy::cast_possible_truncation)] // It is small.
            struct_size: size_of::<Self>() as u32,
            flags: 0,
            changed: ptr::null(),
            changed_count: 0,
            moved: ptr::null(),
            moved_count: 0,
        }
    }
}

/// Packet for the decoder, and what it changes.
///
/// The default value has the right `struct_size`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct XmfH264Packet {
    pub struct_size: u32,
    /// [`XMF_H264_MAIN_PICTURE`] or [`XMF_H264_SECOND_PICTURE`].
    pub picture: u32,
    pub is_key_frame: u32,
    /// Average quantizer of what changed.
    pub quantizer: u32,
    pub data: *const u8,
    pub size: usize,
    /// Null if there are none.
    pub areas: *const XmfArea,
    pub area_count: usize,
}

impl Default for XmfH264Packet {
    fn default() -> Self {
        Self {
            #[allow(clippy::cast_possible_truncation)] // It is small.
            struct_size: size_of::<Self>() as u32,
            picture: 0,
            is_key_frame: 0,
            quantizer: 0,
            data: ptr::null(),
            size: 0,
            areas: ptr::null(),
            area_count: 0,
        }
    }
}
