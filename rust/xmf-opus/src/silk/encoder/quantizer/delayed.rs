//! The quantizer that follows several paths, and decides each sample some samples later.

use super::{closest_levels, scale, short_term_prediction, Filters, Parameters, QuantizerState, Signals};
use crate::silk::encoder::signal::MAX_SHAPING_ORDER;
use crate::silk::fixed::{rand, rshift_round, sat16, smlawb, smulwb, smulww};
use crate::silk::{lpc, LTP_ORDER, MAX_LPC_ORDER, MAX_SUBFRAME_LENGTH};

const MAX_DELAY: usize = 40;
const MAX_PATHS: usize = 4;
/// The cost that puts a path aside.
const PENALTY_Q10: i32 = i32::MAX >> 4;

/// A quantized sample that is not final yet.
#[derive(Clone, Copy, Debug, Default)]
struct Pending {
    seed: i32,
    level_q10: i32,
    output_q14: i32,
    excitation_q15: i32,
    shape_q14: i32,
}

#[derive(Clone, Debug)]
struct Path {
    lpc_q14: [i32; MAX_LPC_ORDER + MAX_SUBFRAME_LENGTH],
    /// A ring, in which the index decreases with time.
    pending: [Pending; MAX_DELAY],
    ar_q14: [i32; MAX_SHAPING_ORDER],
    low_frequency_q14: i32,
    difference_q14: i32,
    seed: i32,
    initial_seed: i8,
    cost_q10: i32,
}

/// A way to continue a path.
#[derive(Clone, Copy, Debug, Default)]
struct Candidate {
    level_q10: i32,
    cost_q10: i32,
    output_q14: i32,
    low_frequency_q14: i32,
    difference_q14: i32,
    shape_q14: i32,
    excitation_q14: i32,
}

impl Path {
    fn new(state: &QuantizerState, seed: i8, last_shape_q14: i32) -> Self {
        let mut path = Self {
            lpc_q14: [0; MAX_LPC_ORDER + MAX_SUBFRAME_LENGTH],
            pending: [Pending::default(); MAX_DELAY],
            ar_q14: state.ar_q14,
            low_frequency_q14: state.low_frequency_q14,
            difference_q14: state.difference_q14,
            seed: i32::from(seed),
            initial_seed: seed,
            cost_q10: 0,
        };
        path.lpc_q14[..MAX_LPC_ORDER].copy_from_slice(&state.lpc_q14);
        path.pending[0].shape_q14 = last_shape_q14;
        path
    }

    fn scale(&mut self, factor_q16: i32) {
        self.low_frequency_q14 = smulww(factor_q16, self.low_frequency_q14);
        self.difference_q14 = smulww(factor_q16, self.difference_q14);
        scale(&mut self.lpc_q14[..MAX_LPC_ORDER], factor_q16);
        scale(&mut self.ar_q14, factor_q16);
        for pending in &mut self.pending {
            pending.excitation_q15 = smulww(factor_q16, pending.excitation_q15);
            pending.shape_q14 = smulww(factor_q16, pending.shape_q14);
        }
    }

    /// Continues from another path, before sample `i` of a subframe is added.
    fn replace_with(&mut self, other: &Self, i: usize) {
        // The older samples are not used any more.
        let used = i..i + MAX_LPC_ORDER;
        self.lpc_q14[used.clone()].copy_from_slice(&other.lpc_q14[used]);
        self.pending = other.pending;
        self.ar_q14 = other.ar_q14;
        self.low_frequency_q14 = other.low_frequency_q14;
        self.difference_q14 = other.difference_q14;
        self.seed = other.seed;
        self.initial_seed = other.initial_seed;
        self.cost_q10 = other.cost_q10;
    }

