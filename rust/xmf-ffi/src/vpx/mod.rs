//! VP8 and VP9 codecs.
//!
//! The values are those of libvpx, which this code replaces. `libxmf/XmfVpxTypes.h` has the C names.

mod converted;
mod decoder;
mod encoder;
mod frame;
mod image;
mod memory;
mod packet;

use core::ffi::c_int;

pub use decoder::*;
pub use encoder::*;
pub use frame::*;
pub use image::*;
pub use packet::*;

/// `XmfVpxCodecType`.
mod codec_type {
    use core::ffi::c_int;

    pub(super) const VP8: c_int = 0;
    pub(super) const VP9: c_int = 1;
}

/// `vpx_codec_err_t`.
mod codec_error {
    use core::ffi::c_int;

    pub(super) const OK: c_int = 0;
    pub(super) const ERROR: c_int = 1;
    pub(super) const MEM_ERROR: c_int = 2;
    pub(super) const UNSUP_BITSTREAM: c_int = 5;
    pub(super) const CORRUPT_FRAME: c_int = 7;
    pub(super) const INVALID_PARAM: c_int = 8;
}

/// Result of a codec, whose error is a [`codec_error`].
type CodecResult<T> = Result<T, c_int>;
