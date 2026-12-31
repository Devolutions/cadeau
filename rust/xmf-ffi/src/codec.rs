//! Codecs of the recorder.

use xmf_media::VideoCodec;

/// Codec of a recording. It also chooses the format of the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Codec {
    #[default]
    Vp8,
    Vp9,
    Av1,
    H264,
}

impl Codec {
    /// Returns the codec for a value of `XmfRecorderCodec`, or `None` if this library cannot encode with it.
    pub(crate) fn from_c(codec: u32) -> Option<Self> {
        match codec {
            0 => Some(Self::Vp8),
            1 => Some(Self::Vp9),
            2 => Some(Self::Av1),
            3 => Some(Self::H264),
            _ => None,
        }
    }

    /// Whether the file can also have sound, events and tags, and be encrypted.
    pub(crate) fn supports_extras(self) -> bool {
        self != Self::H264
    }

    /// Whether an odd size would lose its last column or row.
    pub(crate) fn needs_even_size(self) -> bool {
        self == Self::H264
    }

    pub(crate) fn video(self) -> VideoCodec {
        match self {
            Self::Vp8 => VideoCodec::Vp8,
            Self::Vp9 => VideoCodec::Vp9,
            Self::Av1 => VideoCodec::Av1,
            Self::H264 => VideoCodec::H264,
        }
    }

    /// Longest duration of a frame, in milliseconds. MP4 players support a little more than 6 hours.
    pub(crate) fn max_duration(self) -> Option<u64> {
        (self == Self::H264).then_some(5 * 3_600_000)
    }
}
