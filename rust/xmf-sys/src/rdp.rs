use std::ffi::c_void;
use std::mem::size_of;
use std::ptr;

pub type XmfRdpClient = c_void;

pub type XmfRdpServer = c_void;

pub type XmfRdpVideoDecoder = c_void;

/// 4:2:0.
pub const XMF_RDP_CODEC_AVC420: u32 = 0x000B;
/// 4:4:4.
pub const XMF_RDP_CODEC_AVC444: u32 = 0x000E;
/// 4:4:4, with smaller messages than [`XMF_RDP_CODEC_AVC444`].
pub const XMF_RDP_CODEC_AVC444V2: u32 = 0x000F;

/// Part of a surface, in pixels.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct XmfRdpRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Settings of a server. For all of them except the codec and the size, 0 is the usual value.
///
/// The default value has the right `struct_size`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct XmfRdpServerConfig {
    pub struct_size: u32,
    /// [`XMF_RDP_CODEC_AVC444V2`], or one of the others.
    pub codec: u32,
    pub width: u32,
    pub height: u32,
    /// From 1 (best) to 51.
    pub quantizer: u32,
    /// Bits per second, or 0 to use the quantizer.
    pub bitrate: u32,
    pub frame_rate: u32,
    pub threads: u32,
    /// Whether large changes are sent without the details of the colors first.
    pub late_auxiliary_view: u32,
}

impl Default for XmfRdpServerConfig {
    fn default() -> Self {
        Self {
            #[allow(clippy::cast_possible_truncation)] // It is small.
            struct_size: size_of::<Self>() as u32,
            codec: 0,
            width: 0,
            height: 0,
            quantizer: 0,
            bitrate: 0,
            frame_rate: 0,
            threads: 0,
            late_auxiliary_view: 0,
        }
    }
}

/// Message for the client.
///
/// The default value has the right `struct_size`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct XmfRdpMessage {
    pub struct_size: u32,
    pub is_key_frame: u32,
    /// Valid until the next call with the same server.
    pub data: *const u8,
    pub size: usize,
    /// The part of the surface that has all the changes.
    pub bounds: XmfRdpRect,
}

impl Default for XmfRdpMessage {
    fn default() -> Self {
        Self {
            #[allow(clippy::cast_possible_truncation)] // It is small.
            struct_size: size_of::<Self>() as u32,
            is_key_frame: 0,
            data: ptr::null(),
            size: 0,
            bounds: XmfRdpRect::default(),
        }
    }
}
