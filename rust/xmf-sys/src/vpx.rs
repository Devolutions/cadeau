use core::fmt;
use std::ffi::{c_int, c_uint, c_void};
use std::fmt::Debug;

pub const VPX_EFLAG_FORCE_KF: u32 = 0x00000001;

/// libvpx `vpx_img_fmt_t` value for 8-bit planar YUV 4:2:0.
pub const VPX_IMG_FMT_I420: c_int = 0x102;
pub const VPX_IMG_FMT_I444: c_int = 0x106;

// libvpx plane indices.
pub const VPX_PLANE_Y: c_int = 0;
pub const VPX_PLANE_U: c_int = 1;
pub const VPX_PLANE_V: c_int = 2;

// libvpx `vpx_color_space_t` values.
pub const VPX_CS_UNKNOWN: c_int = 0;
pub const VPX_CS_BT_601: c_int = 1;
pub const VPX_CS_BT_709: c_int = 2;
pub const VPX_CS_SMPTE_170: c_int = 3;
pub const VPX_CS_SMPTE_240: c_int = 4;
pub const VPX_CS_BT_2020: c_int = 5;
pub const VPX_CS_RESERVED: c_int = 6;
pub const VPX_CS_SRGB: c_int = 7;

// libvpx `vpx_color_range_t` values.
pub const VPX_CR_STUDIO_RANGE: c_int = 0;
pub const VPX_CR_FULL_RANGE: c_int = 1;

pub type XmfVpxEncoder = c_void;
pub type XmfVpxDecoder = c_void;
pub type XmfVpxImage = c_void;
pub type XmfVpxPacket = c_void;
pub type XmfVpxFrame = c_void;
pub type VpxIterator = *const c_void;

