//! SILK, the part of Opus for speech.

mod decoder;
mod encoder;
mod fixed;
mod gains;
mod lpc;
mod nlsf;
mod pitch;
mod pulses;
mod resampler;
mod side_info;
mod stereo;
mod tables;

use std::fmt;

pub(crate) use decoder::{Decoder, DecoderControl, LostFlag};
pub(crate) use encoder::{Encoder, EncoderControl, Prefill};
pub(crate) use fixed::{lin2log, log2lin, smlawb, smulww};

/// Frames of 20 ms in a packet.
const MAX_FRAMES: usize = 3;
/// Subframes of 5 ms in a frame.
const MAX_SUBFRAMES: usize = 4;
const MAX_RATE_KHZ: usize = 16;
const MAX_SUBFRAME_LENGTH: usize = 5 * MAX_RATE_KHZ;
const MAX_FRAME_LENGTH: usize = MAX_SUBFRAMES * MAX_SUBFRAME_LENGTH;
/// The past that long-term prediction needs, in ms.
const LTP_MEMORY_MS: usize = 20;
const MAX_LTP_MEMORY: usize = LTP_MEMORY_MS * MAX_RATE_KHZ;
const MIN_LPC_ORDER: usize = 10;
const MAX_LPC_ORDER: usize = 16;
const LTP_ORDER: usize = 5;
/// The adjustment of quantized samples towards zero.
const QUANT_LEVEL_ADJUST_Q10: i32 = 80;

/// What SILK cannot do, or a bug in its caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SilkError {
    /// The sampling rate is not one of the supported ones.
    SampleRate,
    /// The duration of the packet is not one of the supported ones.
    FrameSize,
    /// The number of channels is not 1 or 2.
    Channels,
    /// The complexity is not between 0 and 10.
    Complexity,
    /// The packet loss is not between 0 and 100%.
    PacketLoss,
    /// A buffer has not the right length.
    BufferLength,
}

impl fmt::Display for SilkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::SampleRate => "unsupported sampling rate",
            Self::FrameSize => "unsupported packet duration",
            Self::Channels => "unsupported number of channels",
            Self::Complexity => "unsupported complexity",
            Self::PacketLoss => "unsupported packet loss",
            Self::BufferLength => "wrong buffer length",
        })
    }
}

impl std::error::Error for SilkError {}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SignalType {
    /// Background noise.
    #[default]
    Inactive = 0,
    Unvoiced = 1,
    Voiced = 2,
}

/// How the parameters of a frame depend on the ones of the previous frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Conditional {
    Independent,
    /// Independent, but without the scaling of long-term prediction that limits the effect of lost packets.
    IndependentNoLtpScaling,
    Dependent,
}
