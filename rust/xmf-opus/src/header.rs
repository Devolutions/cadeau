//! What files say about a stream.

use crate::{Channels, SampleRate};

const MAGIC: &[u8; 8] = b"OpusHead";
const LEN: usize = 19;

/// The header of a stream, `OpusHead` of RFC 7845.
///
/// This is the private data of the codec in WebM and Matroska, and the first packet in Ogg.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamHeader {
    /// The channels of the output.
    pub channels: Channels,
    /// Samples to remove at the start, at 48 kHz.
    pub pre_skip: u16,
    /// The sample rate of the original sound, in hertz, or 0 if it is not known. A decoder does not need it.
    pub input_rate: u32,
    /// How much louder the output must be, in 1/256 of a decibel, for [`Decoder::set_gain`](crate::Decoder::set_gain).
    pub gain: i16,
}

impl StreamHeader {
    /// The time that a player must decode before the position of a seek, in nanoseconds. This is 80 ms.
    pub const SEEK_PRE_ROLL_NS: u64 = 80_000_000;

    /// The header for the packets of an encoder with this rate and this
    /// [`lookahead`](crate::Encoder::lookahead).
    #[must_use]
    pub fn new(rate: SampleRate, channels: Channels, lookahead: usize) -> Self {
        let rate = rate.hertz();
        Self {
            channels,
            pre_skip: u16::try_from(lookahead * (48000 / rate)).unwrap_or(u16::MAX),
            input_rate: u32::try_from(rate).unwrap_or(0),
            gain: 0,
        }
    }

    /// The duration of `pre_skip`, in nanoseconds. WebM needs it too.
    #[must_use]
    pub fn codec_delay_ns(&self) -> u64 {
        u64::from(self.pre_skip) * 1_000_000_000 / 48000
    }

    /// The bytes of the header.
    #[must_use]
    pub fn to_bytes(&self) -> [u8; LEN] {
        let mut out = [0; LEN];
        out[..8].copy_from_slice(MAGIC);
        out[8] = 1; // Version
        out[9] = match self.channels {
            Channels::Mono => 1,
            Channels::Stereo => 2,
        };
        out[10..12].copy_from_slice(&self.pre_skip.to_le_bytes());
        out[12..16].copy_from_slice(&self.input_rate.to_le_bytes());
        out[16..18].copy_from_slice(&self.gain.to_le_bytes());
        // The last byte is the order of the channels: mono, or left and right.
        out
    }

    /// Reads a header.
    ///
    /// Returns `None` if it is not one, or if it has more than two channels.
    #[must_use]
    pub fn parse(data: &[u8]) -> Option<Self> {
        let data: &[u8; LEN] = data.get(..LEN)?.try_into().ok()?;
        // Versions up to 15 can be read as the first one.
        if data[..8] != MAGIC[..] || data[8] > 15 || data[18] != 0 {
            return None;
        }
        Some(Self {
            channels: match data[9] {
                1 => Channels::Mono,
                2 => Channels::Stereo,
                _ => return None,
            },
            pre_skip: u16::from_le_bytes([data[10], data[11]]),
            input_rate: u32::from_le_bytes([data[12], data[13], data[14], data[15]]),
            gain: i16::from_le_bytes([data[16], data[17]]),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Application, Encoder};

    #[test]
    fn bytes() {
        let encoder = Encoder::new(SampleRate::Hz24000, Channels::Stereo, Application::Audio);
        let mut header = StreamHeader::new(SampleRate::Hz24000, Channels::Stereo, encoder.lookahead());
        assert_eq!(header.pre_skip, 312);
        assert_eq!(header.codec_delay_ns(), 6_500_000);
        assert_eq!(
            header.to_bytes(),
            *b"OpusHead\x01\x02\x38\x01\xc0\x5d\x00\x00\x00\x00\x00"
        );
        header.gain = -300;
        header.channels = Channels::Mono;
        assert_eq!(StreamHeader::parse(&header.to_bytes()), Some(header));
    }

    #[test]
    fn other_data() {
        let header = StreamHeader::new(SampleRate::Hz48000, Channels::Mono, 312).to_bytes();
        assert_eq!(StreamHeader::parse(&header[..18]), None);
        for (at, value) in [(0, b'o'), (8, 16), (9, 0), (9, 3), (18, 1)] {
            let mut damaged = header;
            damaged[at] = value;
            assert_eq!(StreamHeader::parse(&damaged), None);
        }
    }
}
