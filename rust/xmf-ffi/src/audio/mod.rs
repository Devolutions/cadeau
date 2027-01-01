//! Sound of the recorder.

#![cfg_attr(not(feature = "opus"), allow(dead_code))] // There is then no sound with these formats.

#[cfg(not(feature = "opus"))]
mod absent;
#[cfg(feature = "opus")]
mod resampler;
#[cfg(feature = "opus")]
mod sound;

#[cfg(not(feature = "opus"))]
pub(crate) use absent::SoundEncoder;
#[cfg(feature = "opus")]
pub(crate) use sound::SoundEncoder;

/// Sound cannot come from the future, but the clock of the application may be read a little before.
pub(crate) const MAX_AHEAD_MS: u64 = 1000;

/// A packet of Opus.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct SoundPacket {
    pub(crate) data: Vec<u8>,
    pub(crate) timestamp_ns: u64,
    /// Sound to remove at the end, in nanoseconds.
    pub(crate) discard_padding_ns: Option<i64>,
}

/// How samples are stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SampleFormat {
    S16,
    F32,
}

/// Format of the sound that the application gives. The channels are interleaved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AudioFormat {
    sample: SampleFormat,
    /// In hertz.
    rate: u32,
    channels: u8,
}

impl AudioFormat {
    const MIN_RATE: u32 = 8_000;
    const MAX_RATE: u32 = 192_000;

    /// Returns `None` if this format is not supported, or if this library was built without Opus.
    pub(crate) fn new(sample: SampleFormat, rate: u32, channels: u32) -> Option<Self> {
        let is_valid =
            cfg!(feature = "opus") && (Self::MIN_RATE..=Self::MAX_RATE).contains(&rate) && (1..=2).contains(&channels);
        is_valid.then_some(Self {
            sample,
            rate,
            channels: u8::try_from(channels).ok()?,
        })
    }

    pub(crate) fn rate(self) -> u32 {
        self.rate
    }

    pub(crate) fn channels(self) -> u8 {
        self.channels
    }

    /// Size of a sample of each channel, in bytes.
    pub(crate) fn frame_len(self) -> usize {
        let sample = match self.sample {
            SampleFormat::S16 => 2,
            SampleFormat::F32 => 4,
        };
        sample * usize::from(self.channels)
    }

    /// Converts samples, which do not need to be aligned, and adds them to `out`. They are then from -1 to 1.
    fn read(self, samples: &[u8], out: &mut Vec<f32>) {
        match self.sample {
            SampleFormat::S16 => out.extend(samples.chunks_exact(2).map(|bytes| {
                let sample = bytes.try_into().map_or(0, i16::from_ne_bytes);
                f32::from(sample) / 32768.0
            })),
            SampleFormat::F32 => out.extend(samples.chunks_exact(4).map(|bytes| {
                let sample = bytes.try_into().map_or(0.0, f32::from_ne_bytes);
                // A number that is not finite would stay in the filters, and spoil the sound after it.
                if sample.is_finite() {
                    sample.clamp(-1.0, 1.0)
                } else {
                    0.0
                }
            })),
        }
    }
}

/// Settings of the sound of a recording.
#[derive(Debug, Clone, Copy)]
pub(crate) struct AudioConfig {
    pub(crate) format: AudioFormat,
    /// In bits per second. Zero is the default.
    pub(crate) bit_rate: u32,
    /// Whether all the packets have the same size, so that it says nothing about the sound.
    pub(crate) has_constant_size: bool,
}

#[cfg(all(test, feature = "opus"))]
mod tests {
    use super::*;

    #[test]
    fn only_some_formats_are_supported() {
        let new = |rate, channels| AudioFormat::new(SampleFormat::S16, rate, channels).is_some();
        assert!(new(8_000, 1) && new(44_100, 2) && new(192_000, 2));
        assert!(!new(7_999, 1) && !new(192_001, 1) && !new(0, 1) && !new(u32::MAX, 1));
        assert!(!new(48_000, 0) && !new(48_000, 3) && !new(48_000, 257));
    }

    #[test]
    fn samples_become_finite_numbers() {
        let read = |sample, bytes: &[u8]| {
            let mut out = Vec::new();
            let format = AudioFormat::new(sample, 48_000, 1).expect("it is supported");
            format.read(bytes, &mut out);
            out
        };
        let bytes: Vec<u8> = [0i16, 16384, i16::MIN].iter().flat_map(|x| x.to_ne_bytes()).collect();
        assert_eq!(read(SampleFormat::S16, &bytes), [0.0, 0.5, -1.0]);
        let bytes: Vec<u8> = [0.25, 3.0, f32::NAN, f32::NEG_INFINITY, -0.5]
            .iter()
            .flat_map(|x| x.to_ne_bytes())
            .collect();
        assert_eq!(read(SampleFormat::F32, &bytes), [0.25, 1.0, 0.0, 0.0, -0.5]);
    }
}
