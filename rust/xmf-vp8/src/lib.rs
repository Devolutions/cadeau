//! Encodes and decodes VP8 for XMF, without any C dependency.
//!
//! [`Decoder`] takes the packets of a stream and gives [`Frame`]s. It accepts and rejects the same streams as libvpx,
//! and gives the same samples.
//!
//! [`decode_key_frame`] decodes a single picture, with less memory.
//!
//! [`Encoder`] takes [`Image`]s and gives [`Packet`]s, in real time. At a fixed speed, its packets are those of libvpx.
//!
//! [`encode_key_frame`] encodes a single picture, with less memory.
//!
//! This is a port of libvpx. See `PORTING.md` and `LICENSE-libvpx`.

#![forbid(unsafe_code)]

#[cfg(test)]
use {libloading as _, md5 as _}; // Used by the integration tests.

// The codec computes on samples and coefficients whose ranges the format limits.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::needless_range_loop,
    clippy::similar_names,
    clippy::too_many_arguments
)]
mod common;
#[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap, clippy::cast_sign_loss)]
mod decoder;
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::needless_range_loop,
    clippy::similar_names,
    clippy::too_many_arguments
)]
mod encoder;
mod error;
mod frame;

pub use decoder::{decode_key_frame, Decoder, DecoderConfig, PictureRows};
pub use encoder::{
    encode_key_frame, ConfigError, EncodeError, Encoder, EncoderConfig, FrameFlags, Image, ImagePlane, Packet,
    RateControlMode, References, ScreenContent, Speed, Timebase,
};
pub use error::DecodeError;
pub use frame::{Frame, Plane};
