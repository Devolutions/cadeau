//! Decodes and encodes VP9 for XMF, without any C dependency.
//!
//! [`Decoder`] takes the packets of a stream and gives [`Frame`]s. It accepts and rejects the same streams as libvpx,
//! and gives the same samples.
//!
//! [`Encoder`] takes [`Image`]s and gives [`Packet`]s, in real time. With one thread, the packets are
//! those of libvpx.
//!
//! The decoder comes from the `filmcraft-vp9` crate, and the encoder from libvpx. See `NOTICE.md`.

#![forbid(unsafe_code)]

#[cfg(test)]
use {libloading as _, md5 as _}; // Used by the integration tests.

#[allow(unreachable_pub, clippy::inline_always)]
mod bytes;
// The codec follows the names, integer types and structure of the specification.
#[allow(
    unreachable_pub,
    clippy::cast_lossless,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::inline_always,
    clippy::needless_range_loop,
    clippy::similar_names,
    clippy::too_many_arguments,
    clippy::type_complexity,
    clippy::useless_let_if_seq
)]
mod codec;
mod decoder;
// Like the original, the encoder mixes integer types all the time.
#[allow(
    unreachable_pub,
    clippy::cast_lossless,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::inline_always,
    clippy::needless_range_loop,
    clippy::similar_names,
    clippy::too_many_arguments,
    clippy::type_complexity
)]
mod encoder;
mod error;
mod frame;
#[allow(unreachable_pub, clippy::cast_possible_truncation, clippy::inline_always)]
// The values are in the range of the lanes.
mod lanes;
#[allow(clippy::cast_possible_truncation, clippy::inline_always)]
mod lanes_avx2;
#[cfg(target_feature = "simd128")]
#[allow(unreachable_pub, clippy::inline_always)]
mod simd128;
#[allow(unreachable_pub, clippy::inline_always)]
mod view;

pub use decoder::{Decoder, DecoderConfig};
pub use encoder::{
    ConfigError, EncodeError, Encoder, EncoderConfig, FrameFlags, Image, ImagePlane, Packet, References, Speed,
    Timebase,
};
pub use error::DecodeError;
pub use frame::{ChromaFormat, ColorRange, ColorSpace, Frame, Plane};
