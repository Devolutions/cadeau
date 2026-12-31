use core::fmt;

use xmf_webm::{Av1Config, CodecId, Vp9Config};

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

    /// Tells whether decoding can start at a packet, and gives a picture then. H.264 must have start codes.
    ///
    /// This only reads the start of the packet. The rest can still be damaged.
    #[must_use]
    pub fn is_key_frame(self, packet: &[u8]) -> bool {
        match self {
            Self::Vp8 => {
                // The first bits tell that it is not a key frame, its version, and that it is shown.
                let is_shown_key = |tag: &u8| tag & 0x01 == 0 && tag & 0x10 != 0;
                packet.first().is_some_and(is_shown_key) && packet.get(3..6) == Some(&[0x9D, 0x01, 0x2A])
            }
            Self::Vp9 => {
                // After the marker, the profile and two other flags. Profile 3 has one more bit.
                let is_shown = |start: &u8| {
                    let has_more = start & 0x30 == 0x30;
                    start & (if has_more { 0x01 } else { 0x02 }) != 0
                };
                Vp9Config::from_packet(packet).is_some() && packet.first().is_some_and(is_shown)
            }
            Self::Av1 => Av1Config::is_key_frame(packet),
            Self::H264 => {
                const IDR_SLICE: u8 = 5;
                let is_key_unit = |bytes: &[u8]| bytes[..3] == [0, 0, 1] && bytes[3] & 0x1F == IDR_SLICE;
                packet.windows(4).any(is_key_unit)
            }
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