#[repr(C)]
pub struct XmfVpXDecoder;

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub enum XmfVpxCodecType {
    VP8,
    VP9,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct XmfVpxDecoderConfig {
    pub threads: c_uint,
    /// Width
    ///
    /// Set to 0 when unknown.
    pub w: c_uint, // Width (set to 0 if unknown)
    /// Height
    ///
    /// Set to 0 when unknown.
    pub h: c_uint,
    pub codec: XmfVpxCodecType,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub enum XmfVpxDecoderErrorCode {
    NoError = 0,
    MemoryError = 1,
    InitError = 2,
    DecodeError = 3,
    NoFrameAvailable = 4,
    VpxError = 5,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub enum VpxCodecError {
    /// Operation completed without error
    VpxCodecOk,
    /// Unspecified error
    VpxCodecError,
    /// Memory operation failed
    VpxCodecMemError,
    /// ABI version mismatch
    VpxCodecAbiMismatch,
    /// Algorithm does not have required capability
    VpxCodecIncapable,
    /// The given bitstream is not supported
    VpxCodecUnsupBitstream,
    /// Encoded bitstream uses an unsupported feature
    VpxCodecUnsupFeature,
    /// The coded data for this stream is corrupt or incomplete
    VpxCodecCorruptFrame,
    /// An application-supplied parameter is not valid
    VpxCodecInvalidParam,
    /// An iterator reached the end of list
    VpxCodecListEnd,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct VpxErrorDetail {
    pub error_code: VpxCodecError,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub union XmfVpxDecoderErrorDetail {
    pub vpx_error: VpxErrorDetail,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct XmfVpxDecoderError {
    pub code: XmfVpxDecoderErrorCode,
    pub detail: XmfVpxDecoderErrorDetail,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct XmfVpxEncoderConfig {
    pub codec: XmfVpxCodecType,
    pub width: u32,
    pub height: u32,
    pub bitrate: u32,
    pub timebase_num: i32,
    pub timebase_den: i32,
    pub threads: u32,
    pub preset: XmfVpxEncoderPreset,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub enum XmfVpxEncoderPreset {
    Default = 0,
    Sane = 1,
    BestPerformance = 2,
}

/// Marks an [`XmfVpxEncoderQuantizerRange`] field as "keep the libvpx default".
pub const XMF_VPX_UNSET: i32 = i32::MIN;

/// Encodes the alpha of the images too. See [`XmfVpxEncoderQuantizerRange::transparency`].
pub const XMF_VPX_TRANSPARENT: i32 = 1;

/// Same as [`XMF_VPX_TRANSPARENT`], and the colors of the areas where the alpha is 0 become black.
pub const XMF_VPX_TRANSPARENT_FLAT: i32 = 2;

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct XmfVpxEncoderQuantizerRange {
    pub struct_size: u32,
    pub min_quantizer: i32,
    pub max_quantizer: i32,
    /// `VPX_IMG_FMT_I420`, or `VPX_IMG_FMT_I444` for VP9. Unset is the first one. Older libraries ignore it.
    pub image_format: i32,
    /// `XMF_VPX_OPAQUE` (or unset), [`XMF_VPX_TRANSPARENT`] or [`XMF_VPX_TRANSPARENT_FLAT`]. Older libraries ignore it.
    pub transparency: i32,
    /// Quantizer of the transparency, from 0 to 63. Older libraries ignore it.
    pub alpha_quantizer: i32,
}

impl Default for XmfVpxEncoderQuantizerRange {
    #[allow(unused_qualifications)] // size_of is in the prelude only since Rust 1.80, MSRV is 1.74.
    fn default() -> Self {
        Self {
            struct_size: u32::try_from(core::mem::size_of::<Self>()).expect("small struct"),
            min_quantizer: XMF_VPX_UNSET,
            max_quantizer: XMF_VPX_UNSET,
            image_format: XMF_VPX_UNSET,
            transparency: XMF_VPX_UNSET,
            alpha_quantizer: XMF_VPX_UNSET,
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub enum XmfVpxEncoderErrorCode {
    NoError,
    MemoryError,
    VpxError,
    InvalidParam,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub union XmfVpxEncoderErrorDetail {
    pub vpx_error: VpxErrorDetail,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct XmfVpxEncoderError {
    pub code: XmfVpxEncoderErrorCode,
    pub detail: XmfVpxEncoderErrorDetail,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub enum XmfVpxPacketKind {
    CodecCxFramePkt,
    CodecStatsPkt,
    CodecFpmbStatsPkt,
    CodecPsnrPkt,
    CodecCustomPkt = 256,
}

impl std::error::Error for XmfVpxDecoderError {}

impl fmt::Display for XmfVpxDecoderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if matches!(self.code, XmfVpxDecoderErrorCode::VpxError) {
            // SAFETY: The union detail.vpx_error is always valid when the error code is VpxError.
            unsafe { write!(f, "VPX error: {:?}", self.detail.vpx_error.error_code) }
        } else {
            write!(f, "XMF VPX decoder error: {:?}", self.code)
        }
    }
}

impl Debug for XmfVpxDecoderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if matches!(self.code, XmfVpxDecoderErrorCode::VpxError) {
            // SAFETY: The union detail.vpx_error is always valid when the error code is VpxError.
            unsafe {
                f.debug_struct("XmfVpxDecoderError")
                    .field("code", &self.code)
                    .field("detail", &self.detail.vpx_error.error_code)
                    .finish()
            }
        } else {
            f.debug_struct("XmfVpxDecoderError").field("code", &self.code).finish()
        }
    }
}

impl std::error::Error for XmfVpxEncoderError {}

impl fmt::Display for XmfVpxEncoderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if matches!(self.code, XmfVpxEncoderErrorCode::VpxError) {
            // SAFETY: The union detail.vpx_error is always valid when the error code is VpxErr:19or.
            unsafe { write!(f, "VPX error: {:?}", self.detail.vpx_error.error_code) }
        } else {
            write!(f, "XMF VPX encoder error: {:?}", self.code)
        }
    }
}

impl Debug for XmfVpxEncoderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if matches!(self.code, XmfVpxEncoderErrorCode::VpxError) {
            // SAFETY: The union detail.vpx_error is always valid when the error code is VpxError.
            unsafe {
                f.debug_struct("XmfVpxEncoderError")
                    .field("code", &self.code)
                    .field("detail", &self.detail.vpx_error.error_code)
                    .finish()
            }
        } else {
            f.debug_struct("XmfVpxEncoderError").field("code", &self.code).finish()
        }
    }
}
