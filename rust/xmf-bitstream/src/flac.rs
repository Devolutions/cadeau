//! FLAC, as RFC 9639 describes it.

use crate::bits::Bits;
use crate::Sound;

/// What the start of a stream tells (`STREAMINFO`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct StreamInfo {
    /// Samples per second.
    pub sample_rate: u32,
    /// Number of channels.
    pub channels: u8,
    /// Bits of each sample.
    pub bit_depth: u8,
    /// Samples of the longest packet, for each channel.
    pub max_samples: u16,
}

impl StreamInfo {
    /// Reads the start of a stream, which begins with `fLaC`. Matroska files have it like this.
    #[must_use]
    pub fn parse(data: &[u8]) -> Option<Self> {
        Self::parse_blocks(data.strip_prefix(b"fLaC")?)
    }

    /// Reads the same without `fLaC`, as MP4 files have it.
    #[must_use]
    pub fn parse_blocks(data: &[u8]) -> Option<Self> {
        const LEN: u32 = 34;

        let mut bits = Bits::new(data);
        // Whether it is the last block, and its kind, which is 0.
        bits.skip(1)?;
        if bits.read(7)? != 0 || bits.read(24)? < LEN {
            return None;
        }
        // The shortest packet, then the smallest and the largest one in bytes.
        bits.skip(16)?;
        let max_samples = u16::try_from(bits.read(16)?).ok()?;
        bits.skip(24 + 24)?;
        let info = Self {
            sample_rate: bits.read(20)?,
            channels: bits.byte(3)? + 1,
            bit_depth: bits.byte(5)? + 1,
            max_samples,
        };
        (info.sample_rate > 0).then_some(info)
    }

    /// Returns what a packet has, or `None` if it is not valid.
    #[must_use]
    pub fn sound(&self, packet: &[u8]) -> Option<Sound> {
        Some(Sound {
            sample_rate: self.sample_rate,
            samples: samples(packet)?,
        })
    }
}

/// Returns how many samples a packet has, for each channel.
fn samples(packet: &[u8]) -> Option<u32> {
    const SYNC: u16 = 0xFFF8;
    const HAS_VARIABLE_LENGTHS: u16 = 1;

    let &[first, second, third, _, number, ..] = packet else {
        return None;
    };
    if u16::from_be_bytes([first, second]) & !HAS_VARIABLE_LENGTHS != SYNC {
        return None;
    }
    // The number of the packet, or of its first sample, has as many bytes as its first one has ones at its start.
    let number_len = match number.leading_ones() {
        0 => 1,
        len @ 2..=7 => len as usize,
        _ => return None,
    };
    let after = packet.get(4 + number_len..)?;
    match third >> 4 {
        1 => Some(192),
        code @ 2..=5 => Some(576 << (code - 2)),
        6 => after.first().map(|len| u32::from(*len) + 1),
        7 => after
            .get(..2)
            .map(|len| u32::from(u16::from_be_bytes([len[0], len[1]])) + 1),
        code @ 8..=15 => Some(256 << (code - 8)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const START: [u8; 42] = [
        b'f', b'L', b'a', b'C', 0x80, 0, 0, 34, 0x10, 0, 0x12, 0, 0, 0, 0, 0, 0, 0, 0x0A, 0xC4, 0x42, 0xF0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    ];

    #[test]
    fn the_start_of_a_stream_is_read() {
        let info = StreamInfo::parse(&START).expect("the block is valid");
        assert_eq!((info.sample_rate, info.channels, info.bit_depth), (44_100, 2, 16));
        assert_eq!(info.max_samples, 4_608);
        assert_eq!(StreamInfo::parse_blocks(&START[4..]), Some(info));
        assert_eq!(StreamInfo::parse(&START[..20]), None);
        let mut other = START;
        other[4] = 0x84;
        assert_eq!(StreamInfo::parse(&other), None);
    }

    #[test]
    fn packets_tell_their_samples() {
        assert_eq!(samples(&[0xFF, 0xF8, 0xC9, 0x18, 0x00, 0xC2]), Some(4_096));
        assert_eq!(samples(&[0xFF, 0xF8, 0x59, 0x18, 0x00]), Some(4_608));
        assert_eq!(samples(&[0xFF, 0xF8, 0x69, 0x18, 0x07, 0x2F, 0]), Some(48));
        assert_eq!(
            samples(&[0xFF, 0xF9, 0x79, 0x18, 0xC4, 0x80, 0x12, 0x34, 0]),
            Some(0x1235)
        );
        assert_eq!(samples(&[0xFF, 0xF9, 0x79, 0x18, 0xC4, 0x80, 0x12]), None);
        assert_eq!(samples(&[0xFF, 0xF8, 0x09, 0x18, 0x00]), None);
        assert_eq!(samples(&[0xFF, 0xF8, 0xC9, 0x18, 0x80, 0]), None);
        assert_eq!(samples(&[0xFF, 0xFB, 0x90, 0x64, 0x00]), None);
    }
}
