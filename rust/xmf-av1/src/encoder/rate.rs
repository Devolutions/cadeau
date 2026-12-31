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

    /// Chooses the quantizer of a frame.
    pub fn quantizer(&mut self, residuals: &Residuals, is_film: bool) -> u8 {
        self.memory.append(residuals);
        let best = if is_film { Self::BEST_FILM } else { Self::BEST };
        let steady = self.steady_quantizer().max(best);
        // The next frames need bits too. What is not good becomes better when nothing else changes.
        let most = (self.credit + self.limit()) * FRAME_SHARE;
        let quantizer = self.smallest_quantizer(residuals, most, steady);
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
                    let quantizer = rate.quantizer(&residuals, false);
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
        assert_eq!(rate.quantizer(&residuals(500, 100), false), BEST);
        rate.finish(2000);
        rate.start(FRAME * 2);
        assert_eq!(rate.quantizer(&Residuals::default(), false), BEST);
        rate.finish(usize::MAX);
        rate.start(Duration::MAX);
        let worst = rate.quantizer(&residuals(u32::MAX, 100_000), false);
        assert!(worst > BEST);
    }

    #[test]
    fn quantizer_has_a_limit() {
        for limit in [1, 60, 100, 150] {
            for is_film in [false, true] {
                let mut rate = RateControl::new(100, limit);
                rate.start(FRAME);
                // The first frame is small, then there is a large debt.
                assert!(rate.quantizer(&residuals(500, 10), is_film) <= limit);
                for frame in 2..20 {
                    rate.finish(1 << 20);
                    rate.start(FRAME * frame);
                    assert_eq!(rate.quantizer(&residuals(5000, 100_000), is_film), limit);
                    assert!(rate.steady_quantizer() <= limit);
                }
            }
        }
    }
}
