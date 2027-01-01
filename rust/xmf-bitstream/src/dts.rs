//! DTS, as ETSI TS 102 114 describes it. DTS-HD adds data after the same frames, which has the same duration.

use crate::bits::Bits;
use crate::Sound;

/// Returns what a packet has, or `None` if it does not start with a frame that any decoder of DTS can read.
#[must_use]
pub fn sound(packet: &[u8]) -> Option<Sound> {
    const SYNC: u32 = 0x7FFE_8001;
    const BLOCK_LEN: u32 = 32;
    const FEWEST_BLOCKS: u32 = 6;

    let mut bits = Bits::new(packet);
    if bits.read(32)? != SYNC {
        return None;
    }
    // Its kind, the missing samples of a last block, and whether it has a checksum.
    bits.skip(1 + 5 + 1)?;
    let blocks = bits.read(7)? + 1;
    // Its size and channels.
    bits.skip(14 + 6)?;
    let sample_rate = match bits.read(4)? {
        code @ 1..=3 => 4_000 << code,
        code @ 6..=8 => 11_025 << (code - 6),
        code @ 11..=13 => 12_000 << (code - 11),
        _ => return None,
    };
    let samples = blocks * BLOCK_LEN;
    (blocks >= FEWEST_BLOCKS).then_some(Sound { sample_rate, samples })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packets_tell_their_samples() {
        let mut packet = [0x7F, 0xFE, 0x80, 0x01, 0xFC, 0x3C, 0x3F, 0xF0, 0xB5, 0xE0];
        let expected = Sound {
            sample_rate: 48_000,
            samples: 512,
        };
        assert_eq!(sound(&packet), Some(expected));
        assert_eq!(sound(&packet[..8]), None);
        packet[8] = 0xA1;
        assert_eq!(sound(&packet).map(|sound| sound.sample_rate), Some(44_100));
        // A reserved rate.
        packet[8] = 0x81;
        assert_eq!(sound(&packet), None);
        packet[0] = 0;
        assert_eq!(sound(&packet), None);
    }
}