    /// Runs the warped noise shaping filter. The result has 13 fractional bits less one.
    #[inline]
    fn shape(&mut self, coefficients_q13: &[i16], warping_q16: i32) -> i32 {
        let order = coefficients_q13.len();
        let ar = &mut self.ar_q14[..order];
        let coefficient = |j: usize| i32::from(coefficients_q13[j]);
        let mut even = smlawb(self.difference_q14, ar[0], warping_q16);
        let mut odd = smlawb(ar[0], ar[1].wrapping_sub(even), warping_q16);
        ar[0] = even;
        let mut sum = smlawb(order as i32 / 2, even, coefficient(0));
        for j in (2..order).step_by(2) {
            even = smlawb(ar[j - 1], ar[j].wrapping_sub(odd), warping_q16);
            ar[j - 1] = odd;
            sum = smlawb(sum, odd, coefficient(j - 1));
            odd = smlawb(ar[j], ar[j + 1].wrapping_sub(even), warping_q16);
            ar[j] = even;
            sum = smlawb(sum, even, coefficient(j));
        }
        ar[order - 1] = odd;
        smlawb(sum, odd, coefficient(order - 1))
    }

    /// Finds the two best values for sample `i`, the best one first.
    ///
    /// `periodic_q14` is the prediction from the previous period, minus the shaped noise of this period.
    #[inline]
    fn candidates<const ORDER: usize>(
        &mut self,
        filters: &Filters<'_>,
        warping_q16: i32,
        i: usize,
        position: usize,
        x_q10: i32,
        long_term_q14: i32,
        periodic_q14: i32,
    ) -> [Candidate; 2] {
        self.seed = rand(self.seed);
        let history = &self.lpc_q14[..MAX_LPC_ORDER + i];
        let prediction_q14 = short_term_prediction::<ORDER>(history, filters.prediction_q12) << 4;

        let ar = self.shape(filters.shaping_q13, warping_q16) << 1;
        let ar_q14 = smlawb(ar, self.low_frequency_q14, filters.tilt_q14) << 2;
        let low_q14 = smlawb(
            smulwb(self.pending[position].shape_q14, filters.low_frequency_ma_q14),
            self.low_frequency_q14,
            filters.low_frequency_ar_q14,
        ) << 2;

        let target_q14 = periodic_q14
            .wrapping_add(prediction_q14)
            .saturating_sub(ar_q14.saturating_add(low_q14));
        let sign = if self.seed < 0 { -1 } else { 1 };
        let residual_q10 = x_q10.wrapping_sub(rshift_round(target_q14, 4)).wrapping_mul(sign);
        let residual_q10 = residual_q10.clamp(-(31 << 10), 30 << 10);
        let mut levels = closest_levels(residual_q10, filters.offset_q10, filters.lambda_q10)
            .map(|level| (level.value_q10, level.cost_q20 >> 10));
        if levels[0].1 >= levels[1].1 {
            levels.swap(0, 1);
        }
        levels.map(|(level_q10, cost_q10)| {
            let excitation_q14 = ((level_q10 << 4) * sign).wrapping_add(long_term_q14);
            let output_q14 = excitation_q14.wrapping_add(prediction_q14);
            let difference_q14 = output_q14.wrapping_sub(x_q10 << 4);
            let low_frequency_q14 = difference_q14.wrapping_sub(ar_q14);
            Candidate {
                level_q10,
                cost_q10: self.cost_q10.wrapping_add(cost_q10),
                output_q14,
                low_frequency_q14,
                difference_q14,
                shape_q14: low_frequency_q14.saturating_sub(low_q14),
                excitation_q14,
            }
        })
    }

    #[inline]
    fn push(&mut self, candidate: &Candidate, i: usize, position: usize) {
        self.low_frequency_q14 = candidate.low_frequency_q14;
        self.difference_q14 = candidate.difference_q14;
        self.lpc_q14[MAX_LPC_ORDER + i] = candidate.output_q14;
        self.seed = self.seed.wrapping_add(rshift_round(candidate.level_q10, 10));
        self.cost_q10 = candidate.cost_q10;
        self.pending[position] = Pending {
            seed: self.seed,
            level_q10: candidate.level_q10,
            output_q14: candidate.output_q14,
            excitation_q15: candidate.excitation_q14 << 1,
            shape_q14: candidate.shape_q14,
        };
    }
}

