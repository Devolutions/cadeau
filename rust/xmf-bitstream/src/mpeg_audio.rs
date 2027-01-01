//! MPEG audio, layers 1 to 3, as ISO/IEC 11172-3 and 13818-3 describe it. Layer 3 is MP3.

use crate::Sound;

/// What the header at the start of each packet tells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Header {
    /// 1 to 3.
    pub layer: u8,
    /// Number of channels.
    pub channels: u8,
    /// What the packet has.
    pub sound: Sound,
}

impl Header {
    /// Reads the header of a packet, or returns `None` if there is none.
    #[must_use]
    pub fn parse(packet: &[u8]) -> Option<Self> {
        const SYNC: u16 = 0xFFE0;
        const INVALID_BIT_RATE: u8 = 15;
        const ONE_CHANNEL: u8 = 3;

        let &[first, second, third, fourth, ..] = packet else {
            return None;
        };
        let start = u16::from_be_bytes([first, second]);
        if start & SYNC != SYNC || third >> 4 == INVALID_BIT_RATE {
            return None;
        }
        // Versions 2 and 2.5 are for half of the samples per second, and a quarter.
        let rate_shift = match second >> 3 & 3 {
            3 => 0,
            2 => 1,
            0 => 2,
            _ => return None,
        };
        let layer = match second >> 1 & 3 {
            0 => return None,
            code => 4 - code,
        };
        let samples = match layer {
            1 => 384,
            3 if rate_shift > 0 => 576,
            _ => 1_152,
        };
        let sample_rate = [44_100, 48_000, 32_000].get(usize::from(third >> 2 & 3))? >> rate_shift;
        Some(Self {
            layer,
            channels: if fourth >> 6 == ONE_CHANNEL { 1 } else { 2 },
            sound: Sound { sample_rate, samples },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(packet: [u8; 4]) -> Option<(u8, u8, u32, u32)> {
        let header = Header::parse(&packet)?;
        Some((
            header.layer,
            header.channels,
            header.sound.sample_rate,
            header.sound.samples,
        ))
    }

    #[test]
    fn headers_are_read() {
        assert_eq!(read([0xFF, 0xFB, 0x90, 0x64]), Some((3, 2, 44_100, 1_152)));
        assert_eq!(read([0xFF, 0xF3, 0x84, 0xC4]), Some((3, 1, 24_000, 576)));
        assert_eq!(read([0xFF, 0xE3, 0x18, 0xC4]), Some((3, 1, 8_000, 576)));
        assert_eq!(read([0xFF, 0xFD, 0xA4, 0x00]), Some((2, 2, 48_000, 1_152)));
        assert_eq!(read([0xFF, 0xFF, 0xA8, 0x00]), Some((1, 2, 32_000, 384)));
    }

    #[test]
    fn other_bytes_are_not_headers() {
        for packet in [
            [0xFF, 0x0B, 0x90, 0x64], // No start.
            [0xFF, 0xEB, 0x90, 0x64], // No version.
            [0xFF, 0xF9, 0x90, 0x64], // No layer.
            [0xFF, 0xFB, 0xF0, 0x64], // No bit rate.
            [0xFF, 0xFB, 0x9C, 0x64], // No number of samples per second.
        ] {
            assert_eq!(read(packet), None, "{packet:02X?}");
        }
        assert_eq!(Header::parse(&[0xFF, 0xFB, 0x90]), None);
    }
}
