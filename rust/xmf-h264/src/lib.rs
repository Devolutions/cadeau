//! Decodes and encodes H.264 for XMF, without any C dependency.
//!
//! [`Encoder`] takes [`Image`]s and gives [`Packet`]s. [`Decoder`] takes the access units of a stream and gives
//! [`Frame`]s.
//!
//! This crate is derived from openh264, which is distributed under the license in `LICENSE-openh264`.

#![forbid(unsafe_code)]

#[cfg(test)]
use {libloading as _, md5 as _, xmf_mp4 as _}; // Used by the integration tests.

// Samples, transforms and predictions that the decoder and the encoder share.
#[allow(
    unreachable_pub,
    clippy::cast_lossless,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::inline_always,
    clippy::needless_range_loop,
    clippy::similar_names,
    clippy::too_many_arguments
)]
mod common;
// The decoder follows the names of the specification only where that helps. Most of its numbers are small, and it checks
// those of the stream when it reads them.
#[allow(
    unreachable_pub,
    clippy::cast_lossless,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::inline_always,
    clippy::needless_range_loop,
    clippy::similar_names,
    clippy::too_many_arguments
)]
mod decoder;
#[allow(
    clippy::cast_lossless,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::inline_always,
    clippy::similar_names,
    clippy::too_many_arguments
)]
mod encoder;
mod error;
mod frame;

pub use decoder::{access_units, AccessUnits, ColorInfo, Decoder, DecoderConfig};
pub use encoder::{
    ColorDescription, Complexity, ConfigError, Content, EncodeError, Encoder, EncoderConfig, EntropyCoding, FrameFlags,
    Image, ImagePlane, Packet, RateControl,
};
pub use error::DecodeError;
pub use frame::{Frame, Plane};