/// The index of the smallest value. The first one wins if several are equal.
#[inline]
fn index_of_min(values: impl Iterator<Item = i32>) -> usize {
    let mut best = (0, i32::MAX);
    for (index, value) in values.enumerate() {
        if value < best.1 || index == 0 {
            best = (index, value);
        }
    }
    best.0
}

/// Gives two different items of a slice, the first one to change.
fn pair<T>(items: &mut [T], changed: usize, read: usize) -> (&mut T, &T) {
    if changed < read {
        let (start, end) = items.split_at_mut(read);
        (&mut start[changed], &end[0])
    } else {
        let (start, end) = items.split_at_mut(changed);
        (&mut end[0], &start[read])
    }
}

/// The part of the quantizer that does not depend on the path.
struct Frame<'a> {
    signals: Signals,
    pulses: &'a mut [i8],
    /// The gains of the pending samples.
    gains_q10: [i32; MAX_DELAY],
    /// Where the last sample is in the rings.
    position: usize,
    delay: usize,
    /// Where the current subframe starts in the frame.
    offset: usize,
}

impl Frame<'_> {
    /// Writes all the pending samples of the best path.
    fn flush(&mut self, path: &Path, scale: impl Fn(i32) -> i16) {
        for i in 0..self.delay {
            let pending = &path.pending[(self.position + self.delay - 1 - i) % MAX_DELAY];
            self.pulses[self.offset + i - self.delay] = rshift_round(pending.level_q10, 10) as i8;
            let out = self.signals.start + i - self.delay;
            self.signals.output[out] = scale(pending.output_q14);
            self.signals.shape_q14[out] = pending.shape_q14;
        }
    }

    fn quantize_subframe<const ORDER: usize>(
        &mut self,
        paths: &mut [Path],
        filters: &Filters<'_>,
        lag: usize,
        warping_q16: i32,
        scaled_q10: &[i32],
        first: bool,
    ) {
        let count = paths.len();
        let mut candidates = [[Candidate::default(); 2]; MAX_PATHS];
        let candidates = &mut candidates[..count];
        let length = scaled_q10.len();
        for (i, &x_q10) in scaled_q10.iter().enumerate() {
            let long_term_q14 = if filters.voiced {
                self.signals.long_term_prediction(filters, lag, i) << 1
            } else {
                0
            };
            let periodic_q14 = if lag > 0 {
                long_term_q14.wrapping_sub(self.signals.harmonic_shaping(filters, lag, i) << 2)
            } else {
                0
            };
            for (path, candidates) in paths.iter_mut().zip(candidates.iter_mut()) {
                *candidates = path.candidates::<ORDER>(
                    filters,
                    warping_q16,
                    i,
                    self.position,
                    x_q10,
                    long_term_q14,
                    periodic_q14,
                );
            }

            self.position = (self.position + MAX_DELAY - 1) % MAX_DELAY;
            let oldest = (self.position + self.delay) % MAX_DELAY;

            // Put aside the paths that do not agree with the best one on the oldest sample.
            let winner = index_of_min(candidates.iter().map(|c| c[0].cost_q10));
            let winner_seed = paths[winner].pending[oldest].seed;
            for (path, candidates) in paths.iter().zip(candidates.iter_mut()) {
                if path.pending[oldest].seed != winner_seed {
                    for candidate in candidates {
                        candidate.cost_q10 = candidate.cost_q10.wrapping_add(PENALTY_Q10);
                    }
                }
            }

            // Replace the worst first candidate by the best second candidate, if that one is better.
            let worst = index_of_min(candidates.iter().map(|c| !c[0].cost_q10));
            let best = index_of_min(candidates.iter().map(|c| c[1].cost_q10));
            if candidates[best][1].cost_q10 < candidates[worst][0].cost_q10 {
                if worst != best {
                    let (changed, read) = pair(paths, worst, best);
                    changed.replace_with(read, i);
                }
                candidates[worst][0] = candidates[best][1];
            }

            if !first || i >= self.delay {
                let pending = &paths[winner].pending[oldest];
                self.pulses[self.offset + i - self.delay] = rshift_round(pending.level_q10, 10) as i8;
                let out = self.signals.start + i - self.delay;
                self.signals.output[out] = lpc::scale_q14(pending.output_q14, self.gains_q10[oldest]);
                self.signals.shape_q14[out] = pending.shape_q14;
                self.signals.excitation_q15[self.signals.excitation_start + i - self.delay] = pending.excitation_q15;
            }

            for (path, candidates) in paths.iter_mut().zip(candidates.iter()) {
                path.push(&candidates[0], i, self.position);
            }
            self.gains_q10[self.position] = filters.gain_q10;
        }
        for path in paths {
            path.lpc_q14.copy_within(length..length + MAX_LPC_ORDER, 0);
        }
        self.signals.start += length;
        self.signals.excitation_start += length;
        self.offset += length;
    }
}

