//! The quantizer that follows several paths, and decides each sample some samples later.

use super::{closest_levels, Filters, Parameters, QuantizerState, Signals};
use crate::silk::encoder::signal::MAX_SHAPING_ORDER;
use crate::silk::fixed::{rand, rshift_round, sat16, smlawb, smulwb, smulww, Factor4};
use crate::silk::{lpc, LTP_ORDER, MAX_LPC_ORDER, MAX_SUBFRAME_LENGTH};
use wide::i32x4;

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

/// The states of the filters. Each path has a lane.
struct FilterStates {
    lpc_q14: [i32x4; MAX_LPC_ORDER + MAX_SUBFRAME_LENGTH],
    ar_q14: [i32x4; MAX_SHAPING_ORDER],
}

#[derive(Clone, Debug)]
struct Path {
    /// A ring, in which the index decreases with time.
    pending: [Pending; MAX_DELAY],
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

impl FilterStates {
    fn new(state: &QuantizerState) -> Self {
        let mut states = Self {
            lpc_q14: [i32x4::ZERO; MAX_LPC_ORDER + MAX_SUBFRAME_LENGTH],
            ar_q14: state.ar_q14.map(i32x4::splat),
        };
        for (lanes, &value) in states.lpc_q14.iter_mut().zip(&state.lpc_q14) {
            *lanes = i32x4::splat(value);
        }
        states
    }

    fn scale(&mut self, factor_q16: i32) {
        for lanes in self.lpc_q14[..MAX_LPC_ORDER].iter_mut().chain(&mut self.ar_q14) {
            *lanes = i32x4::new(lanes.to_array().map(|value| smulww(factor_q16, value)));
        }
    }

    /// Continues a path from another one, before sample `i` of a subframe is added.
    fn copy_path(&mut self, to: usize, from: usize, i: usize) {
        // The older samples are not used any more.
        let mut mask = [0; MAX_PATHS];
        mask[to] = -1;
        let mask = i32x4::new(mask);
        for lanes in self.lpc_q14[i..i + MAX_LPC_ORDER].iter_mut().chain(&mut self.ar_q14) {
            *lanes = mask.blend(i32x4::splat(lanes.as_array_ref()[from]), *lanes);
        }
    }

    /// The short-term prediction of sample `i`, with 10 fractional bits.
    #[inline]
    fn prediction<const ORDER: usize>(&self, prediction_q12: &[Factor4; ORDER], i: usize) -> [i32; MAX_PATHS] {
        let history = &self.lpc_q14[MAX_LPC_ORDER + i - ORDER..MAX_LPC_ORDER + i];
        let mut sum = i32x4::splat(ORDER as i32 / 2);
        for (&lanes, factor) in history.iter().rev().zip(prediction_q12) {
            sum += factor.smulwb(lanes);
        }
        sum.to_array()
    }

    /// Runs the warped noise shaping filter. The result has 13 fractional bits less one.
    #[inline]
    fn shape(&mut self, differences_q14: i32x4, coefficients_q13: &[Factor4], warping: &Factor4) -> [i32; MAX_PATHS] {
        let order = coefficients_q13.len();
        let ar = &mut self.ar_q14[..order];
        let mut sum = i32x4::splat(order as i32 / 2);
        // The input of the next section, before it was delayed
        let mut previous = differences_q14;
        let mut out = i32x4::ZERO;
        for (ar, coefficient) in ar.iter_mut().zip(coefficients_q13) {
            let old = *ar;
            out = previous + warping.smulwb(old - out);
            previous = old;
            *ar = out;
            sum += coefficient.smulwb(out);
        }
        sum.to_array()
    }
}

impl Path {
    fn new(state: &QuantizerState, seed: i8, last_shape_q14: i32) -> Self {
        let mut path = Self {
            pending: [Pending::default(); MAX_DELAY],
            low_frequency_q14: state.low_frequency_q14,
            difference_q14: state.difference_q14,
            seed: i32::from(seed),
            initial_seed: seed,
            cost_q10: 0,
        };
        path.pending[0].shape_q14 = last_shape_q14;
        path
    }

    fn scale(&mut self, factor_q16: i32) {
        self.low_frequency_q14 = smulww(factor_q16, self.low_frequency_q14);
        self.difference_q14 = smulww(factor_q16, self.difference_q14);
        for pending in &mut self.pending {
            pending.excitation_q15 = smulww(factor_q16, pending.excitation_q15);
            pending.shape_q14 = smulww(factor_q16, pending.shape_q14);
        }
    }

