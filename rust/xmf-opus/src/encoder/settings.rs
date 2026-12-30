//! What can be chosen for the encoder.

use crate::{Bandwidth, Channels};

/// What the sound is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Application {
    /// Voices that must be easy to understand, at low bitrates.
    Voice,
    /// Any sound, as close as possible to the original.
    Audio,
    /// The shortest delay. This never uses the codec for voices.
    LowDelay,
}

/// How many bits the packets use.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Bitrate {
    /// Chosen from the sample rate and the channels.
    #[default]
    Auto,
    /// As many as fit in a packet.
    Max,
    /// From 500 to 750,000 for each channel.
    BitsPerSecond(u32),
}

/// How the size of the packets changes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum RateControl {
    /// The size depends on the sound only.
    Variable,
    /// The size depends on the sound, with a limit over a short time. This is the default.
    #[default]
    ConstrainedVariable,
    /// All the packets have the same size.
    Constant,
}

/// The kind of sound.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Signal {
    /// The encoder finds it.
    #[default]
    Auto,
    /// A voice.
    Voice,
    /// Music.
    Music,
}

/// Whether packets have a copy of the previous one at a low bitrate, for when it is lost.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ErrorCorrection {
    /// Never.
    #[default]
    Off,
    /// When [`EncoderSettings::loss_percent`] is high enough. This can change the codec for music.
    On,
    /// The same, but music keeps its codec, which cannot do it.
    VoiceOnly,
}

/// The settings of an [`Encoder`](crate::Encoder).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EncoderSettings {
    /// The average bitrate.
    pub bitrate: Bitrate,
    /// How the size of the packets changes.
    pub rate_control: RateControl,
    /// From 0 for the fastest, to 10 for the best quality. The default is 9.
    pub complexity: u8,
    /// The kind of sound.
    pub signal: Signal,
    /// The channels of the packets, or none if the encoder chooses.
    pub channels: Option<Channels>,
    /// The bandwidth, or none if the encoder chooses.
    pub bandwidth: Option<Bandwidth>,
    /// The highest bandwidth that the encoder can choose.
    pub max_bandwidth: Bandwidth,
    /// Makes packets of one byte when there is nothing to hear. They do not need to be stored or sent.
    pub dtx: bool,
    /// Copies of the previous packets.
    pub error_correction: ErrorCorrection,
    /// The packets that are expected to be lost, in percent.
    pub loss_percent: u8,
    /// Bits of precision of the samples, from 8 to 24. What is below is silence.
    pub depth: u8,
    /// Makes frames that need the previous ones less. This costs quality.
    pub independent: bool,
    /// Never inverts the phase of a channel, which is better for a later mix of both.
    pub no_phase_inversion: bool,
}

impl Default for EncoderSettings {
    fn default() -> Self {
        Self {
            bitrate: Bitrate::default(),
            rate_control: RateControl::default(),
            complexity: 9,
            signal: Signal::default(),
            channels: None,
            bandwidth: None,
            max_bandwidth: Bandwidth::Full,
            dtx: false,
            error_correction: ErrorCorrection::default(),
            loss_percent: 0,
            depth: 24,
            independent: false,
            no_phase_inversion: false,
        }
    }
}

impl EncoderSettings {
    /// Replaces what is out of range with the nearest valid value.
    pub(super) fn valid(mut self, channels: usize) -> Self {
        if let Bitrate::BitsPerSecond(rate) = &mut self.bitrate {
            *rate = (*rate).clamp(500, 750_000 * channels as u32);
        }
        self.complexity = self.complexity.min(10);
        self.loss_percent = self.loss_percent.min(100);
        self.depth = self.depth.clamp(8, 24);
        self
    }
}

/// Why samples were not encoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum EncodeError {
    /// The duration of the samples is not one that a packet can have.
    InvalidDuration,
    /// The buffer is too short for the packet.
    BufferTooSmall,
    /// The parts of the encoder do not agree. This is a bug.
    Internal,
}

impl std::fmt::Display for EncodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::InvalidDuration => "an Opus packet cannot have this duration",
            Self::BufferTooSmall => "the buffer is too short for the Opus packet",
            Self::Internal => "the Opus encoder has a bug",
        })
    }
}

impl std::error::Error for EncodeError {}
