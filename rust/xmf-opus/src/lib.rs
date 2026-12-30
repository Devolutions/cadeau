//! Encodes and decodes Opus for XMF, without any C dependency.
//!
//! [`Encoder`] takes samples and makes packets of 2.5 to 120 ms.
//! [`Decoder`] takes the packets of a stream and gives samples, the same as the floating point version of libopus.
//!
//! This is a port of libopus. See `PORTING.md` and `LICENSE-libopus`.

#![forbid(unsafe_code)]

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
use safe_arch as _; // Not used yet.
#[cfg(test)]
use {libloading as _, md5 as _, xmf_webm as _}; // Used by the integration tests.

#[allow(
    clippy::approx_constant, // The constants of libopus have fewer digits.
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::excessive_precision,
    clippy::float_cmp,
    clippy::inline_always,
    clippy::manual_clamp, // Not the same for numbers that are not finite.
    clippy::needless_range_loop,
    clippy::neg_cmp_op_on_partial_ord,
    clippy::similar_names,
    clippy::too_many_arguments,
    clippy::useless_let_if_seq
)]
mod analysis;
#[allow(
    clippy::approx_constant, // The constants of libopus have fewer digits.
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::excessive_precision,
    clippy::float_cmp,
    clippy::inline_always,
    clippy::manual_clamp, // Not the same for numbers that are not finite.
    clippy::needless_range_loop,
    clippy::neg_cmp_op_on_partial_ord,
    clippy::similar_names,
    clippy::too_many_arguments,
    clippy::useless_let_if_seq
)]
mod celt;
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::manual_clamp
)]
mod decoder;
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::manual_clamp,
    clippy::neg_cmp_op_on_partial_ord
)]
mod encoder;
mod header;
#[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap, clippy::cast_sign_loss)]
mod math;
#[allow(clippy::cast_possible_truncation)]
mod packet;
#[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap, clippy::cast_sign_loss)]
mod range;
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::manual_clamp,
    clippy::needless_range_loop,
    clippy::similar_names,
    clippy::too_many_arguments
)]
mod silk;
#[allow(clippy::manual_clamp, clippy::neg_cmp_op_on_partial_ord)]
mod soft_clip;

pub use decoder::{Decoder, Sample};
pub use encoder::{
    Application, Bitrate, EncodeError, Encoder, EncoderSettings, ErrorCorrection, InputSample, RateControl, Signal,
    MAX_PACKET_BYTES,
};
pub use header::StreamHeader;
pub use packet::packet_len;

/// The sample rates of the input of the encoder and of the output of the decoder.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SampleRate {
    /// 8 kHz
    Hz8000,
    /// 12 kHz
    Hz12000,
    /// 16 kHz
    Hz16000,
    /// 24 kHz
    Hz24000,
    /// 48 kHz
    Hz48000,
}

impl SampleRate {
    /// Samples per second.
    #[must_use]
    pub fn hertz(self) -> usize {
        match self {
            Self::Hz8000 => 8000,
            Self::Hz12000 => 12000,
            Self::Hz16000 => 16000,
            Self::Hz24000 => 24000,
            Self::Hz48000 => 48000,
        }
    }
}

/// The number of channels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Channels {
    /// One channel.
    Mono,
    /// Left and right.
    Stereo,
}

impl Channels {
    /// 1 or 2
    #[must_use]
    pub fn count(self) -> usize {
        match self {
            Self::Mono => 1,
            Self::Stereo => 2,
        }
    }
}

/// The highest frequency of a packet.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Bandwidth {
    /// 4 kHz
    Narrow,
    /// 6 kHz
    Medium,
    /// 8 kHz
    Wide,
    /// 12 kHz
    SuperWide,
    /// 20 kHz
    Full,
}

impl Bandwidth {
    fn lower(self) -> Option<Self> {
        match self {
            Self::Narrow => None,
            Self::Medium => Some(Self::Narrow),
            Self::Wide => Some(Self::Medium),
            Self::SuperWide => Some(Self::Wide),
            Self::Full => Some(Self::SuperWide),
        }
    }
}

/// Why a packet was not decoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum DecodeError {
    /// The data is not an Opus packet.
    InvalidPacket,
    /// The output is shorter than the packet.
    BufferTooSmall,
    /// The duration of lost samples is not a multiple of 2.5 ms.
    InvalidDuration,
    /// A frame has errors.
    Corrupt,
}

impl std::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::InvalidPacket => "the data is not an Opus packet",
            Self::BufferTooSmall => "the output is shorter than the Opus packet",
            Self::InvalidDuration => "the duration of lost samples is not a multiple of 2.5 ms",
            Self::Corrupt => "an Opus frame has errors",
        })
    }
}

impl std::error::Error for DecodeError {}
