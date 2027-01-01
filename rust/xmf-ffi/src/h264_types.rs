//! Structures of `XmfH264.h`. They do not depend on the features.

use crate::XmfArea;

/// Settings of an encoder.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct XmfH264EncoderConfig {
    pub struct_size: u32,
    pub width: u32,
    pub height: u32,
    pub colors: u32,
    pub cropping: u32,
    pub bitrate: u32,
    pub frame_rate: u32,
    pub min_quantizer: u32,
    pub max_quantizer: u32,
    pub max_frame_size: u32,
    pub max_slice_size: u32,
    pub cabac: u32,
    pub threads: u32,
    pub late_colors: u32,
    pub max_areas: u32,
}

/// Part of an image that was at another place in the previous one.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct XmfMovedArea {
    pub from_x: u32,
    pub from_y: u32,
    pub to: XmfArea,
}

/// What the caller knows about an image.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct XmfH264FrameOptions {
    pub struct_size: u32,
    pub flags: u32,
    pub changed: *const XmfArea,
    pub changed_count: usize,
    pub moved: *const XmfMovedArea,
    pub moved_count: usize,
}

/// Packet for the decoder, and what it changes.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct XmfH264Packet {
    pub struct_size: u32,
    pub picture: u32,
    pub is_key_frame: u32,
    pub quantizer: u32,
    pub data: *const u8,
    pub size: usize,
    pub areas: *const XmfArea,
    pub area_count: usize,
}
