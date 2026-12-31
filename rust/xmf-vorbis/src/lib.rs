//! Decodes Vorbis sound for XMF, without any C dependency.
//!
//! [`Decoder`] takes the private data of a WebM track and its packets, and gives samples, the same as those of libvorbis.
//!
//! This is derived from libvorbis. See `PORTING.md` and `LICENSE-libvorbis`.

#![forbid(unsafe_code)]
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::float_cmp,
    clippy::needless_range_loop,
    clippy::similar_names
)]

#[cfg(test)]
use {libloading as _, md5 as _}; // Used by the integration tests.

mod bits;
mod codebook;
#[allow(clippy::excessive_precision)] // These are the numbers of libvorbis.
mod decibels;
mod decoder;
mod floor0;
mod floor1;
mod header;
mod mdct;
mod residue;
mod sample;
mod vector;
mod window;

pub use decoder::Decoder;
pub use sample::Sample;

/// The most channels of a stream. Vorbis can have more, but does not tell what they are.
pub const MAX_CHANNELS: usize = 8;

/// Why a decoder was not made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum HeaderError {
    /// The data does not have the headers of a Vorbis stream, or they are damaged.
    Invalid,
    /// There are more than [`MAX_CHANNELS`] channels.
    TooManyChannels,
    /// The codebooks need too much memory. They are always small in the files of encoders.
    TooLarge,
}

impl std::fmt::Display for HeaderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Invalid => "the headers of the Vorbis stream are damaged",
            Self::TooManyChannels => "the Vorbis stream has more than 8 channels",
            Self::TooLarge => "the codebooks of the Vorbis stream are too large",
        })
    }
}

impl std::error::Error for HeaderError {}

/// Why a packet was not decoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum DecodeError {
    /// The data is not a packet of Vorbis sound.
    InvalidPacket,
    /// The output is shorter than the packet.
    BufferTooSmall,
}

impl std::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::InvalidPacket => "the data is not a packet of Vorbis sound",
            Self::BufferTooSmall => "the output is shorter than the Vorbis packet",
        })
    }
}

impl std::error::Error for DecodeError {}
