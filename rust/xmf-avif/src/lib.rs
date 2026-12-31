//! Loads AVIF pictures for XMF, without any C dependency.
//!
//! An AVIF file has AV1 key frames in the boxes of HEIF, which are those of MP4. [`Decoder`] reads the boxes, decodes the
//! frames with `xmf-av1`, and gives rows of BGRA pixels.
//!
//! It accepts 8 and 10 bits, 4:2:0, 4:4:4 and gray, transparency, pictures made of a grid of tiles, crops, rotations and
//! mirrors. Of an animation, it only gives the main picture. See `PORTING.md`.

#![forbid(unsafe_code)]
#![allow(clippy::incompatible_msrv)] // `clippy.toml` has the version of the other crates.

#[cfg(test)]
use md5 as _; // Used by the tests of whole files.

mod boxes;
mod color;
mod container;
mod decoder;
mod error;
mod memory;
mod pixels;
mod transform;

pub use decoder::Decoder;
pub use error::DecodeError;
pub use pixels::PixelBuffer;
