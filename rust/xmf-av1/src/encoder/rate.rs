//! Choice of the quantizer, to keep the bitrate.
//!
//! The screen often does not change for a while, and then changes a lot at once. So the encoder saves bits for some
//! seconds, and a large change can use most of them. What each quantizer would cost is estimated before the frame is
//! coded, from the residual of each square of 8x8: there is no second try.

use std::time::Duration;

use crate::tables::quantizer::ac_step;

/// Seconds of bitrate that can be saved.
const WINDOW: f64 = 2.0;
/// Part of the saved bits that one frame can use. The rest is for the next ones.
const KEY_SHARE: f64 = 0.8;
const INTER_SHARE: f64 = 0.4;
/// The worst quality when there are enough saved bits. Text is still easy to read.
const WORST_WITH_CREDIT: f64 = 150.0;
const WORST: f64 = 255.0;
/// How fast the estimates follow the true sizes.
const LEARNING_RATE: f64 = 0.3;

/// How large the residuals of the squares of 8x8 are.
#[derive(Debug, Clone, PartialEq)]
pub struct Residuals {
    /// Number of squares for each class of the sum of their transformed differences.
    counts: [u32; Self::CLASSES],
    /// Bits that do not depend on the quantizer.
    fixed_bits: u32,
}

impl Default for Residuals {
    fn default() -> Self {
        Self {
            counts: [0; Self::CLASSES],
            fixed_bits: 0,
        }
    }
}

impl Residuals {
    /// The sum is at most 64 * 255 and a little more.
    const CLASSES: usize = 15 << Self::FINE_LOG2;
    /// Logarithm of the number of classes for each power of 2.
    const FINE_LOG2: u32 = 2;

    /// Adds a square, from the sum of its transformed differences in the scale of the plain differences.
    /// `palette_bits` is what it takes in another way.
    pub fn add(&mut self, sum: u32, palette_bits: Option<u32>) {
        /// Residuals with the best quality take more than this for each unit of the sum.
        const MIN_BITS: f32 = 0.08;
        if let Some(bits) = palette_bits.filter(|bits| (*bits as f32) < sum as f32 * MIN_BITS) {
            self.fixed_bits = self.fixed_bits.saturating_add(bits);
        } else {
            self.counts[logarithmic_class(sum, Self::FINE_LOG2).min(Self::CLASSES - 1)] += 1;
        }
    }

    pub fn append(&mut self, other: &Self) {
        self.fixed_bits = self.fixed_bits.saturating_add(other.fixed_bits);
        for (count, other) in self.counts.iter_mut().zip(other.counts) {
            *count += other;
        }
    }

    /// Returns about how many bits they take with a quantizer.
    pub fn bits(&self, quantizer: u8) -> f64 {
        let step = f64::from(ac_step(quantizer.into(), 8));
        let classes = self.counts.iter().enumerate().filter(|(_, count)| **count > 0);
        let bits: f64 = classes
            .map(|(class, count)| f64::from(*count) * square_cost(class_middle(class, Self::FINE_LOG2) / step).0)
            .sum();
        bits + f64::from(self.fixed_bits)
    }
}

/// Returns the class of a value, with `1 << fine_log2` classes from a power of 2 to the next one.
pub fn logarithmic_class(value: u32, fine_log2: u32) -> usize {
    let value = u64::from(value) + 1;
    let power = value.ilog2();
    let part = ((value << fine_log2) >> power) - (1 << fine_log2);
    (power as usize) << fine_log2 | part as usize
}

/// Returns a value in the middle of a class.
pub fn class_middle(class: usize, fine_log2: u32) -> f64 {
    let fine = f64::from(1 << fine_log2);
    let (power, part) = ((class >> fine_log2) as f64, (class & ((1 << fine_log2) - 1)) as f64);
    // The class of 0 has nothing else, like the other ones with only one value.
    (((1.0 + (part + 0.5) / fine) * power.exp2()).floor() - 1.0).max(0.0)
}

/// What squares of 8x8 take on average, from the residuals of recorded screens and films: the sum of the transformed
/// differences in quantizer steps, the bits, and the squared error that stays, in squared steps of the samples.
const MEASURED: [(f64, f64, f64); 10] = [
    (0.0, 0.0, 0.0),
    (0.7, 1.0, 0.9),
    (1.4, 2.5, 2.0),
    (2.9, 8.5, 2.4),
    (5.8, 30.0, 3.3),
    (11.8, 52.0, 3.8),
    (23.0, 85.0, 4.4),
    (46.0, 155.0, 5.0),
    (98.0, 255.0, 5.6),
    (500.0, 600.0, 6.0),
];

/// Returns about how many bits a square of 8x8 takes, and its squared error. See [`MEASURED`] for the units.
pub fn square_cost(ratio: f64) -> (f64, f64) {
    let after = MEASURED
        .partition_point(|point| point.0 <= ratio)
        .clamp(1, MEASURED.len() - 1);
    let (from, to) = (MEASURED[after - 1], MEASURED[after]);
    let part = ((ratio - from.0) / (to.0 - from.0)).min(1.0);
    (from.1 + part * (to.1 - from.1), from.2 + part * (to.2 - from.2))
}

#[derive(Debug, Clone)]
pub struct RateControl {
    bits_per_second: f64,
    /// Bits that were not used yet. Negative after frames that were too large.
    credit: f64,
    last_time: Option<Duration>,
    /// What the bits of key frames and of the others are, compared with the estimates.
    corrections: [f64; 2],
    estimate: f64,
}

impl RateControl {
    /// The best quality: better ones only cost more bits, because nobody can see the difference.
    pub const BEST: u8 = 40;
    /// Areas with a larger quantizer are coded again when there are enough bits.
    pub const GOOD: u8 = 70;

