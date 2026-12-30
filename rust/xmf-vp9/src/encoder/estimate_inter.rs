//! Chooses the modes of the blocks of inter frames from estimates (`vp9_pick_inter_mode` in `vp9_pickmode.c`).

use std::iter;

use super::bitstream::InterContext;
use super::block::{ModeInfo, EIGHTTAP, EIGHTTAP_SMOOTH, SWITCHABLE_FILTERS};
use super::dsp::{by_width, sad as sad_of, View};
use super::estimate::{CoefCost, LumaModel, Skip};
use super::motion::Found;
use super::partition::samples_log2;
use super::rd::rd_cost;
use super::rdo_inter::{mode_threshold, ReferenceState};
use super::speed::{Precision, Speed, BLOCK_32X32};
use super::tile::{Choice, SourceChange, TileCoder};
use crate::codec::frame::Mv;
use crate::codec::tables::{
    BLOCK_16X16, DC_PRED, H_PRED, INTRA_FRAME, LAST_FRAME, MAX_TXSIZE, MI_WIDTH_LOG2, NEARESTMV, NEARMV, NEWMV,
    NUM_4X4_HIGH, NUM_4X4_WIDE, SWITCHABLE, TM_PRED, V_PRED, ZEROMV,
};

const GOLDEN: i8 = LAST_FRAME + 1;

/// The inter modes in the order of the search.
const TRIALS: [(u8, i8); 8] = [
    (ZEROMV, LAST_FRAME),
    (NEARESTMV, LAST_FRAME),
    (ZEROMV, GOLDEN),
    (NEARMV, LAST_FRAME),
    (NEWMV, LAST_FRAME),
    (NEARESTMV, GOLDEN),
    (NEARMV, GOLDEN),
    (NEWMV, GOLDEN),
];

/// Thresholds of the inter modes, starting with [`NEARESTMV`].
const INTER_THRESHOLDS: [i32; 4] = [300, 1000, 2000, 1000];

/// The intra modes in the order of the search, with their thresholds.
const INTRA_TRIALS: [(u8, i32); 4] = [(DC_PRED, 1000), (V_PRED, 2000), (H_PRED, 2000), (TM_PRED, 1000)];

/// Golden blocks are not tried if the average squared difference from the last frame is less than this, for 4x4 samples.
const SMALL_ERROR: u32 = 500;

/// How the thresholds change with the modes that the blocks choose, in units of 1/32. By the size of the block, then the
/// reference, then the position of the mode in the lists above.
#[derive(Clone, Debug)]
pub struct EstimateFactors([[[i32; 4]; 3]; 13]);

impl Default for EstimateFactors {
    fn default() -> Self {
        EstimateFactors([[[32; 4]; 3]; 13])
    }
}

/// What the search knows about a reference.
#[derive(Clone, Copy, Debug, Default)]
struct Reference {
    state: ReferenceState,
    /// Whether the second vector is not worth a try.
    is_constant: bool,
    /// Whether the other reference is much better.
    is_poor: bool,
    /// By the mode.
    vectors: [Option<Mv>; 4],
    is_checked: [bool; 4],
}

/// The best mode so far.
struct Best {
    choice: Choice,
    cost: i64,
    skip: Skip,
    /// Whether the first estimate already found that there is nothing to code.
    is_settled: bool,
}

/// What the first estimate of an inter mode finds out.
#[derive(Clone, Copy, Debug, Default)]
struct Progress {
    /// Whether there is nothing to code.
    is_settled: bool,
    /// Whether each of the chroma planes is predicted.
    has_chroma: [bool; 2],
}

fn has_fraction(vector: Mv) -> bool {
    (vector.row() | vector.col()) & 7 != 0
}

