use core::fmt;

use xmf_webm::CodecId;

/// Codecs that can be decoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum VideoCodec {
    /// VP8.
    Vp8,
    /// VP9.
    Vp9,
    /// AV1.
    Av1,
    /// H.264, also named AVC.
    H264,
}

impl VideoCodec {
    /// Returns the codec of a WebM track, or `None` if it is another one.
    #[must_use]
    pub fn from_webm(codec: &CodecId) -> Option<Self> {
        match codec {
            CodecId::Vp8 => Some(Self::Vp8),
            CodecId::Vp9 => Some(Self::Vp9),
            CodecId::Av1 => Some(Self::Av1),
            _ => None,
        }
    }
}

impl fmt::Display for VideoCodec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Vp8 => "VP8",
            Self::Vp9 => "VP9",
            Self::Av1 => "AV1",
            Self::H264 => "H.264",
        })
    }
}
