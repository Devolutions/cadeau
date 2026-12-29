//! C interface of XPP, the image primitives of Cadeau.
//!
//! CMake builds this crate as the static library `xpp`, which replaces the C, SIMD and Halide code that had the same
//! functions. The declarations are in `include/xpp`, and each module here has the functions of the header with the same
//! name. The work is done by the `xmf-xpp` crate, which has no unsafe code.
//!
//! See `PORTING.md` for what differs from the C code.
//!
//! # Safety
//!
//! Every pointer must be null or valid for the documented use, as for any C function. An image is given by the address of
//! its top row and by its step, the distance in bytes from a row to the next one. A negative step is for rows that go up in
//! memory, also in the unsigned parameters. Only the pixels are used, never what is between the rows.
//!
//! Arguments that cannot be right give [`XPP_FAILURE`] rather than undefined behavior: null pointers, sizes that do not fit
//! in memory, and 16-bit planes with an odd address, or an odd step between rows. An empty image is accepted, whatever its pointers are.

mod color;
mod compare;
mod copy;
mod large;
mod math;
mod pool;
mod primitive;
mod simd;
mod threads;
mod tiles;
mod uncached;
mod vectors;

#[cfg(test)]
use libloading as _; // Used by the integration tests.

pub use color::*;
pub use compare::*;
pub use copy::*;
pub use math::*;
pub use primitive::*;
pub use simd::*;
pub use threads::*;
pub use xpp_ffi_rows::{XppStatus, XPP_FAILURE, XPP_SUCCESS};
pub use xpp_ffi_ycbcr::*;
