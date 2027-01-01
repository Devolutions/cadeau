//! ALAC, the lossless codec of Apple.

use crate::bits::Bits;
use crate::Sound;

/// Settings of the decoder, which the files have next to the packets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Config {
    /// Samples of each packet, for each channel. The last one can have fewer.
    pub samples: u32,
    /// Bits of each sample.
    pub bit_depth: u8,
    /// Number of channels.
    pub channels: u8,
    /// Samples per second.
    pub sample_rate: u32,
}

impl Config {
    /// Reads the settings, without what MP4 files have before them.
    #[must_use]
    pub fn parse(data: &[u8]) -> Option<Self> {
        let number = |from: usize| Some(u32::from_be_bytes(data.get(from..from + 4)?.try_into().ok()?));
        let config = Self {
            samples: number(0)?,
            bit_depth: *data.get(5)?,
            channels: *data.get(9)?,
            sample_rate: number(20)?,
        };
        (config.samples > 0 && config.sample_rate > 0).then_some(config)
    }

    /// Returns what a packet has.
    #[must_use]
    pub fn sound(&self, packet: &[u8]) -> Sound {
        Sound {
            sample_rate: self.sample_rate,
            samples: read_samples(packet).map_or(self.samples, |samples| samples.min(self.samples)),
        }
    }
}

/// Returns the number of samples of a packet if it has one.
fn read_samples(packet: &[u8]) -> Option<u32> {
    /// One channel, two channels, or the one for low frequencies.
    const CHANNELS: [u8; 3] = [0, 1, 3];

    let mut bits = Bits::new(packet);
    let kind = bits.byte(3)?;
    // The number of the element, and bits that are not used.
    bits.skip(4 + 12)?;
    let has_samples = bits.flag()?;
    // Bytes that are not compressed, and whether any is.
    bits.skip(2 + 1)?;
    if !has_samples || !CHANNELS.contains(&kind) {
        return None;
    }
    bits.read(32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_packet_can_be_shorter() {
        let mut data = [0; 24];
        data[2] = 0x10;
        data[5] = 16;
        data[9] = 2;
        data[20..].copy_from_slice(&44_100u32.to_be_bytes());
        let config = Config::parse(&data).expect("the settings are valid");
        assert_eq!((config.samples, config.bit_depth, config.channels), (4_096, 16, 2));
        assert_eq!(config.sound(&[0x20, 0, 0, 0, 0, 0, 0]).samples, 4_096);
        // 1,000 samples, from the 23rd bit.
        let packet = [0x20, 0, 0x10, 0, 0, 0x07, 0xD0];
        assert_eq!(config.sound(&packet).samples, 1_000);
        assert_eq!(config.sound(&packet[..4]).samples, 4_096);
        assert_eq!(Config::parse(&data[..23]), None);
        assert_eq!(Config::parse(&[0; 24]), None);
    }
}
