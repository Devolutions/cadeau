//! Converts sound to 48 kHz, with small changes of speed.

use core::f64::consts::PI;

/// Rate of the output, in hertz.
pub(super) const OUTPUT_RATE: u32 = 48_000;

/// Length of half of the filter, in samples of the lower of both rates.
const HALF_LEN: usize = 32;

/// Positions between two input samples for which the filter is computed. The others are interpolated, with an error under
/// -100 dB.
const PHASES: usize = 512;

/// Shape of the Kaiser window: what the filter removes is 90 dB lower.
const WINDOW_SHAPE: f64 = 9.0;

/// Highest frequency that is kept, over the half of the lower rate. The filter needs room to go down.
const BANDWIDTH: f64 = 0.91;

/// A filter that gives samples at any position between those of the input.
///
/// At 48 kHz, the samples do not change until the speed does.
#[derive(Debug, Clone)]
pub(super) struct Resampler {
    channels: usize,
    /// Input samples for an output sample, when the speed is normal.
    ratio: f64,
    /// The same with the current speed.
    step: f64,
    /// Length of half of the filter, in input samples.
    half: usize,
    /// `PHASES + 1` filters of `2 * half` coefficients.
    filters: Vec<f32>,
    /// Input samples that are still needed, with interleaved channels.
    input: Vec<f32>,
    /// Position of the next output sample in `input`: the start of its filter, and a part of a sample.
    position: usize,
    fraction: f64,
}

impl Resampler {
    pub(super) fn new(rate: u32, channels: u8) -> Self {
        let channels = usize::from(channels);
        let ratio = f64::from(rate) / f64::from(OUTPUT_RATE);
        let (half, bandwidth) = if rate == OUTPUT_RATE {
            (HALF_LEN, 1.0)
        } else {
            let scale = ratio.max(1.0);
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // At most 128.
            let half = (HALF_LEN as f64 * scale).ceil() as usize;
            (half, BANDWIDTH / scale)
        };
        Self {
            channels,
            ratio,
            step: ratio,
            half,
            filters: filters(half, bandwidth),
            // The first input sample is in the middle of the first filter.
            input: vec![0.0; (half - 1) * channels],
            position: 0,
            fraction: 0.0,
        }
    }

    /// Input samples for an output sample, when the speed is normal.
    pub(super) fn ratio(&self) -> f64 {
        self.ratio
    }

    /// Changes how long the output is, for the same input: 0.001 makes it 0.1 % longer.
    pub(super) fn set_stretch(&mut self, stretch: f64) {
        self.step = self.ratio / (1.0 + stretch);
    }

    /// How many output samples come before the one at the position of the next input sample.
    pub(super) fn delay(&self) -> f64 {
        let len = self.input.len() / self.channels;
        // The filter at `position` gives the output at the input sample `position + half - 1`.
        ((len + 1) as f64 - (self.position + self.half) as f64 - self.fraction) / self.step
    }

    /// Input samples after which the previous ones have no more effect.
    pub(super) fn memory(&self) -> usize {
        2 * self.half
    }

    /// Adds input samples, and gives all the output that they allow.
    pub(super) fn process(&mut self, input: &[f32], output: &mut Vec<f32>) {
        let len = 2 * self.half;
        self.input.extend_from_slice(input);
        while let Some(window) = self
            .input
            .get(self.position * self.channels..(self.position + len) * self.channels)
        {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // `fraction` is from 0 to 1.
            let (phase, weight) = {
                let phase = self.fraction * PHASES as f64;
                (phase as usize, (phase - phase.floor()) as f32)
            };
            let filter = self.filters[phase * len..]
                .iter()
                .zip(&self.filters[(phase + 1) * len..]);
            let filter = filter.map(|(a, b)| a + (b - a) * weight);
            if self.channels == 1 {
                output.push(window.iter().zip(filter).map(|(x, c)| x * c).sum());
            } else {
                let (mut left, mut right) = (0.0, 0.0);
                for (frame, c) in window.chunks_exact(2).zip(filter) {
                    left += frame[0] * c;
                    right += frame[1] * c;
                }
                output.extend([left, right]);
            }

            let next = self.fraction + self.step;
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // At most 5.
            let whole = next as usize;
            self.position += whole;
            self.fraction = next - whole as f64;
        }
        let used = (self.position * self.channels).min(self.input.len());
        self.input.drain(..used);
        self.position -= used / self.channels;
    }
}

