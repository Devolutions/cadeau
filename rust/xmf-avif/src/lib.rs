//! Loads and saves AVIF pictures for XMF, without any C dependency.
//!
//! An AVIF file has AV1 key frames in the boxes of HEIF, which are those of MP4. [`Decoder`] reads the boxes, decodes the
//! frames with `xmf-av1`, and gives rows of BGRA pixels. [`encode`] does the opposite.
//!
//! The decoder accepts 8 and 10 bits, 4:2:0, 4:4:4 and gray, transparency, pictures made of a grid of tiles, crops, rotations and
//! mirrors. Of an animation, it only gives the main picture. The encoder
//! writes 8 bits and 4:2:0, with or without transparency, and always loses something. See `PORTING.md`.

#![forbid(unsafe_code)]
#![allow(clippy::incompatible_msrv)] // `clippy.toml` has the version of the other crates.
#![cfg_attr(test, allow(clippy::unwrap_used))]

#[cfg(test)]
use md5 as _; // Used by the tests of whole files.

mod boxes;
mod color;
mod container;
mod decoder;
mod encoder;
mod error;
mod memory;
mod pixels;
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // The samples are from 0 to 255.
mod samples;
mod transform;
#[allow(clippy::cast_possible_truncation)] // The size of the whole file is checked.
mod writer;

pub use decoder::Decoder;
pub use encoder::{encode, Quality};
pub use error::{DecodeError, EncodeError};
pub use pixels::PixelBuffer;
