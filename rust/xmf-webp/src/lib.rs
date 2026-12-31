//! WebP pictures, in safe Rust.
//!
//! [`Decoder`] gives the same pixels as libwebp, for lossy and lossless pictures, with their transparency.
//!
//! [`encode_lossless`] and [`encode_lossy`] make files.

#![forbid(unsafe_code)]

// The formats limit the ranges of the values.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
mod alpha;
#[allow(clippy::inline_always)] // Its closures must be inlined in the loops.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
mod color;
#[allow(clippy::cast_possible_truncation)]
mod container;
mod decoder;
mod encoder;
mod error;
#[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap, clippy::inline_always)]
mod lossless;
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::inline_always
)]
mod lossy;
mod memory;
mod pixels;
#[allow(clippy::inline_always)]
mod simd;

pub use container::Compression;
pub use decoder::Decoder;
pub use encoder::{encode_lossless, encode_lossy, LosslessLevel, LossyQuality};
pub use error::{DecodeError, EncodeError};
pub use pixels::PixelBuffer;

#[cfg(test)]
use {libloading as _, md5 as _}; // Used by the integration tests.
