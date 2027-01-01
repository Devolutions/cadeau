//! Converts between BGRA and full range BT.709 YCbCr 4:2:0 for XMF.
//!
//! This replaces `Xpp_RGBToYCbCr420_8u_P3AC4R` and `Xpp_YCbCr420ToRGB_8u_P3AC4R` from `libxpp`,
//! and gives the same bytes for every visible pixel. See `PORTING.md` for the few differences.
//!
//! Pixels are 4 bytes, in B, G, R, A order. The alpha byte is ignored on input and written as
//! 255 on output. The U and V planes hold one sample per 2x2 block of pixels, so their size is
//! half the frame size, rounded up. [`bgra_to_yuv444`] and [`yuv444_to_bgra`] keep a sample for each pixel instead.
//!
//! [`yuv_to_bgra`] also accepts the other formats of video decoders, with the exact colors.
//! [`scale_bgra`] makes images smaller.
//!
//! The functions that end with `_rects` convert the parts of a large image that changed, on one or more [`Threads`].
//! Those that read 4:2:0 images also accept [`Nv12`], which browsers and hardware decoders give.
//! [`avc444_to_bgra`] and [`bgra_to_avc444`] are for a 4:4:4 image that is stored as two 4:2:0 images.
//!
//! # Examples
//!
//! ```
//! use xmf_color::{bgra_to_yuv420, Plane, PlaneMut, Size, Yuv420Mut};
//!
//! # fn main() -> Result<(), xmf_color::ConvertError> {
//! let size = Size { width: 4, height: 2 };
//! let red = [0, 0, 255, 255].repeat(8);
//! let (mut y, mut u, mut v) = ([0; 8], [0; 2], [0; 2]);
//!
//! bgra_to_yuv420(
//!     Plane { data: &red, stride: 16 },
//!     &mut Yuv420Mut {
//!         y: PlaneMut { data: &mut y, stride: 4 },
//!         u: PlaneMut { data: &mut u, stride: 2 },
//!         v: PlaneMut { data: &mut v, stride: 2 },
//!     },
//!     size,
//! )?;
//!
//! assert_eq!((y, u, v), ([53; 8], [99; 2], [255; 2]));
//! # Ok(())
//! # }
//! ```

#![forbid(unsafe_code)]

mod avc444;
mod convert;
mod error;
mod picture;
mod plane;
mod regions;
pub mod scalar;
mod scale;
mod simd;
mod yuv;
mod yuv444;

pub use avc444::{
    avc444_to_bgra, avc444_to_yuv444, bgra_to_avc444, bgra_to_avc444_blocks, bgra_to_avc444_changes, Avc444,
    Avc444Block, Avc444Changes, Avc444Layout, Avc444Mut, ChromaFilter,
};
pub use convert::{
    bgra_row_to_luma, bgra_rows_to_chroma, bgra_to_yuv420, bgra_to_yuv420_rect, yuv420_row_to_bgra, yuv420_to_bgra,
    yuv420_to_bgra_rect,
};
pub use error::{ConvertError, PlaneName};
pub use picture::{Nv12, Picture420};
pub use plane::{Plane, PlaneMut, Rect, Size, Yuv420, Yuv420Mut, Yuv444, Yuv444Mut};
pub use regions::{
    bgra_to_yuv420_rects, bgra_to_yuv444_rects, nv12_to_bgra_rects, yuv420_to_bgra_rects, yuv444_to_bgra_rects, Threads,
};
pub use scale::scale_bgra;
pub use yuv::{yuv_to_bgra, ChromaFormat, Matrix, Range, YuvFormat, YuvImage};
pub use yuv444::{bgra_row_to_yuv444, bgra_to_yuv444, yuv444_row_to_bgra, yuv444_to_bgra};

#[cfg(test)]
use libloading as _; // Only used by the integration tests.
