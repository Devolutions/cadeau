//! Choice of the quantizer, to keep the bitrate.
//!
//! The screen often does not change for a while, and then changes a lot at once. The best quality for a size comes from a
//! quantizer that stays about the same. So the encoder remembers what the last seconds needed, and takes the quantizer
//! that would give them the wanted bitrate. What a frame needs is estimated from the residuals of its squares of 8x8,
//! before it is coded: there is no second try.

use std::time::Duration;

use crate::tables::quantizer::ac_step;

/// Seconds that the encoder remembers. What is older counts less and less.
const MEMORY: f64 = 12.0;
/// Seconds of bitrate that can be saved, or used too early.
const WINDOW: f64 = 9.0;
/// Part of the bits that can still be used that one frame can take.
const FRAME_SHARE: f64 = 0.25;
/// How fast the estimates follow the true sizes.
const LEARNING_RATE: f64 = 0.1;

/// How large the residuals of the squares of 8x8 are.
#[derive(Debug, Clone, PartialEq)]
pub struct Residuals {
    /// Number of squares for each class of the sum of their transformed differences.
    counts: [f32; Self::CLASSES],
    /// Bits that do not depend on the quantizer.
    fixed_bits: f32,
}

impl Default for Residuals {
    fn default() -> Self {
        Self {
            counts: [0.0; Self::CLASSES],
            fixed_bits: 0.0,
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
            self.fixed_bits += bits as f32;
        } else {
            self.counts[logarithmic_class(sum, Self::FINE_LOG2).min(Self::CLASSES - 1)] += 1.0;
        }
    }

    pub fn append(&mut self, other: &Self) {
        self.fixed_bits += other.fixed_bits;
        for (count, other) in self.counts.iter_mut().zip(other.counts) {
            *count += other;
        }
    }

    /// Number of squares that need a residual.
    pub fn count(&self) -> f32 {
        self.counts.iter().sum()
    }

    /// Makes them count less.
    fn scale(&mut self, factor: f32) {
        self.fixed_bits *= factor;
        self.counts.iter_mut().for_each(|count| *count *= factor);
    }

    /// Returns about how many bits they take with a quantizer.
    pub fn bits(&self, quantizer: u8) -> f64 {
        let step = f64::from(ac_step(quantizer.into(), 8));
        let classes = self.counts.iter().enumerate().filter(|(_, count)| **count > 0.0);
        let bits: f64 = classes
            .map(|(class, count)| f64::from(*count) * square_cost(class_middle(class, Self::FINE_LOG2) / step).0)
            .sum();
        bits + f64::from(self.fixed_bits)
    }

