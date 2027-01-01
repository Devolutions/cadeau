use core::fmt;

use xmf_webm::{Av1Config, CodecId, Vp9Config};

/// Name of H.264 in Matroska files.
pub(crate) const H264_ID: &[u8] = b"V_MPEG4/ISO/AVC";

/// Codecs of the pictures. AV1 and H.264 have a feature: see [`is_supported`](Self::is_supported).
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
    /// Whether the feature of the codec is on, so that it can be decoded and encoded.
    #[must_use]
    pub const fn is_supported(self) -> bool {
        match self {
            Self::Vp8 | Self::Vp9 => true,
            Self::Av1 => cfg!(feature = "av1"),
            Self::H264 => cfg!(feature = "h264"),
        }
    }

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

    /// Returns the codec of a track of any Matroska file, or `None` if it is another one.
    ///
    /// The packets of H.264 then have no start codes: [`xmf_mp4::DecoderConfig`] adds them.
    #[must_use]
    pub fn from_matroska(codec: &CodecId) -> Option<Self> {
        match codec {
            CodecId::Other(id) if id == H264_ID => Some(Self::H264),
            _ => Self::from_webm(codec),
        }
    }

    /// Returns the codec of an MP4 track, or `None` if it is another one.
    #[must_use]
    pub fn from_mp4(codec: xmf_mp4::Codec) -> Option<Self> {
        match codec {
            xmf_mp4::Codec::Vp8 => Some(Self::Vp8),
            xmf_mp4::Codec::Vp9 => Some(Self::Vp9),
            xmf_mp4::Codec::Av1 => Some(Self::Av1),
            xmf_mp4::Codec::H264 => Some(Self::H264),
            _ => None,
        }
    }

    /// Returns the codec of an MP4 track with this video.
    #[must_use]
    pub fn to_mp4(self) -> xmf_mp4::Codec {
        match self {
            Self::Vp8 => xmf_mp4::Codec::Vp8,
            Self::Vp9 => xmf_mp4::Codec::Vp9,
            Self::Av1 => xmf_mp4::Codec::Av1,
            Self::H264 => xmf_mp4::Codec::H264,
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

    /// Returns the width and the height of the pictures that start with a key frame. They are not known for H.264.
    pub(crate) fn key_frame_size(self, packet: &[u8]) -> Option<(u32, u32)> {
        let size = match self {
            Self::Vp8 => {
                // The first two bits of each number are for its display.
                let side = |bytes: &[u8]| u32::from(u16::from_le_bytes([bytes[0], bytes[1]]) & 0x3FFF);
                let sides = packet.get(6..10)?;
                return Some((side(&sides[..2]), side(&sides[2..])));
            }
            Self::Vp9 => Vp9Config::from_packet(packet)?.size(),
            Self::Av1 => Av1Config::from_packet(packet)?.size(),
            Self::H264 => return None,
        };
        Some((size.width, size.height))
    }

    /// Tells whether a packet can have a frame that is not shown, which can already have what comes later.
    ///
    /// This is also true for a packet that cannot be read.
    pub(crate) fn may_hide_frame(self, packet: &[u8]) -> bool {
        match self {
            Self::Vp8 => packet.first().is_some_and(|tag| tag & 0x10 == 0),
            Self::Vp9 => {
                let (Some(first), Some(last)) = (packet.first(), packet.last()) else {
                    return false;
                };
                // The end tells that there are several frames, and how many.
                let has_several = last & 0xE0 == 0xC0 && last & 0x07 != 0;
                let header = if first & 0x30 == 0x30 { *first } else { first >> 1 };
                let (shows_older, is_shown) = (header & 0x04 != 0, header & 0x01 != 0);
                has_several || !(shows_older || is_shown)
            }
            Self::Av1 => av1_may_hide_frame(packet).unwrap_or(true),
            // It has no such frames.
            Self::H264 => false,
        }
    }
}

/// Reads the units of an AV1 packet. Returns `None` if this fails.
fn av1_may_hide_frame(mut packet: &[u8]) -> Option<bool> {
    const FRAME_HEADER: u8 = 3;
    const FRAME: u8 = 6;

    while let Some((header, mut rest)) = packet.split_first() {
        if header & 0x04 != 0 {
            rest = rest.get(1..)?;
        }
        let len = if header & 0x02 == 0 {
            rest.len()
        } else {
            let (len, after) = read_leb128(rest)?;
            rest = after;
            len
        };
        let unit = rest.get(..len)?;
        if matches!(header >> 3 & 0x0F, FRAME_HEADER | FRAME) {
            let start = unit.first()?;
            let (shows_older, is_shown) = (start & 0x80 != 0, start & 0x10 != 0);
            if !(shows_older || is_shown) {
                return Some(true);
            }
        }
        packet = &rest[len..];
    }
    Some(false)
}

/// Reads the size of an AV1 unit. Also returns what comes after it.
fn read_leb128(data: &[u8]) -> Option<(usize, &[u8])> {
    const MAX_LEN: usize = 8;

    let mut value = 0u64;
    for (index, byte) in data.iter().enumerate().take(MAX_LEN) {
        value |= u64::from(byte & 0x7F) << (7 * index);
        if byte & 0x80 == 0 {
            return Some((usize::try_from(value).ok()?, &data[index + 1..]));
        }
    }
    None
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_that_are_not_shown_are_found() {
        let cases: [(VideoCodec, &[u8], bool); 16] = [
            (VideoCodec::Vp8, &[0x10, 0, 0], false),
            (VideoCodec::Vp8, &[0x01, 0, 0], true),
            (VideoCodec::Vp8, &[], false),
            // Shown, not shown, and one that shows an older frame.
            (VideoCodec::Vp9, &[0x82, 0], false),
            (VideoCodec::Vp9, &[0x84, 0], true),
            (VideoCodec::Vp9, &[0x88], false),
            // The same with profile 3.
            (VideoCodec::Vp9, &[0xB1, 0], false),
            (VideoCodec::Vp9, &[0xB2, 0], true),
            // Two frames.
            (VideoCodec::Vp9, &[0x82, 0, 0xC1, 1, 1, 0xC1], true),
            // A frame after a delimiter, then one that is not shown before one that is.
            (VideoCodec::Av1, &[0x12, 0, 0x32, 1, 0x10], false),
            (VideoCodec::Av1, &[0x12, 0, 0x32, 1, 0x20, 0x32, 1, 0x30], true),
            (VideoCodec::Av1, &[0x12, 0, 0x1A, 1, 0x80], false),
            (VideoCodec::Av1, &[0x36, 0, 0x81, 0], true),
            // Damaged.
            (VideoCodec::Av1, &[0x32, 5, 0x10], true),
            (
                VideoCodec::Av1,
                &[0x32, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 1],
                true,
            ),
            (VideoCodec::H264, &[0, 0, 1, 0x41], false),
        ];
        for (codec, packet, expected) in cases {
            assert_eq!(codec.may_hide_frame(packet), expected, "{codec}: {packet:02X?}");
        }
    }
}