    /// `bitrate` is in kbit/s.
    pub fn new(bitrate: u32) -> Self {
        let bits_per_second = f64::from(bitrate) * 1000.0;
        Self {
            bits_per_second,
            credit: bits_per_second * WINDOW,
            last_time: None,
            corrections: [1.0; 2],
            estimate: 0.0,
        }
    }

    /// Starts a frame. `time` is when it is shown: what comes before the last frame counts as the same time.
    pub fn start(&mut self, time: Duration) {
        let elapsed = self
            .last_time
            .map_or(0.0, |last| time.saturating_sub(last).as_secs_f64());
        self.last_time = Some(self.last_time.map_or(time, |last| last.max(time)));
        let limit = self.bits_per_second * WINDOW;
        self.credit = (self.credit + elapsed * self.bits_per_second).min(limit);
    }

    /// Chooses the quantizer of a frame.
    pub fn quantizer(&mut self, is_key: bool, residuals: &Residuals) -> u8 {
        let limit = self.bits_per_second * WINDOW;
        let budget = self.credit.max(0.0) * if is_key { KEY_SHARE } else { INTER_SHARE };
        // The quality only becomes bad when there are no bits left.
        let debt = (1.0 - 2.0 * self.credit / limit).clamp(0.0, 1.0);
        let worst = (WORST_WITH_CREDIT + debt * (WORST - WORST_WITH_CREDIT)) as u8;

        let correction = self.corrections[usize::from(is_key)];
        let bits = |quantizer: u8| residuals.bits(quantizer) * correction;
        // The bits only become less with larger quantizers.
        let (mut low, mut high) = (Self::BEST, worst);
        while low < high {
            let middle = low + (high - low) / 2;
            if bits(middle) <= budget {
                high = middle;
            } else {
                low = middle + 1;
            }
        }
        self.estimate = residuals.bits(low);
        low
    }

    /// Returns how many bits can be used to make unchanged areas better.
    pub fn refinement_bits(&self) -> f64 {
        /// Part of the saved bits that is kept for changes.
        const KEPT: f64 = 0.4;
        /// Part of the others that a frame uses.
        const SHARE: f64 = 0.2;
        (self.credit - self.bits_per_second * WINDOW * KEPT) * SHARE
    }

    /// Learns from the size of the frame.
    pub fn finish(&mut self, is_key: bool, bytes: usize) {
        /// Smaller frames are only made of headers and modes.
        const MIN_BITS: f64 = 4000.0;

        let bits = bytes as f64 * 8.0;
        // A debt that is too large would keep the quality bad for a long time.
        self.credit = (self.credit - bits).max(-self.bits_per_second * WINDOW);
        if self.estimate > MIN_BITS && bits > MIN_BITS {
            let correction = &mut self.corrections[usize::from(is_key)];
            let ratio = (bits / self.estimate / *correction).clamp(0.25, 4.0);
            *correction = (*correction * ratio.powf(LEARNING_RATE)).clamp(0.1, 10.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: Duration = Duration::from_millis(100);

    const BEST: u8 = RateControl::BEST;

    fn residuals(sum: u32, count: u32) -> Residuals {
        let mut residuals = Residuals::default();
        (0..count).for_each(|_| residuals.add(sum, None));
        residuals
    }

    #[test]
    fn larger_quantizers_need_less_bits() {
        let mut all = Residuals::default();
        (0..15).for_each(|log2| all.add(1 << log2, None));
        assert!((1..255).all(|quantizer| all.bits(quantizer) >= all.bits(quantizer + 1)));
    }

    #[test]
    fn classes_have_close_values() {
        for value in [0, 1, 2, 3, 7, 10, 100, 5000, 16_000] {
            let middle = class_middle(logarithmic_class(value, 2), 2);
            assert!(
                (middle - f64::from(value)).abs() <= f64::from(value) / 4.0,
                "{value} {middle}"
            );
        }
    }

    /// Frames of the same kind for a long time, whose sizes are not what the encoder expects.
    #[test]
    fn bitrate_is_kept() {
        for bitrate in [300, 1000, 5000] {
            for error in [0.4, 1.0, 2.5] {
                let mut rate = RateControl::new(bitrate);
                let mut bytes = 0;
                for frame in 0..600 {
                    let residuals = residuals(1500, 6000);
                    rate.start(FRAME * frame);
                    let quantizer = rate.quantizer(frame == 0, &residuals);
                    let size = (residuals.bits(quantizer) * error / 8.0) as usize;
                    rate.finish(frame == 0, size);
                    if frame >= 100 {
                        bytes += size;
                    }
                }
                let kbps = bytes as f64 * 8.0 / 50.0 / 1000.0;
                // The rates of the best and of the worst quality.
                let limits = [255, BEST].map(|quantizer| residuals(1500, 6000).bits(quantizer) * error / 100.0);
                let ratio = kbps / f64::from(bitrate).clamp(limits[0], limits[1]);
                assert!((0.9..1.1).contains(&ratio), "{bitrate} {error}: {kbps:.0}");
            }
        }
    }

    #[test]
    fn small_changes_have_the_best_quality_and_time_can_go_back() {
        let mut rate = RateControl::new(1000);
        rate.start(FRAME * 5);
        assert_eq!(rate.quantizer(false, &residuals(500, 100)), BEST);
        rate.finish(false, 2000);
        rate.start(FRAME * 2);
        assert_eq!(rate.quantizer(false, &Residuals::default()), BEST);
        rate.finish(false, usize::MAX);
        rate.start(Duration::MAX);
        let worst = rate.quantizer(false, &residuals(u32::MAX, 100_000));
        assert!(worst > BEST);
    }
}