    /// Finds the two best values for sample `i`, the best one first.
    ///
    /// `prediction_q10` and `shaped` are the results of the filters. `periodic_q14` is the prediction from the previous
    /// period, minus the shaped noise of this period.
    #[inline]
    fn candidates(
        &mut self,
        filters: &Filters<'_>,
        prediction_q10: i32,
        shaped: i32,
        position: usize,
        x_q10: i32,
        long_term_q14: i32,
        periodic_q14: i32,
    ) -> [Candidate; 2] {
        self.seed = rand(self.seed);
        let prediction_q14 = prediction_q10 << 4;
        let ar_q14 = smlawb(shaped << 1, self.low_frequency_q14, filters.tilt_q14) << 2;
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
        let levels = closest_levels(residual_q10, filters.offset_q10, filters.lambda_q10)
            .map(|level| (level.value_q10, level.cost_q20 >> 10));
        let best = usize::from(levels[0].1 >= levels[1].1);
        [levels[best], levels[1 - best]].map(|(level_q10, cost_q10)| {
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
    fn push(&mut self, candidate: &Candidate, position: usize) {
        self.low_frequency_q14 = candidate.low_frequency_q14;
        self.difference_q14 = candidate.difference_q14;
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
        states: &mut FilterStates,
        paths: &mut [Path],
        filters: &Filters<'_>,
        lag: usize,
        warping_q16: i32,
        scaled_q10: &[i32],
        first: bool,
    ) {
        let warping = Factor4::new(warping_q16 as i16);
        let prediction_q12: [_; ORDER] = std::array::from_fn(|j| Factor4::new(filters.prediction_q12[j]));
        let mut shaping_q13 = [Factor4::new(0); MAX_SHAPING_ORDER];
        let shaping_q13 = &mut shaping_q13[..filters.shaping_q13.len()];
        for (factor, &coefficient) in shaping_q13.iter_mut().zip(filters.shaping_q13) {
            *factor = Factor4::new(coefficient);
        }

        let count = paths.len();
        let mut candidates = [[Candidate::default(); 2]; MAX_PATHS];
        let mut differences_q14 = [0; MAX_PATHS];
        for (difference, path) in differences_q14.iter_mut().zip(&*paths) {
            *difference = path.difference_q14;
        }
        let mut differences_q14 = i32x4::new(differences_q14);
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
            let predictions_q10 = states.prediction(&prediction_q12, i);
            let shaped = states.shape(differences_q14, shaping_q13, &warping);
            let active = &mut candidates[..count];
            for (k, (path, candidates)) in paths.iter_mut().zip(active.iter_mut()).enumerate() {
                *candidates = path.candidates(
                    filters,
                    predictions_q10[k],
                    shaped[k],
                    self.position,
                    x_q10,
                    long_term_q14,
                    periodic_q14,
                );
            }

            self.position = (self.position + MAX_DELAY - 1) % MAX_DELAY;
            let oldest = (self.position + self.delay) % MAX_DELAY;

            // Put aside the paths that do not agree with the best one on the oldest sample.
            let winner = index_of_min(active.iter().map(|c| c[0].cost_q10));
            let winner_seed = paths[winner].pending[oldest].seed;
            for (path, candidates) in paths.iter().zip(active.iter_mut()) {
                if path.pending[oldest].seed != winner_seed {
                    for candidate in candidates {
                        candidate.cost_q10 = candidate.cost_q10.wrapping_add(PENALTY_Q10);
                    }
                }
            }

            // Replace the worst first candidate by the best second candidate, if that one is better.
            let worst = index_of_min(active.iter().map(|c| !c[0].cost_q10));
            let best = index_of_min(active.iter().map(|c| c[1].cost_q10));
            if active[best][1].cost_q10 < active[worst][0].cost_q10 {
                if worst != best {
                    let (changed, read) = pair(paths, worst, best);
                    changed.clone_from(read);
                    states.copy_path(worst, best, i);
                }
                active[worst][0] = active[best][1];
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
                path.push(&candidates[0], self.position);
            }
            let [a, b, c, d] = &candidates;
            let lanes = |value: fn(&Candidate) -> i32| i32x4::new([a, b, c, d].map(|candidates| value(&candidates[0])));
            states.lpc_q14[MAX_LPC_ORDER + i] = lanes(|candidate| candidate.output_q14);
            differences_q14 = lanes(|candidate| candidate.difference_q14);
            self.gains_q10[self.position] = filters.gain_q10;
        }
        states.lpc_q14.copy_within(length..length + MAX_LPC_ORDER, 0);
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
        let mut states = FilterStates::new(self);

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
                states.scale(factor_q16);
                for path in paths.iter_mut() {
                    path.scale(factor_q16);
                }
            }
            frame.quantize_subframe::<ORDER>(
                &mut states,
                paths,
                &filters,
                lag,
                parameters.warping_q16,
                scaled_q10,
                first,
            );
            first = false;
        }

        let lane = index_of_min(paths.iter().map(|path| path.cost_q10));
        let winner = &paths[lane];
        let gain_q10 = parameters.gains_q16[parameters.subframes - 1] >> 6;
        frame.flush(winner, |x| lpc::scale_q14(x, gain_q10));
        for (value, lanes) in self.lpc_q14.iter_mut().zip(&states.lpc_q14) {
            *value = lanes.as_array_ref()[lane];
        }
        self.ar_q14 = states.ar_q14.map(|lanes| lanes.as_array_ref()[lane]);
        self.low_frequency_q14 = winner.low_frequency_q14;
        self.difference_q14 = winner.difference_q14;
        self.lag = parameters.lags[parameters.subframes - 1];
        frame.signals.save(self, memory);
        winner.initial_seed
    }
}
