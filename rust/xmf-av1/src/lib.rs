//! Decodes and encodes AV1 for XMF, without any C dependency.
//!
//! [`Decoder`] takes the packets of a stream and gives [`Frame`]s: 8 and 10 bits, 4:2:0, 4:4:4 and monochrome.
//! [`Encoder`] records a screen, and [`encode_picture`] makes the data of an AVIF file: 8 bits, 4:2:0, and monochrome for
//! single pictures.
//!
//! The code is our own, written from the AV1 specification. See `PORTING.md`.

#![forbid(unsafe_code)]
// The items are public inside of the crate. Only what this file exports is public.
#![allow(unreachable_pub)]
// A codec converts integers all the time, and its inner functions have to be inlined to use vectors.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::incompatible_msrv, // `clippy.toml` has the version of the other crates.
    clippy::inline_always,
    clippy::needless_range_loop,
    clippy::similar_names,
    clippy::too_many_arguments,
    clippy::type_complexity,
    clippy::useless_let_if_seq,
    single_use_lifetimes // An `impl Trait` cannot have an anonymous one.
)]
#![cfg_attr(test, allow(clippy::unwrap_used))]

#[cfg(test)]
use {md5 as _, xmf_vp9 as _}; // Used by the integration tests and by an example.

mod bits;
mod block;
mod configuration;
mod decoder;
#[allow(dead_code, unused_imports)] // Parts of it are still being written.
mod encoder;
mod entropy;
mod error;
mod filter;
mod frame;
mod header;
mod memory;
mod obu;
mod picture;
mod predict;
mod recon;
mod sample;
#[cfg(target_feature = "simd128")]
mod simd128;
mod tables;
mod threads;
mod transform;
mod types;
mod vector;

pub use configuration::configuration_record;
pub use decoder::{Decoder, DecoderConfig};
pub use encoder::{
    encode_picture, ConfigError, EncodeError, Encoder, EncoderConfig, Image, ImagePlane, Packet, PictureConfig,
};
pub use error::DecodeError;
pub use frame::{ChromaFormat, ColorRange, Frame, Plane};
