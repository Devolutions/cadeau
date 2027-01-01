//! AC-3 and E-AC-3, as ETSI TS 102 366 describes them.

use crate::Sound;

/// Samples of each block, for each channel.
const BLOCK_LEN: u32 = 256;
/// Blocks of a frame of AC-3.
const BLOCK_COUNT: u32 = 6;

/// A frame, of which a packet of E-AC-3 can have several.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Header {
    /// Whether it is E-AC-3.
    pub is_enhanced: bool,
    /// Whether its channels go with those of a previous frame of the same time, and not after them.
    pub is_additional: bool,
    /// Size of an E-AC-3 frame in bytes.
    pub size: Option<usize>,
    /// What the frame has.
    pub sound: Sound,
}

impl Header {
    /// Reads the header of a frame, or returns `None` if there is none.
    #[must_use]
    pub fn parse(frame: &[u8]) -> Option<Self> {
        const SYNC: [u8; 2] = [0x0B, 0x77];
        /// Version of most AC-3 streams. The next two have half of the samples per second, and a quarter.
        const USUAL_VERSION: u8 = 8;
        const LAST_AC3_VERSION: u8 = 10;
        const LAST_VERSION: u8 = 16;
        /// The blocks are for a frame that was before it.
        const DEPENDENT: u8 = 1;
        const RESERVED: u8 = 3;

        let &[s0, s1, third, fourth, fifth, sixth, ..] = frame else {
            return None;
        };
        if [s0, s1] != SYNC {
            return None;
        }
        let rate = |code: u8| [48_000, 44_100, 32_000].get(usize::from(code)).copied();
        let version = sixth >> 3;
        if version <= LAST_AC3_VERSION {
            return Some(Self {
                is_enhanced: false,
                is_additional: false,
                size: None,
                sound: Sound {
                    sample_rate: rate(fifth >> 6)? >> version.saturating_sub(USUAL_VERSION),
                    samples: BLOCK_COUNT * BLOCK_LEN,
                },
            });
        }
        let kind = third >> 6;
        if version > LAST_VERSION || kind == RESERVED {
            return None;
        }
        let (sample_rate, blocks) = match (fifth >> 6, fifth >> 4 & 3) {
            (3, half_rate) => (rate(half_rate)? / 2, BLOCK_COUNT),
            (code, count) => (rate(code)?, [1, 2, 3, BLOCK_COUNT][usize::from(count)]),
        };
        let words = usize::from(u16::from_be_bytes([third & 7, fourth])) + 1;
        let substream = third >> 3 & 7;
        Some(Self {
            is_enhanced: true,
            is_additional: kind == DEPENDENT || substream > 0,
            size: Some(words * 2),
            sound: Sound {
                sample_rate,
                samples: blocks * BLOCK_LEN,
            },
        })
    }
}

/// Returns what a packet has, or `None` if it does not start with a frame.
#[must_use]
pub fn sound(packet: &[u8]) -> Option<Sound> {
    let first = Header::parse(packet)?;
    let mut sound = first.sound;
    let mut rest = packet;
    let mut size = first.size;
    while let Some(len) = size {
        rest = rest.get(len..).unwrap_or_default();
        let next = Header::parse(rest);
        if let Some(next) = next.filter(|next| !next.is_additional && next.sound.sample_rate == sound.sample_rate) {
            sound.samples = sound.samples.saturating_add(next.sound.samples);
        }
        size = next.and_then(|next| next.size);
    }
    Some(sound)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An E-AC-3 frame of 8 bytes.
    fn frame(kind: u8, substream: u8, rate_and_blocks: u8) -> [u8; 8] {
        [
            0x0B,
            0x77,
            kind << 6 | substream << 3,
            3,
            rate_and_blocks << 4,
            16 << 3,
            0,
            0,
        ]
    }

    fn samples(packet: &[u8]) -> Option<(u32, u32)> {
        sound(packet).map(|sound| (sound.sample_rate, sound.samples))
    }

    #[test]
    fn ac3_frames_have_the_same_length() {
        assert_eq!(samples(&[0x0B, 0x77, 0, 0, 0x14, 0x40, 0x43]), Some((48_000, 1_536)));
        assert_eq!(samples(&[0x0B, 0x77, 0, 0, 0x54, 0x48, 0x43]), Some((22_050, 1_536)));
        assert_eq!(samples(&[0x0B, 0x77, 0, 0, 0xD4, 0x40, 0x43]), None);
        assert_eq!(samples(&[0x0B, 0x76, 0, 0, 0x14, 0x40, 0x43]), None);
        assert_eq!(samples(&[0x0B, 0x77, 0, 0, 0x14]), None);
    }

    #[test]
    fn frames_of_the_same_time_are_counted_once() {
        assert_eq!(samples(&frame(0, 0, 0b0011)), Some((48_000, 1_536)));
        assert_eq!(samples(&frame(0, 0, 0b0100)), Some((44_100, 256)));
        assert_eq!(samples(&frame(0, 0, 0b1101)), Some((22_050, 1_536)));
        assert_eq!(samples(&frame(3, 0, 0b0011)), None);
        // Other channels, another program, and the next blocks.
        let packet = [frame(0, 0, 0), frame(1, 0, 0), frame(0, 1, 0), frame(0, 0, 1)].concat();
        assert_eq!(samples(&packet), Some((48_000, 768)));
        assert_eq!(samples(&packet[..20]), Some((48_000, 256)));
    }
}