    /// Returns about the sum of the squared errors with a quantizer.
    fn squared_error(&self, quantizer: u8) -> f64 {
        // The coefficients are 8 times larger than the samples.
        let coef_step = f64::from(ac_step(quantizer.into(), 8));
        let step = coef_step / 8.0;
        let classes = self.counts.iter().enumerate();
        let errors = classes.map(|(class, count)| {
            let ratio = class_middle(class, Self::FINE_LOG2) / coef_step;
            // Below the first measured point, nothing is coded: the error is the residual, for any quantizer.
            let (first, _, first_error) = MEASURED[1];
            let error = if ratio < first {
                first_error * (ratio / first).powi(2)
            } else {
                square_cost(ratio).1
            };
            f64::from(*count) * error
        });
        errors.sum::<f64>() * step * step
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

/// How good a picture is.
#[derive(Debug, Clone, Copy)]
pub struct Shown {
    /// Sum for the luma samples.
    pub squared_error: f64,
    /// The average one.
    pub quantizer: u8,
}

#[derive(Debug, Clone)]
pub struct RateControl {
    bits_per_second: f64,
    /// The largest quantizer that is accepted.
    max_quantizer: u8,
    /// Bits that were not used yet. Negative when too many were.
    credit: f64,
    last_time: Option<Duration>,
    /// Residuals of the last seconds.
    memory: Residuals,
    /// What the sizes are, compared with the estimates.
    correction: f64,
    /// Estimate for the frame.
    estimate: f64,
    last_key_time: Option<Duration>,
}

impl RateControl {
    /// The best quality, with a PSNR of about 49 dB on screens. Better ones only make the recordings larger.
    pub const BEST: u8 = 90;
    /// The same for films: better ones mostly code their noise.
    const BEST_FILM: u8 = 105;
    /// Text is still easy to read. Worse ones are only for a large debt.
    const WORST: u8 = 200;

    /// `bitrate` is in kbit/s.
    pub fn new(bitrate: u32, max_quantizer: u8) -> Self {
        Self {
            bits_per_second: f64::from(bitrate) * 1000.0,
            max_quantizer,
            credit: 0.0,
            last_time: None,
            memory: Residuals::default(),
            correction: 1.0,
            estimate: 0.0,
            last_key_time: None,
        }
    }

    /// Most bits to save, or to use too early.
    fn limit(&self) -> f64 {
        self.bits_per_second * WINDOW
    }

    /// Starts a frame. `time` is when it is shown: what comes before the last frame counts as the same time.
    pub fn start(&mut self, time: Duration) {
        let elapsed = self
            .last_time
            .map_or(0.0, |last| time.saturating_sub(last).as_secs_f64());
        self.last_time = Some(self.last_time.map_or(time, |last| last.max(time)));
        self.credit = (self.credit + elapsed * self.bits_per_second).min(self.limit());
        self.memory.scale((-elapsed / MEMORY).exp() as f32);
    }

    /// Returns the quantizer that gives the wanted bitrate to the last seconds.
    pub fn steady_quantizer(&self) -> u8 {
        // The saved bits are used little by little, and the same for those that are missing.
        let share = (1.0 + self.credit / self.limit()).max(0.25);
        let bits = self.bits_per_second * MEMORY * share;
        self.smallest_quantizer(&self.memory, bits, Self::BEST)
    }

    /// Returns the best quality that takes at most these bits.
    fn smallest_quantizer(&self, residuals: &Residuals, bits: f64, best: u8) -> u8 {
        // The bits only become less with larger quantizers.
        let worst = if self.credit > -0.9 * self.limit() {
            Self::WORST
        } else {
            u8::MAX
        };
        let best = best.min(self.max_quantizer);
        let (mut low, mut high) = (best, worst.min(self.max_quantizer).max(best));
        while low < high {
            let middle = low + (high - low) / 2;
            if residuals.bits(middle) * self.correction <= bits {
                high = middle;
            } else {
                low = middle + 1;
            }
        }
        low
    }

    /// Returns the largest quantizer for a key frame that is about as good as the picture that it replaces.
    fn key_quantizer(&mut self, residuals: &Residuals, shown: Shown) -> u8 {
        /// Key frames that are closer can get worse little by little. Without this, a caller that asks for all frames as
        /// key frames would never get the bitrate.
        const MIN_INTERVAL: Duration = Duration::from_millis(500);
        /// How much worse a key frame can be: 1 dB, and as much for the quantizer.
        const MORE_ERROR: f64 = 1.26;
        const MORE_QUANTIZER: u8 = 5;

        let last_time = std::mem::replace(&mut self.last_key_time, self.last_time);
        let interval = self
            .last_time
            .zip(last_time)
            .map(|(time, last)| time.saturating_sub(last));
        // The estimate of the error is too low for text with the largest quantizers.
        let most = shown.quantizer.saturating_add(MORE_QUANTIZER);
        if interval.is_some_and(|interval| interval < MIN_INTERVAL) {
            return most;
        }
        let (mut low, mut high) = (1, most);
        while low < high {
            let middle = high - (high - low) / 2;
            if residuals.squared_error(middle) <= shown.squared_error * MORE_ERROR {
                low = middle;
            } else {
                high = middle - 1;
            }
        }
        low
    }

    /// Chooses the quantizer of a frame.
    ///
    /// `shown` is the picture that a key frame replaces. The key frame stays about as good, even when there are no bits
    /// left: it can stay on the screen for a long time.
    pub fn quantizer(&mut self, residuals: &Residuals, is_film: bool, shown: Option<Shown>) -> u8 {
        self.memory.append(residuals);
        let best = if is_film { Self::BEST_FILM } else { Self::BEST };
        let steady = self.steady_quantizer().max(best);
        // The next frames need bits too. What is not good becomes better when nothing else changes.
        let most = (self.credit + self.limit()) * FRAME_SHARE;
        let mut quantizer = self.smallest_quantizer(residuals, most, steady);
        if let Some(shown) = shown {
            quantizer = quantizer.min(self.key_quantizer(residuals, shown).max(best));
        }
        self.estimate = residuals.bits(quantizer);
        quantizer
    }

    /// Returns how many bits can be used to make unchanged areas better.
    pub fn refinement_bits(&self) -> f64 {
        /// Part of the saved bits that a frame uses.
        const SHARE: f64 = 0.1;
        self.credit * SHARE
    }

    /// Learns from the size of the frame.
    pub fn finish(&mut self, bytes: usize) {
        /// Smaller frames are only made of headers and modes.
        const MIN_BITS: f64 = 4000.0;

        let bits = bytes as f64 * 8.0;
        // A debt that is too large would keep the quality bad for a long time.
        self.credit = (self.credit - bits).max(-self.limit());
        if self.estimate > MIN_BITS && bits > MIN_BITS {
            let ratio = (bits / self.estimate / self.correction).clamp(0.25, 4.0);
            self.correction = (self.correction * ratio.powf(LEARNING_RATE)).clamp(0.1, 10.0);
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

    /// Frames of the same kind for a long time, whose sizes are not what the encoder expects. The first ones can use the
    /// bits of a whole window too early, and the next ones give them back: this takes about a minute.
    #[test]
    fn bitrate_is_kept() {
        for bitrate in [300, 1000, 5000] {
            for error in [0.4, 1.0, 2.5] {
                let mut rate = RateControl::new(bitrate, u8::MAX);
                let (mut all_bytes, mut bytes) = (0, 0);
                for frame in 0..1200 {
                    let residuals = residuals(1500, 6000);
                    rate.start(FRAME * frame);
                    let quantizer = rate.quantizer(&residuals, false, None);
                    let size = (residuals.bits(quantizer) * error / 8.0) as usize;
                    rate.finish(size);
                    all_bytes += size;
                    if frame >= 600 {
                        bytes += size;
                    }
                }
                let kbps = bytes as f64 * 8.0 / 60.0 / 1000.0;
                // The rates of the best and of the worst quality.
                let limits = [255, BEST].map(|quantizer| residuals(1500, 6000).bits(quantizer) * error / 100.0);
                let ratio = kbps / f64::from(bitrate).clamp(limits[0], limits[1]);
                assert!((0.9..1.1).contains(&ratio), "{bitrate} {error}: {kbps:.0}");
                // Nothing is over the bitrate for more than the window and one frame.
                let most = f64::from(bitrate) * (120.0 + WINDOW) + limits[1] / 10.0;
                assert!(all_bytes as f64 * 0.008 < most, "{bitrate} {error}: {all_bytes}");
            }
        }
    }

    #[test]
    fn small_changes_have_the_best_quality_and_time_can_go_back() {
        let mut rate = RateControl::new(1000, u8::MAX);
        rate.start(FRAME * 5);
        assert_eq!(rate.quantizer(&residuals(500, 100), false, None), BEST);
        rate.finish(2000);
        rate.start(FRAME * 2);
        assert_eq!(rate.quantizer(&Residuals::default(), false, None), BEST);
        rate.finish(usize::MAX);
        rate.start(Duration::MAX);
        let worst = rate.quantizer(&residuals(u32::MAX, 100_000), false, None);
        assert!(worst > BEST);
    }

    /// What a key frame replaces, when it was coded with a quantizer.
    fn shown(residuals: &Residuals, quantizer: u8) -> Option<Shown> {
        Some(Shown {
            squared_error: residuals.squared_error(quantizer),
            quantizer,
        })
    }

    #[test]
    fn errors_are_larger_with_larger_quantizers() {
        let all = residuals(1500, 100);
        let errors: Vec<_> = [1, 50, 100, 150, 200, 255]
            .map(|quantizer| all.squared_error(quantizer))
            .into();
        assert!(errors.is_sorted(), "{errors:?}");
        // Residuals that are not coded stay as they are.
        let small = residuals(20, 100);
        assert!((small.squared_error(200) / small.squared_error(255) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn key_frames_stay_as_good_without_any_bits_left() {
        let residuals = residuals(1500, 6000);
        for quantizer in [BEST, 120, 160, 200] {
            let mut rate = RateControl::new(300, u8::MAX);
            rate.start(FRAME);
            rate.finish(1 << 24);
            rate.start(FRAME * 2);
            assert!(rate.clone().quantizer(&residuals, false, None) > 200);
            let key = rate.quantizer(&residuals, false, shown(&residuals, quantizer));
            assert!((quantizer..=quantizer + 5).contains(&key), "{quantizer} {key}");
        }
    }

    #[test]
    fn bitrate_is_kept_when_all_frames_are_key_frames() {
        let residuals = residuals(1500, 6000);
        let mut rate = RateControl::new(3000, u8::MAX);
        let (mut last, mut bytes) = (None, 0);
        for frame in 0..1200 {
            rate.start(FRAME * frame);
            let quantizer = rate.quantizer(&residuals, false, last);
            last = shown(&residuals, quantizer);
            let size = (residuals.bits(quantizer) / 8.0) as usize;
            rate.finish(size);
            bytes += if frame >= 600 { size } else { 0 };
        }
        let kbps = bytes as f64 * 8.0 / 60.0 / 1000.0;
        assert!((2700.0..3300.0).contains(&kbps), "{kbps:.0}");
    }

    #[test]
    fn quantizer_has_a_limit() {
        for limit in [1, 60, 100, 150] {
            for is_film in [false, true] {
                let mut rate = RateControl::new(100, limit);
                rate.start(FRAME);
                // The first frame is small, then there is a large debt.
                assert!(rate.quantizer(&residuals(500, 10), is_film, None) <= limit);
                for frame in 2..20 {
                    rate.finish(1 << 20);
                    rate.start(FRAME * frame);
                    assert_eq!(rate.quantizer(&residuals(5000, 100_000), is_film, None), limit);
                    assert!(rate.steady_quantizer() <= limit);
                }
            }
        }
    }
}