impl TileCoder<'_> {
    /// Looks for a new vector in the last frame, and gives its rate. Gives nothing if the rate alone costs too much.
    fn estimate_last_vector(&self, state: &ReferenceState, limit: i64) -> Option<(Mv, i32)> {
        let frame = self.frame;
        let nearest = state.candidates.vectors[0];
        let mut search = self.search(LAST_FRAME, nearest);
        search.limit_distance();
        let start = [i32::from(state.start.row()) >> 3, i32::from(state.start.col()) >> 3];
        let found = if let Some(vector) = self.superblock.vector {
            Found::from([i32::from(vector.row()) >> 3, i32::from(vector.col()) >> 3])
        } else if frame.has_motion {
            search.search_squares(start, 2)
        } else if frame.features.speed == Speed::Nine {
            search.search_cross(start).into()
        } else {
            search.search_squares(start, 6)
        };
        let position = found.position;
        let whole = Mv::new(position[0] * 8, position[1] * 8);
        let mode_rate =
            frame.inter_costs.mode[usize::from(state.candidates.mode_context)][usize::from(NEWMV - NEARESTMV)];
        if rd_cost(frame.multiplier, frame.motion.rate(whole, nearest) + mode_rate, 0) > limit {
            return None;
        }
        search.limits = self.search_limits();
        let precision = if frame.features.adapts_precision && position == [0, 0] {
            Precision::Quarter
        } else {
            frame.features.precision
        };
        let vector = search.refine(found, precision.rounds());
        Some((vector, frame.motion.rate(vector, nearest)))
    }

    /// Looks for a new vector in the golden frame, unless it seems worse than the last frame.
    fn estimate_golden_vector(&self, state: &ReferenceState, last_sad: i32, best_sad: i32) -> Option<(Mv, i32)> {
        if self.block.size < BLOCK_16X16 {
            return None;
        }
        let nearest = state.candidates.vectors[0];
        let search = self.search(GOLDEN, nearest);
        let (vector, sad) = search.estimate();
        let sad = sad as i32;
        if sad > last_sad || sad + ((samples_log2(self.block.size) as i32) << 4) > best_sad {
            return None;
        }
        // The rate is that of the vector before the last improvements.
        let rate = self.frame.motion.rate(vector, nearest);
        let position = [i32::from(vector.row()) >> 3, i32::from(vector.col()) >> 3];
        let vector = search.refine(position.into(), self.frame.features.precision.rounds());
        Some((vector, rate))
    }

    /// Whether the estimate for the large blocks is also good enough for those of 32x32 samples.
    fn trusts_large_model(&self) -> bool {
        self.frame.features.speed == Speed::Nine && self.superblock.change != Some(SourceChange::VeryHigh)
    }

    /// Whether the modes can use each of the last and the golden frames.
    fn usable_references(&self) -> [bool; 2] {
        let frame = self.frame;
        let [has_last, has_golden, _] = frame.uses;
        let age = frame.frames_since_golden;
        let is_golden_useful = frame.features.speed != Speed::Nine || {
            let steady_frames = i32::from(self.history.steady_frames(self.block.row, self.block.column));
            self.superblock.change == Some(SourceChange::VeryHigh)
                && frame.average_low_motion >= 60
                && age + 1 >= steady_frames
                && steady_frames <= 40
                && age <= 120
        };
        [has_last, has_golden && is_golden_useful]
    }

    /// Estimates the cost of the luma. Also looks at the chroma if there is nothing to code in the luma of a large
    /// block.
    fn model_inter_luma(&mut self, is_apart: bool, progress: &mut Progress) -> LumaModel {
        let smallest = if self.trusts_large_model() {
            BLOCK_32X32
        } else {
            BLOCK_32X32 + 1
        };
        let is_large = self.block.size >= smallest && !self.frame.is_lossless();
        let model = {
            let prediction = if is_apart {
                View::new(&self.worker.scratch.prediction[0], 64)
            } else {
                self.output(0)
            };
            if is_large {
                self.model_large_luma(prediction)
            } else {
                self.model_luma(prediction)
            }
        };
        if is_large && model.skip == Skip::All {
            progress.is_settled |= (1..3).all(|plane| {
                self.predict_inter(iter::once(plane));
                progress.has_chroma[plane - 1] = true;
                self.is_chroma_negligible(plane, model.tx_size)
            });
        }
        model
    }

    /// Predicts the luma with the better one of two filters.
    fn estimate_filter(&mut self, progress: &mut Progress) -> LumaModel {
        let multiplier = self.frame.multiplier;
        let costs = self.frame.costs.filter[self.block.neighbors.filter_context()];
        self.mode.filter = EIGHTTAP;
        self.predict_inter(0..1);
        let regular = self.model_inter_luma(false, progress);
        let regular_progress = *progress;
        self.mode.filter = EIGHTTAP_SMOOTH;
        self.predict_apart(0..1);
        // This one starts with what the first one found out.
        let smooth = self.model_inter_luma(true, progress);
        let cost = |model: &LumaModel, filter: u8| {
            rd_cost(multiplier, model.rate + costs[usize::from(filter)], model.distortion)
        };
        if cost(&smooth, EIGHTTAP_SMOOTH) < cost(&regular, EIGHTTAP) {
            self.accept_prediction(0..1);
            smooth
        } else {
            self.mode.filter = EIGHTTAP;
            *progress = regular_progress;
            regular
        }
    }

    /// Estimates the cost of the chroma planes that matter, and adds their errors to those of the luma.
    fn estimate_chroma(&self, errors: &mut [u32; 2]) -> (i32, i64) {
        let (width, height) = self.dimensions(1);
        let (mut rate, mut distortion) = (0, 0);
        for plane in (1..3).filter(|plane| self.superblock.uses_chroma[plane - 1]) {
            let (cost, plane_errors) = self.model_chroma(plane, [0, 0], width, height);
            rate += cost.rate;
            distortion += cost.distortion;
            for (total, error) in errors.iter_mut().zip(plane_errors) {
                *total = total.saturating_add(error);
            }
        }
        (rate, distortion)
    }

    /// Whether the prediction of both chroma planes is the same as the source.
    fn is_chroma_equal(&mut self, progress: &Progress) -> bool {
        if progress.has_chroma != [true; 2] {
            self.predict_inter(1..3);
        }
        let (width, height) = self.dimensions(1);
        (1..3).all(|plane| by_width!(width, sad_of(self.source(plane), self.output(plane), height)) == 0)
    }

    /// Chooses the mode of a block of an inter frame.
    pub fn estimate_inter_mode(&mut self) -> Choice {
        let frame = self.frame;
        let size = self.block.size;
        let is_still = self.superblock.change == Some(SourceChange::None);
        self.source_variance = self.sample_variance();
        let uses = self.usable_references();
        if size < BLOCK_32X32 {
            // The next blocks of the superblock look for their own vectors, even the larger ones.
            self.superblock.vector = None;
        }
        let is_flat = self.source_variance == 0;
        // Scenes that change or scroll are not trusted as much.
        let is_unsettled = frame.is_scene_change || frame.has_motion;

        let mut references = [Reference::default(); 2];
        references[0].state.sad = self.worker.last_sad;
        for (i, known) in references.iter_mut().enumerate() {
            if uses[i] {
                let reference = i as i8 + 1;
                let (candidates, is_constant) = self.quick_candidates(reference);
                let [nearest, near] = candidates.vectors;
                *known = Reference {
                    state: self.look_around(reference, candidates),
                    is_constant,
                    vectors: [Some(nearest), Some(near), Some(Mv::ZERO), None],
                    ..Reference::default()
                };
            }
        }
        let costs = self.reference_costs();
        let neighbors = &self.block.neighbors;
        let has_fixed_filter = frame.features.default_filter != SWITCHABLE;
        let shared_filter = if has_fixed_filter {
            Some(frame.features.default_filter)
        } else {
            [neighbors.above, neighbors.left]
                .into_iter()
                .flatten()
                .find(|mode| mode.is_inter())
                .map(|mode| mode.filter)
        };
        let searches_filter = !has_fixed_filter
            && (!frame.features.alternates_filters || {
                let position = (self.block.row + self.block.column) >> MI_WIDTH_LOG2[usize::from(size)];
                (position + frame.video_frame as usize) % 2 == 1
            });
        let filter_costs = frame.costs.filter[neighbors.filter_context()];
        let [coded, skipped] = self.skip_costs();

        self.mode.uv_mode = DC_PRED;
        let mut best = Best {
            choice: Choice::default(),
            cost: i64::MAX,
            skip: Skip::None,
            is_settled: false,
        };
        let mut first = None;
        let mut still_error = u32::MAX;
        let mut best_sad = i32::MAX;
        for (i, &(mode, reference)) in TRIALS.iter().enumerate() {
            let index = reference as usize - 1;
            let mode_index = usize::from(mode - NEARESTMV);
            if !uses[index] || (reference == GOLDEN && still_error < SMALL_ERROR) {
                continue;
            }
            let is_zero = references[index].vectors[mode_index] == Some(Mv::ZERO);
            let is_useless = if is_zero {
                is_flat && reference == LAST_FRAME && !is_still
            } else {
                is_still
            };
            if is_useless || (mode == NEARMV && (size >= BLOCK_32X32 || references[index].is_constant)) {
                continue;
            }
            if !is_zero || reference != LAST_FRAME {
                let other = 1 - index;
                references[index].is_poor |=
                    uses[other] && references[index].state.sad > references[other].state.sad << 1;
            }
            if references[index].is_poor {
                continue;
            }
            let threshold = mode_threshold(INTER_THRESHOLDS[mode_index], size, frame.threshold_factor)
                << u32::from(best.skip != Skip::None);
            let factor = self.tile.estimate_factors.0[usize::from(size)][index + 1][mode_index];
            if !is_zero && best.cost < (i64::from(threshold) * i64::from(factor)) >> 5 {
                continue;
            }
            let vector_rate = if mode == NEWMV {
                let state = &references[index].state;
                let found = if reference == LAST_FRAME {
                    self.estimate_last_vector(state, best.cost)
                } else {
                    self.estimate_golden_vector(state, references[0].state.sad, best_sad)
                };
                let Some((vector, rate)) = found else { continue };
                references[index].vectors[mode_index] = Some(vector);
                rate
            } else {
                0
            };
            let known = &mut references[index];
            let vector = known.vectors[mode_index].unwrap_or_default();
            let is_repeated = (0..4)
                .any(|other| other != mode_index && known.is_checked[other] && known.vectors[other] == Some(Mv::ZERO));
            if vector == Mv::ZERO && is_repeated {
                continue;
            }
            if mode == NEWMV && reference == LAST_FRAME && frame.uses[1] {
                let position = [i32::from(vector.row()) >> 3, i32::from(vector.col()) >> 3];
                best_sad = self.search(reference, Mv::ZERO).sad(position) as i32;
                known.state.sad = best_sad;
            }
            if mode != NEARESTMV && known.vectors[0] == Some(vector) {
                continue;
            }

            let candidates = known.state.candidates;
            self.mode.mode = mode;
            self.mode.reference = reference;
            self.mode.mv = vector;
            let mut progress = Progress::default();
            let looks_for_filter = (mode == NEWMV || shared_filter.is_none())
                && searches_filter
                && reference == LAST_FRAME
                && has_fraction(vector);
            let model = if looks_for_filter {
                first.get_or_insert(ModeInfo {
                    filter: EIGHTTAP,
                    ..self.mode
                });
                self.estimate_filter(&mut progress)
            } else {
                self.mode.filter = shared_filter.unwrap_or(EIGHTTAP);
                first.get_or_insert(self.mode);
                self.predict_inter(0..1);
                let model = self.model_inter_luma(false, &mut progress);
                if reference == LAST_FRAME && vector == Mv::ZERO {
                    still_error = model.squares >> (samples_log2(size) - 4);
                }
                model
            };
            self.mode.tx_size = model.tx_size;
            let mut errors = [model.variance, model.squares];
            let mut skip = model.skip;
            let (mut rate, mut distortion) = (model.rate, model.distortion);
            if progress.is_settled {
                rate += skipped;
            } else {
                let (cost, energy) = if frame.features.trusts_model && size < BLOCK_32X32 {
                    let cost = CoefCost {
                        rate: model.rate,
                        distortion: model.distortion,
                        is_empty: false,
                    };
                    (cost, i64::from(i32::MAX))
                } else {
                    let cost = self.estimate_luma(model.tx_size, Some(model.squares));
                    (cost, i64::from(model.squares) << 4)
                };
                (rate, distortion) = (skipped, cost.distortion);
                skip = Skip::All;
                if !cost.is_empty {
                    if rd_cost(frame.multiplier, cost.rate, cost.distortion) < rd_cost(frame.multiplier, 0, energy) {
                        rate = cost.rate + coded;
                        skip = Skip::None;
                    } else {
                        distortion = energy;
                    }
                }
            }
            if has_fraction(vector) && !has_fixed_filter {
                rate += filter_costs[usize::from(self.mode.filter)];
            }
            if !progress.is_settled {
                for plane in 1..3 {
                    if self.superblock.uses_chroma[plane - 1] && !progress.has_chroma[plane - 1] {
                        self.predict_inter(iter::once(plane));
                        progress.has_chroma[plane - 1] = true;
                    }
                }
                let (chroma_rate, chroma_distortion) = self.estimate_chroma(&mut errors);
                rate += chroma_rate;
                distortion += chroma_distortion;
            }
            let mode_rate = frame.inter_costs.mode[usize::from(candidates.mode_context)][mode_index];
            rate += vector_rate + mode_rate + costs[reference as usize];
            let mut cost = rd_cost(frame.multiplier, rate, distortion);
            // Nothing is left if the prediction is perfect.
            let is_perfect = !frame.is_lossless() && !is_unsettled && errors[1] == 0 && self.is_chroma_equal(&progress);
            if is_perfect {
                cost = rd_cost(frame.multiplier, mode_rate + vector_rate, 0);
            }
            if is_unsettled && reference == LAST_FRAME && vector == Mv::ZERO && is_flat && errors[1] > 0 {
                cost <<= 2;
            }
            references[index].is_checked[mode_index] = true;
            if cost < best.cost || is_perfect {
                best = Best {
                    choice: Choice {
                        mode: self.mode,
                        inter: InterContext {
                            nearest: candidates.vectors[0],
                            mode_context: candidates.mode_context,
                        },
                        skip: is_perfect,
                        ..Choice::default()
                    },
                    cost,
                    skip,
                    is_settled: progress.is_settled,
                };
            }
            if is_perfect {
                break;
            }
            if best.is_settled && i > 0 && !frame.is_scene_change {
                best.choice.skip = true;
                break;
            }
        }
        if uses[0] {
            self.worker.last_sad = references[0].state.sad;
        }

        let penalty = self.intra_penalty();
        if best.cost == i64::MAX
            || is_flat
            || frame.is_scene_change
            || (!best.choice.skip
                && best.cost > rd_cost(frame.multiplier, penalty, 0)
                && size <= frame.features.largest_intra_size
                && !self.superblock.is_static)
        {
            if let Some(first) = first {
                self.restore_outside(first);
            }
            self.estimate_intra_modes(&mut best, costs[0] + penalty, is_unsettled);
        }
        self.finish_estimate(best)
    }

    /// The estimate of the intra modes also looks at the samples outside the frame. libvpx has the prediction of the
    /// first inter mode there.
    fn restore_outside(&mut self, first: ModeInfo) {
        let size = usize::from(self.block.size);
        if self.block.visible(0) != [NUM_4X4_WIDE[size], NUM_4X4_HIGH[size]].map(usize::from) {
            self.mode = first;
            self.predict_inter(0..1);
        }
    }

    fn estimate_intra_modes(&mut self, best: &mut Best, base_rate: i32, is_unsettled: bool) {
        let frame = self.frame;
        let size = self.block.size;
        let is_flat = self.source_variance == 0;
        let is_still = self.superblock.change == Some(SourceChange::None);
        let largest = MAX_TXSIZE[usize::from(size)];
        let [coded, skipped] = self.skip_costs();
        self.mode.reference = INTRA_FRAME;
        self.mode.filter = SWITCHABLE_FILTERS;
        self.mode.mv = Mv::ZERO;
        for (i, &(mode, threshold)) in INTRA_TRIALS.iter().enumerate() {
            if (is_flat && ((is_still && mode != DC_PRED) || mode == TM_PRED))
                || (mode == TM_PRED && size >= BLOCK_32X32)
                || mode > frame.features.last_intra_mode
            {
                continue;
            }
            let threshold = mode_threshold(threshold, size, frame.threshold_factor);
            let factor = self.tile.estimate_factors.0[usize::from(size)][0][i];
            if !is_unsettled && best.cost < (i64::from(threshold) * i64::from(factor)) >> 5 {
                continue;
            }
            for block in self.tx_blocks(0, largest) {
                self.predict_intra(&block, mode, frame.skips_encoding);
            }
            let model = self.model_luma(self.output(0));
            let tx_size = model.tx_size;
            self.mode.mode = mode;
            self.mode.uv_mode = mode;
            self.mode.tx_size = tx_size;
            let cost = if frame.features.trusts_model && size < BLOCK_32X32 {
                CoefCost {
                    rate: model.rate,
                    distortion: model.distortion,
                    is_empty: false,
                }
            } else {
                self.estimate_luma(tx_size, None)
            };
            let mut rate = if cost.is_empty { skipped } else { cost.rate + coded };
            let mut distortion = cost.distortion;
            for plane in 1..3 {
                if !self.superblock.uses_chroma[plane - 1] {
                    continue;
                }
                for block in self.tx_blocks(plane, self.mode.uv_tx_size()) {
                    self.predict_intra(&block, mode, frame.skips_encoding);
                    let samples = block.samples();
                    let (cost, _) = self.model_chroma(plane, [block.column, block.row], samples, samples);
                    rate += cost.rate;
                    distortion += cost.distortion;
                }
            }
            rate += frame.costs.mode[usize::from(mode)] + base_rate;
            let total = rd_cost(frame.multiplier, rate, distortion);
            if total < best.cost {
                *best = Best {
                    choice: Choice {
                        mode: self.mode,
                        ..Choice::default()
                    },
                    cost: total,
                    skip: if cost.is_empty { Skip::All } else { Skip::None },
                    is_settled: false,
                };
            }
        }
    }

    /// Learns from the best mode.
    fn finish_estimate(&mut self, best: Best) -> Choice {
        let Best { mut choice, skip, .. } = best;
        let mode = choice.mode;
        let best_index = if mode.is_inter() {
            usize::from(mode.mode - NEARESTMV)
        } else {
            INTRA_TRIALS
                .iter()
                .position(|&(intra, _)| intra == mode.mode)
                .expect("the list has all the modes")
        };
        let largest = self.frame.features.adaptive_threshold * 64;
        let factors = &mut self.tile.estimate_factors.0[usize::from(mode.size)][mode.reference as usize];
        for (i, factor) in factors.iter_mut().enumerate() {
            if i == best_index {
                *factor -= *factor >> 4;
            } else {
                *factor = (*factor + 1).min(largest);
            }
        }
        if mode.is_inter() && skip == Skip::All && !self.frame.is_lossless() {
            choice.zero_blocks = [u64::MAX; 4];
        }
        choice
    }
}
