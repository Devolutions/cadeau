//! Compares, copies and converts images for XMF.
//!
//! This replaces `libxpp`, including its SIMD and Halide versions, and gives the same bytes. See
//! `PORTING.md` for the C names and the few differences.
//!
//! Pixels are 4 bytes, in B, G, R, A order. Images are given as a [`Plane`] or a [`PlaneMut`],
//! whose rows can go up or down in memory. Arguments are checked before anything is written, so a
//! function that fails changes nothing, and none of them panics.
//!
//! # Examples
//!
//! ```
//! use xmf_xpp::{compare32, copy_rect, Plane, PlaneMut, Rect, Size};
//!
//! # fn main() -> Result<(), xmf_xpp::PlaneError> {
//! let size = Size { width: 40, height: 20 };
//! let old = vec![0; 160 * 20];
//! let mut new = old.clone();
//!
//! // Copies 2x2 white pixels to column 17 of row 3.
//! let white = [255; 16];
//! let mut dst = PlaneMut { data: &mut new, start: 3 * 160 + 17 * 4, stride: 160 };
//! copy_rect(Plane::new(&white, 8), &mut dst, Size { width: 2, height: 2 })?;
//!
//! // Changes are reported as whole 16x16 tiles.
//! let changed = compare32(Plane::new(&old, 160), Plane::new(&new, 160), size)?;
//! assert_eq!(changed, Some(Rect { x: 16, y: 0, width: 16, height: 16 }));
//! # Ok(())
//! # }
//! ```

#![forbid(unsafe_code)]

mod a710;
mod alpha;
mod compare;
mod copy;
mod error;
mod math;
mod pixels;
mod plane;
pub mod rows;
mod ycocg;
mod ycocg420;

pub use a710::{a710_to_bgra, bgra_to_a710};
pub use alpha::{multiply_alpha, multiply_alpha_in_place, unmultiply_alpha, unmultiply_alpha_in_place};
pub use compare::{compare32, compare8};
pub use copy::{copy_rect, move_rect};
pub use error::{PlaneError, PlaneName};
pub use math::{div_c, mul_c};
pub use plane::{Plane, PlaneMut};
/// Conversions between BGRA and YCbCr 4:2:0, with their own plane types.
pub use xmf_color as ycbcr;
pub use xmf_color::{Rect, Size};
pub use ycocg::{bgra_to_ycocg, ycocg_to_bgra};
pub use ycocg420::{bgra_to_ycocg420, ycocg420_to_bgra};

#[cfg(test)]
use libloading as _; // Only used by the integration tests.
