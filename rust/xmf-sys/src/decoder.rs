use std::ffi::{c_int, c_void};
use std::mem::size_of;
use std::ptr;

pub type XmfVideoDecoder = c_void;

pub type XmfOpusDecoder = c_void;

pub type XmfAudioDecoder = c_void;

pub const XMF_DECODE_ERROR_ARGUMENT: c_int = -1101;
/// The packet is damaged, or it is of another codec.
pub const XMF_DECODE_ERROR_DAMAGED: c_int = -1102;
pub const XMF_DECODE_ERROR_UNSUPPORTED: c_int = -1103;
/// Decoding can continue with the next key frame.
pub const XMF_DECODE_ERROR_KEY_FRAME_NEEDED: c_int = -1104;
pub const XMF_DECODE_ERROR_TOO_LARGE: c_int = -1105;
pub const XMF_DECODE_ERROR_NO_MEMORY: c_int = -1106;
pub const XMF_DECODE_ERROR_INTERNAL: c_int = -1107;

pub const XMF_VIDEO_CODEC_VP8: u32 = 1;
pub const XMF_VIDEO_CODEC_VP9: u32 = 2;
pub const XMF_VIDEO_CODEC_AV1: u32 = 3;
pub const XMF_VIDEO_CODEC_H264: u32 = 10;

/// With one or two channels.
pub const XMF_AUDIO_CODEC_OPUS: u32 = 4;
/// With up to 8 channels.
pub const XMF_AUDIO_CODEC_VORBIS: u32 = 5;

pub const XMF_CHROMA_MONOCHROME: u32 = 0;
pub const XMF_CHROMA_420: u32 = 1;
pub const XMF_CHROMA_422: u32 = 2;
pub const XMF_CHROMA_440: u32 = 3;
pub const XMF_CHROMA_444: u32 = 4;

/// Y, U and V.
pub const XMF_YUV_I420: u32 = 1;
/// Y, then a plane with U and V that alternate.
pub const XMF_YUV_NV12: u32 = 2;

/// Part of an image, in pixels.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct XmfArea {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Samples of a 4:2:0 picture with 8 bits.
///
/// The default value has the right `struct_size`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct XmfYuvPlanes {
    pub struct_size: u32,
    /// [`XMF_YUV_I420`] or [`XMF_YUV_NV12`].
    pub format: u32,
    pub width: u32,
    pub height: u32,
    /// The third one is not used with [`XMF_YUV_NV12`].
    pub planes: [*const u8; 3],
    /// Bytes between the starts of two rows.
    pub strides: [usize; 3],
}

impl Default for XmfYuvPlanes {
    fn default() -> Self {
        Self {
            #[allow(clippy::cast_possible_truncation)] // It is small.
            struct_size: size_of::<Self>() as u32,
            format: 0,
            width: 0,
            height: 0,
            planes: [ptr::null(); 3],
            strides: [0; 3],
        }
    }
}

/// Decoded picture.
///
/// The default value has the right `struct_size`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct XmfVideoFrame {
    pub struct_size: u32,
    pub width: u32,
    pub height: u32,
    /// 8, 10 or 12. Above 8, each sample has two bytes.
    pub bit_depth: u32,
    /// `XMF_CHROMA_420`, for instance.
    pub chroma_format: u32,
    /// Code of ITU-T H.273, where 2 means unknown.
    pub color_matrix: u32,
    /// 1 for the studio range, 2 for the full range, 0 if unknown.
    pub color_range: u32,
    pub reserved: u32,
    pub time: u64,
    /// Y, U and V. The last two are null without colors.
    pub planes: [*const u8; 3],
    /// Bytes between the starts of two rows.
    pub strides: [usize; 3],
    /// Null if the picture is opaque.
    pub alpha: *const u8,
    pub alpha_stride: usize,
}

impl Default for XmfVideoFrame {
    fn default() -> Self {
        Self {
            #[allow(clippy::cast_possible_truncation)] // It is small.
            struct_size: size_of::<Self>() as u32,
            width: 0,
            height: 0,
            bit_depth: 0,
            chroma_format: 0,
            color_matrix: 0,
            color_range: 0,
            reserved: 0,
            time: 0,
            planes: [ptr::null(); 3],
            strides: [0; 3],
            alpha: ptr::null(),
            alpha_stride: 0,
        }
    }
}
