//! JPEG pictures, in safe Rust.
//!
//! [`Decoder`] gives the same pixels as libjpeg-turbo with its default settings, for baseline and progressive pictures.
//!
//! This software is based in part on the work of the Independent JPEG Group.

#![forbid(unsafe_code)]

// The format limits the ranges of the values, and some of them must wrap as in the C code.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::inline_always,
    clippy::similar_names
)]
mod decoder;
mod error;
mod memory;
mod pixels;
#[allow(clippy::inline_always)]
mod simd;

pub use decoder::Decoder;
pub use error::DecodeError;
pub use pixels::PixelBuffer;

#[cfg(test)]
use {libloading as _, md5 as _}; // Used by the integration tests.