/// Computes the filters. `bandwidth` is over the half of the input rate.
fn filters(half: usize, bandwidth: f64) -> Vec<f32> {
    let window_max = bessel(WINDOW_SHAPE);
    let mut filters = Vec::with_capacity((PHASES + 1) * 2 * half);
    let mut filter = Vec::with_capacity(2 * half);
    for phase in 0..=PHASES {
        filter.clear();
        filter.extend((0..2 * half).map(|i| {
            // Distance to the position of the output.
            let x = i as f64 - (half - 1) as f64 - phase as f64 / PHASES as f64;
            let edge = x / half as f64;
            let window = bessel(WINDOW_SHAPE * (1.0 - edge * edge).max(0.0).sqrt()) / window_max;
            let wave = if x == 0.0 {
                1.0
            } else if bandwidth >= 1.0 && x.fract() == 0.0 {
                0.0 // The sine is not exact.
            } else {
                (PI * bandwidth * x).sin() / (PI * bandwidth * x)
            };
            wave * window
        }));
        let sum: f64 = filter.iter().sum();
        #[allow(clippy::cast_possible_truncation)]
        filters.extend(filter.iter().map(|c| (c / sum) as f32));
    }
    filters
}

/// Modified Bessel function of the first kind and of order zero.
fn bessel(x: f64) -> f64 {
    let mut sum = 1.0;
    let mut term = 1.0;
    for k in 1..40 {
        let factor = x / 2.0 / f64::from(k);
        term *= factor * factor;
        sum += term;
    }
    sum
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(frequency: f64, rate: f64, n: f64) -> f64 {
        0.5 * (2.0 * PI * frequency * n / rate).sin()
    }

    /// Converts a second of a sine, and returns the output.
    fn convert(rate: u32, frequency: f64, stretch: f64) -> Vec<f32> {
        let mut resampler = Resampler::new(rate, 1);
        resampler.set_stretch(stretch);
        #[allow(clippy::cast_possible_truncation)]
        let input: Vec<f32> = (0..rate)
            .map(|n| sine(frequency, f64::from(rate), f64::from(n)) as f32)
            .collect();
        let mut output = Vec::new();
        // The sizes of the blocks do not matter.
        for block in input.chunks(97) {
            resampler.process(block, &mut output);
        }
        let end = output.len() as f64 + resampler.delay();
        assert!(
            (end - f64::from(OUTPUT_RATE) * (1.0 + stretch)).abs() < 0.1,
            "{rate}: {end}"
        );
        output
    }

    /// Power of the difference with a sine, over the power of the sine, in decibels. The start of the sound is ignored.
    fn error(output: &[f32], frequency: f64, rate: f64) -> f64 {
        let (mut error, mut power) = (0.0, 0.0);
        for (n, sample) in output.iter().enumerate().skip(500) {
            let expected = sine(frequency, rate, n as f64);
            error += (f64::from(*sample) - expected).powi(2);
            power += expected * expected;
        }
        10.0 * (error / power).log10()
    }

    #[test]
    fn sound_does_not_change_at_48_khz() {
        let output = convert(OUTPUT_RATE, 1234.5, 0.0);
        #[allow(clippy::cast_possible_truncation)]
        let is_same = |(n, x): (usize, &f32)| (*x - sine(1234.5, 48_000.0, n as f64) as f32).abs() < f32::EPSILON;
        assert!(output.iter().enumerate().all(is_same));
    }

    #[test]
    fn sound_is_the_same_at_other_rates() {
        for rate in [8_000, 11_025, 16_000, 22_050, 32_000, 44_100, 88_200, 96_000, 192_000] {
            let highest = f64::from(rate.min(OUTPUT_RATE)) / 2.0;
            for frequency in [100.0, 0.4 * highest, 0.75 * highest] {
                let error = error(&convert(rate, frequency, 0.0), frequency, 48_000.0);
                assert!(error < -75.0, "{rate} Hz, {frequency} Hz: {error} dB");
            }
        }
    }

    #[test]
    fn high_frequencies_do_not_become_low_ones() {
        for rate in [88_200, 96_000, 192_000] {
            let output = convert(rate, 30_000.0, 0.0);
            let peak = output.iter().skip(500).fold(0.0, |peak: f32, x| peak.max(x.abs()));
            assert!(peak < 5e-5, "{rate} Hz: {peak}");
        }
    }

    #[test]
    fn sound_can_be_longer_or_shorter() {
        for rate in [44_100, 48_000] {
            for stretch in [-0.0005, 0.0005] {
                let error = error(&convert(rate, 1000.0, stretch), 1000.0, 48_000.0 * (1.0 + stretch));
                assert!(error < -65.0, "{rate} Hz, {stretch}: {error} dB");
            }
        }
    }
}
