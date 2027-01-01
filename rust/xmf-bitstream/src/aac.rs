//! AAC, as ISO/IEC 14496-3 describes it. Packets do not tell how long they are: the settings of the decoder do.

use crate::bits::Bits;
use crate::Sound;

const SAMPLE_RATES: [u32; 13] = [
    96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025, 8_000, 7_350,
];

/// Settings of the decoder (`AudioSpecificConfig`), which the files have next to the packets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Config {
    /// Kind of AAC: 2 is the usual one (LC), 5 is HE-AAC, 29 is HE-AAC version 2, 42 is xHE-AAC.
    pub object_type: u8,
    /// Samples per second of the packets.
    pub sample_rate: u32,
    /// Samples per second of the sound when the decoder makes more of them, as with HE-AAC.
    pub output_sample_rate: Option<u32>,
    /// Number of channels, when it has an usual value. HE-AAC version 2 makes two from the one that is here.
    pub channels: Option<u8>,
    /// Samples of each packet, for each channel, at [`sample_rate`](Self::sample_rate).
    pub samples: u32,
}

impl Config {
    /// Reads the settings, or returns `None` if they are damaged or of a kind that is not known.
    #[must_use]
    pub fn parse(data: &[u8]) -> Option<Self> {
        const SPECTRAL_REPLICATION: u8 = 5;
        const PARAMETRIC_STEREO: u8 = 29;
        const WITH_EXTENSION_CHANNELS: u8 = 22;
        const LOW_DELAY: u8 = 23;
        const ENHANCED_LOW_DELAY: u8 = 39;
        const UNIFIED_SPEECH: u8 = 42;

        let mut bits = Bits::new(data);
        let object_type = read_object_type(&mut bits)?;
        let mut sample_rate = read_sample_rate(&mut bits, 4)?;
        let channels = match bits.byte(4)? {
            count @ 1..=6 => Some(count),
            7 | 12 | 14 => Some(8),
            11 => Some(7),
            _ => None,
        };
        let mut output_sample_rate = None;
        let mut core_type = object_type;
        if matches!(object_type, SPECTRAL_REPLICATION | PARAMETRIC_STEREO) {
            output_sample_rate = Some(read_sample_rate(&mut bits, 4)?);
            core_type = read_object_type(&mut bits)?;
            if core_type == WITH_EXTENSION_CHANNELS {
                bits.skip(4)?;
            }
        }
        let samples = match core_type {
            1..=4 | 6 | 7 | 17 | 19..=22 => [1_024, 960][usize::from(bits.flag()?)],
            LOW_DELAY | ENHANCED_LOW_DELAY => [512, 480][usize::from(bits.flag()?)],
            UNIFIED_SPEECH => {
                // It has its own settings, for the sound that comes out.
                sample_rate = read_sample_rate(&mut bits, 5)?;
                *[768, 1_024, 2_048, 2_048, 4_096].get(usize::from(bits.byte(3)?))?
            }
            _ => return None,
        };
        Some(Self {
            object_type,
            sample_rate,
            output_sample_rate,
            channels,
            samples,
        })
    }

    /// Returns what each packet has.
    #[must_use]
    pub fn sound(&self) -> Sound {
        Sound {
            sample_rate: self.sample_rate,
            samples: self.samples,
        }
    }
}

fn read_object_type(bits: &mut Bits<'_>) -> Option<u8> {
    const LONG: u8 = 31;

    match bits.byte(5)? {
        LONG => Some(32 + bits.byte(6)?),
        object_type => Some(object_type),
    }
}

/// Reads a position in the table of `count` bits, whose largest value is for a number that follows.
fn read_sample_rate(bits: &mut Bits<'_>, count: u32) -> Option<u32> {
    let index = bits.read(count)?;
    let rate = if index == (1 << count) - 1 {
        bits.read(24)?
    } else {
        *SAMPLE_RATES.get(usize::try_from(index).ok()?)?
    };
    (rate > 0).then_some(rate)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_tell_the_length_of_packets() {
        let read = |data: &[u8]| {
            let config = Config::parse(data).expect("the settings are valid");
            (config.object_type, config.sample_rate, config.channels, config.samples)
        };
        // 44.1 kHz, two channels; then with packets of 960 samples.
        assert_eq!(read(&[0x12, 0x10]), (2, 44_100, Some(2), 1_024));
        assert_eq!(read(&[0x12, 0x14]), (2, 44_100, Some(2), 960));
        // The number of samples per second is written: 48,000 Hz, one channel.
        assert_eq!(read(&[0x17, 0x80, 0x5D, 0xC0, 0x08]), (2, 48_000, Some(1), 1_024));
        assert_eq!(read(&[0x11, 0xB8]), (2, 48_000, Some(8), 1_024));
    }

    #[test]
    fn he_aac_makes_more_samples() {
        // 24 kHz and two channels, 48 kHz after the decoder.
        let config = Config::parse(&[0x2B, 0x11, 0x88, 0x00]).expect("the settings are valid");
        assert_eq!((config.object_type, config.sample_rate), (5, 24_000));
        assert_eq!(config.output_sample_rate, Some(48_000));
        assert_eq!(config.sound().duration_ns(), 42_666_666);
    }

    #[test]
    fn damaged_settings_are_refused() {
        assert_eq!(Config::parse(&[]), None);
        assert_eq!(Config::parse(&[0x12]), None);
        // A reserved rate, and a rate of 0.
        assert_eq!(Config::parse(&[0x16, 0x90]), None);
        assert_eq!(Config::parse(&[0x17, 0x80, 0, 0, 0x08]), None);
    }
}