impl QuantizerState {
    pub(super) fn quantize_with_delay<const ORDER: usize>(
        &mut self,
        parameters: &Parameters,
        input: &[i16],
        pulses: &mut [i8],
    ) -> i8 {
        let length = parameters.subframe_length;
        let memory = parameters.ltp_memory();
        let mut paths: [Path; MAX_PATHS] = std::array::from_fn(|k| {
            let seed = (k as i8 + parameters.seed) & 3;
            Path::new(self, seed, self.shape_q14[memory - 1])
        });
        let paths = &mut paths[..parameters.paths];

        // The samples that prediction needs must be final.
        let mut lag = self.lag;
        let min_lag = if parameters.is_voiced() {
            parameters.lags[..parameters.subframes].iter().copied().min()
        } else {
            Some(lag).filter(|&lag| lag > 0)
        };
        let max_delay = min_lag.map_or(MAX_DELAY, |lag| lag - LTP_ORDER / 2 - 1);
        let mut frame = Frame {
            signals: Signals::new(self, memory),
            pulses,
            gains_q10: [0; MAX_DELAY],
            position: 0,
            delay: max_delay.min(MAX_DELAY).min(length),
            offset: 0,
        };
        let mut scaled_q10 = [0; MAX_SUBFRAME_LENGTH];
        let scaled_q10 = &mut scaled_q10[..length];

        let mut first = true;
        for (k, input) in input.chunks_exact(length).enumerate() {
            let filters = parameters.filters(k);
            if filters.voiced {
                lag = parameters.lags[k];
            }
            if k == 2 && parameters.filters_past(k) {
                // The filter changes, so that all the past samples must be final.
                let winner = index_of_min(paths.iter().map(|path| path.cost_q10));
                for (k, path) in paths.iter_mut().enumerate() {
                    if k != winner {
                        path.cost_q10 = path.cost_q10.wrapping_add(PENALTY_Q10);
                    }
                }
                let gain_q16 = parameters.gains_q16[1];
                frame.flush(&paths[winner], |x| sat16(rshift_round(smulww(x, gain_q16), 14)));
                first = true;
            }
            let factor =
                frame
                    .signals
                    .begin_subframe(parameters, k, input, scaled_q10, &mut self.gain_q16, frame.delay);
            if let Some(factor_q16) = factor {
                for path in paths.iter_mut() {
                    path.scale(factor_q16);
                }
            }
            frame.quantize_subframe::<ORDER>(paths, &filters, lag, parameters.warping_q16, scaled_q10, first);
            first = false;
        }

        let winner = &paths[index_of_min(paths.iter().map(|path| path.cost_q10))];
        let gain_q10 = parameters.gains_q16[parameters.subframes - 1] >> 6;
        frame.flush(winner, |x| lpc::scale_q14(x, gain_q10));
        self.lpc_q14.copy_from_slice(&winner.lpc_q14[..MAX_LPC_ORDER]);
        self.ar_q14 = winner.ar_q14;
        self.low_frequency_q14 = winner.low_frequency_q14;
        self.difference_q14 = winner.difference_q14;
        self.lag = parameters.lags[parameters.subframes - 1];
        frame.signals.save(self, memory);
        winner.initial_seed
    }
}
