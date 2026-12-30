//! Chooses the modes of the blocks of inter frames by their true rate and distortion (`vp9_rdopt.c`).

use std::ops::Range;

use super::bitstream::InterContext;
use super::block::{plane_block_size, EIGHTTAP, SWITCHABLE_FILTERS};
use super::cost::cost_bit;
use super::dsp::{differences, spread, View};
use super::inter::{Candidates, Limits};
use super::motion::Search;
use super::partition::samples_log2;
use super::quantize::dc_quant;
use super::rd::{model_from_variance, rd_cost, RdCost, NO_RATE};
use super::rdo::PlaneCost;
use super::speed::BLOCK_32X32;
use super::tile::{Choice, TileCoder};
use crate::codec::frame::Mv;
use crate::codec::tables::{
    BLOCK_16X16, BLOCK_64X64, BLOCK_8X8, DC_PRED, H_PRED, INTERP_EXTEND, INTRA_FRAME, LAST_FRAME, MAX_TXSIZE,
    NEARESTMV, NEARMV, NEWMV, NUM_4X4_HIGH, NUM_4X4_WIDE, NUM_8X8_HIGH, NUM_8X8_WIDE, TX_32X32, V_PRED, ZEROMV,
};

const GOLDEN: i8 = LAST_FRAME + 1;
const ALTERNATE: i8 = LAST_FRAME + 2;

/// A mode to try.
struct Trial {
    mode: u8,
    reference: i8,
    /// How good the best mode must be to skip this one.
    threshold: i32,
}

const fn trial(mode: u8, reference: i8, threshold: i32) -> Trial {
    Trial {
        mode,
        reference,
        threshold,
    }
}

/// Number of modes that a frame can use.
pub const TRIALS: usize = 15;

/// In the order of the search.
const MODES: [Trial; TRIALS] = [
    trial(NEARESTMV, LAST_FRAME, 300),
    trial(NEARESTMV, ALTERNATE, 300),
    trial(NEARESTMV, GOLDEN, 300),
    trial(DC_PRED, INTRA_FRAME, 1000),
    trial(NEWMV, LAST_FRAME, 1000),
    trial(NEWMV, ALTERNATE, 1000),
    trial(NEWMV, GOLDEN, 1000),
    trial(NEARMV, LAST_FRAME, 1000),
    trial(NEARMV, ALTERNATE, 1000),
    trial(NEARMV, GOLDEN, 1000),
    trial(ZEROMV, LAST_FRAME, 2000),
    trial(ZEROMV, GOLDEN, 2000),
    trial(ZEROMV, ALTERNATE, 2000),
    trial(H_PRED, INTRA_FRAME, 2000),
    trial(V_PRED, INTRA_FRAME, 2000),
];

/// The first modes are always tried. After them, only the best reference is.
const FIRST_MODES: usize = 7;

/// Thresholds of the modes, by the size of the block.
pub type ModeThresholds = [[i32; TRIALS]; 13];

/// How the thresholds change with the modes that the blocks choose, in units of 1/32.
#[derive(Clone, Debug)]
pub struct ThresholdFactors([[i32; TRIALS]; 13]);

impl Default for ThresholdFactors {
    fn default() -> Self {
        ThresholdFactors([[32; TRIALS]; 13])
    }
}

impl ThresholdFactors {
    /// Makes the best mode easier to try for blocks of about the same size, and the others harder.
    fn update(&mut self, size: u8, best: usize, largest: i32) {
        let size = usize::from(size);
        for factors in &mut self.0[size.saturating_sub(1)..=(size + 2).min(12)] {
            for (i, factor) in factors.iter_mut().enumerate() {
                if i == best {
                    *factor -= *factor >> 4;
                } else {
                    *factor = (*factor + 1).min(largest);
                }
            }
        }
    }
}

/// Scales the threshold of a mode for a block size. `factor` comes from the quantizer.
pub fn mode_threshold(threshold: i32, size: u8, factor: i32) -> i32 {
    const SIZE_FACTORS: [i32; 13] = [2, 3, 3, 4, 6, 6, 8, 12, 12, 16, 24, 24, 32];
    let factor = factor * SIZE_FACTORS[usize::from(size)];
    if threshold < i32::MAX / factor {
        threshold * factor / 4
    } else {
        i32::MAX
    }
}

/// The thresholds of a frame.
pub fn mode_thresholds(factor: i32) -> ModeThresholds {
    std::array::from_fn(|size| std::array::from_fn(|i| mode_threshold(MODES[i].threshold, size as u8, factor)))
}

/// What the search knows about a reference before it tries any mode.
#[derive(Clone, Copy, Debug, Default)]
pub struct ReferenceState {
    pub candidates: Candidates,
    /// Smallest sum of absolute differences of the known vectors.
    pub sad: i32,
    /// Where to start looking for a new vector.
    pub start: Mv,
    new_vector: Option<Mv>,
    /// Whether the other references are so much better that only new vectors are worth a try.
    is_poor: bool,
    /// The vectors that were tried, with their rates.
    tried: [Option<(Mv, i32)>; 4],
}

impl ReferenceState {
    /// Whether the same vector was already tried with a rate that is not larger. The rest of the cost is the same, so this
    /// one cannot be better.
    fn was_tried(&mut self, vector: Mv, rate: i32) -> bool {
        for tried in &mut self.tried {
            match *tried {
                Some((other, other_rate)) if other == vector && other_rate <= rate => return true,
                Some(_) => {}
                None => {
                    *tried = Some((vector, rate));
                    break;
                }
            }
        }
        false
    }

    fn vector(&self, mode: u8) -> Mv {
        match mode {
            NEARESTMV => self.candidates.vectors[0],
            NEARMV => self.candidates.vectors[1],
            NEWMV => self.new_vector.unwrap_or_default(),
            _ => Mv::ZERO,
        }
    }
}

/// Rate and distortion of a mode.
struct ModeCost {
    /// With everything but the coefficients and the flag of the empty blocks.
    rate: i32,
    coef_rate: i32,
    distortion: i64,
    /// Distortion without any coefficients.
    energy: i64,
    is_empty: bool,
}

/// Whether the filter changes the prediction of the luma or of the chroma.
fn has_fraction(vector: Mv) -> bool {
    (vector.row() | vector.col()) & 15 != 0
}

impl TileCoder<'_> {
    /// Limits of the vectors of the current block, in whole samples.
    pub fn search_limits(&self) -> Limits {
        let size = usize::from(self.block.size);
        let limit = |position: usize, blocks: u8, end: usize| {
            [
                -((position + usize::from(blocks)) as i32 * 8 + INTERP_EXTEND),
                (end - position) as i32 * 8 + INTERP_EXTEND,
            ]
        };
        Limits {
            rows: limit(self.block.row, NUM_8X8_HIGH[size], self.modes.rows),
            columns: limit(self.block.column, NUM_8X8_WIDE[size], self.modes.columns),
        }
    }

    /// Prepares a comparison of the block with a reference.
    pub fn search(&self, reference: i8, center: Mv) -> Search<'_> {
        let size = usize::from(self.block.size);
        let frame = self.frame;
        Search {
            source: self.source(0),
            reference: &frame.references[reference as usize - 1].planes[0],
            origin: [self.block.row * 8, self.block.column * 8],
            width: 4 * usize::from(NUM_4X4_WIDE[size]),
            height: 4 * usize::from(NUM_4X4_HIGH[size]),
            limits: self.search_limits(),
            costs: &frame.motion,
            center,
        }
    }

    /// Finds the vectors that are already known for a reference, and the best of them.
    pub fn look_around(&self, reference: i8, candidates: Candidates) -> ReferenceState {
        let search = self.search(reference, Mv::ZERO);
        let [nearest, near] = candidates.vectors;
        let features = &self.frame.features;
        let largest = if features.is_estimating && !features.uses_network_partition {
            BLOCK_32X32
        } else {
            BLOCK_64X64
        };
        let last = self.best_vectors[reference as usize - 1].filter(|_| self.block.size < largest);
        let known = [Some(nearest), Some(near).filter(|&near| near != nearest), last];
        let mut state = ReferenceState {
            candidates,
            sad: i32::MAX,
            start: nearest,
            ..ReferenceState::default()
        };
        let mut tried_zero = false;
        for vector in known.into_iter().flatten() {
            let whole = |component: i16| (i32::from(component) + 3 + i32::from(component >= 0)) >> 3;
            let position = [whole(vector.row()), whole(vector.col())];
            if position == [0, 0] && std::mem::replace(&mut tried_zero, true) {
                continue;
            }
            let sad = search.sad(position) as i32;
            if sad < state.sad {
                state.sad = sad;
                state.start = vector;
            }
        }
        state
    }

    /// Looks for a new vector, and gives its rate. Gives nothing if another reference is much better.
    fn find_vector(&mut self, reference: i8, states: &[ReferenceState; 3]) -> Option<(Mv, i32)> {
        let index = reference as usize - 1;
        let state = &states[index];
        if states.iter().any(|other| state.sad >> 3 > other.sad) {
            self.best_vectors[index] = None;
            return None;
        }
        let center = state.candidates.vectors[0];
        let mut search = self.search(reference, center);
        search.limit_distance();
        let position = search.search_hexagons([i32::from(state.start.row()) >> 3, i32::from(state.start.col()) >> 3]);
        search.limits = self.search_limits();
        let vector = search.refine(position.into(), self.frame.features.precision.rounds());
        self.best_vectors[index] = Some(vector);
        Some((vector, self.frame.motion.rate(vector, center)))
    }

    /// Costs of the references, starting with intra blocks.
    pub fn reference_costs(&self) -> [i32; 4] {
        let neighbors = &self.block.neighbors;
        let probs = self.frame.probs;
        let is_inter = probs.is_inter[neighbors.inter_context()];
        let is_golden = probs.single_ref[neighbors.last_context()][0];
        let is_alternate = probs.single_ref[neighbors.golden_context()][1];
        let inter = cost_bit(is_inter, true);
        let not_last = inter + cost_bit(is_golden, true);
        [
            cost_bit(is_inter, false),
            inter + cost_bit(is_golden, false),
            not_last + cost_bit(is_alternate, false),
            not_last + cost_bit(is_alternate, true),
        ]
        .map(|cost| cost as i32)
    }

    /// Whether a mode without any motion costs more than another one that does the same.
    fn is_redundant(&self, mode: u8, state: &ReferenceState) -> bool {
        if mode == NEWMV || state.vector(mode) != Mv::ZERO {
            return false;
        }
        let costs = &self.frame.inter_costs.mode[usize::from(state.candidates.mode_context)];
        let [nearest, near, zero] = [NEARESTMV, NEARMV, ZEROMV].map(|mode| costs[usize::from(mode - NEARESTMV)]);
        match mode {
            NEARMV => near > zero,
            NEARESTMV => nearest > zero,
            _ => {
                let vectors = state.candidates.vectors;
                (zero >= nearest && vectors[0] == Mv::ZERO) || (zero >= near && vectors[1] == Mv::ZERO)
            }
        }
    }

    /// Predicts the block, apart from the frame or not, and estimates the rate and the distortion of its residual.
    ///
    /// Stops when the cost reaches the limit. This often leaves out the chroma, which takes a third of the time. For small
    /// blocks, to start twice takes more time than it saves.
    fn model_prediction(&mut self, is_apart: bool, limit: i64) -> Option<(i32, i64)> {
        let (mut rate, mut distortion) = (0, 0);
        let first = if self.block.size < BLOCK_16X16 { 3 } else { 1 };
        for planes in [0..first, first..3] {
            if is_apart {
                self.predict_apart(planes.clone());
            } else {
                self.predict_inter(planes.clone());
            }
            let (planes_rate, planes_distortion) = self.model_cost(is_apart, planes);
            rate += planes_rate;
            distortion += planes_distortion;
            if rd_cost(self.frame.multiplier, rate, distortion) >= limit {
                return None;
            }
        }
        Some((rate, distortion))
    }

    /// Estimates the cost of the residual from a prediction, which can be apart.
    fn model_cost(&self, is_apart: bool, planes: Range<usize>) -> (i32, i64) {
        let step = self.frame.quantizer.steps()[1] as u32 >> 3;
        let (mut rate, mut distortion) = (0, 0);
        for plane in planes {
            let size = plane_block_size(self.block.size, plane);
            let index = usize::from(size);
            let output = if is_apart {
                View::new(&self.worker.scratch.prediction[plane], 64)
            } else {
                self.output(plane)
            };
            let (width, height) = (
                4 * usize::from(NUM_4X4_WIDE[index]),
                4 * usize::from(NUM_4X4_HIGH[index]),
            );
            let (squares, _) = differences(self.source(plane), output, width, height);
            let (plane_rate, plane_distortion) = model_from_variance(squares, samples_log2(size), step);
            rate += plane_rate;
            distortion += plane_distortion;
        }
        (rate, distortion << 4)
    }

    /// Chooses the filter of an inter block and predicts the block with it. Gives the rate of the filter, unless the
    /// estimated cost is much larger than the limit.
    fn pick_filter(&mut self, limit: i64) -> Option<i32> {
        const FLAT: u32 = 100;
        let multiplier = self.frame.multiplier;
        let costs = self.frame.costs.filter[self.block.neighbors.filter_context()];
        let is_too_much = |cost: i64| limit < i64::MAX && cost / 2 > limit;
        self.mode.filter = EIGHTTAP;
        // From this cost, it is too much whatever the rate of the filter.
        let largest = if limit < i64::MAX {
            limit.saturating_add(1).saturating_mul(2)
        } else {
            i64::MAX
        };
        let (rate, distortion) = self.model_prediction(false, largest)?;
        let model = rd_cost(multiplier, rate, distortion);
        if self.source_variance < FLAT {
            let cost = rd_cost(multiplier, rate + costs[0], distortion);
            return (!is_too_much(cost)).then_some(costs[0]);
        }
        let mut best = (0, model + rd_cost(multiplier, costs[0], 0));
        if is_too_much(best.1) {
            return None;
        }
        let mut is_apart = false;
        for filter in 1..SWITCHABLE_FILTERS {
            let filter_cost = rd_cost(multiplier, costs[usize::from(filter)], 0);
            if !has_fraction(self.mode.mv) {
                if model + filter_cost < best.1 {
                    best = (filter, model + filter_cost);
                }
                continue;
            }
            self.mode.filter = filter;
            if let Some((rate, distortion)) = self.model_prediction(!is_apart, best.1 - filter_cost) {
                best = (filter, rd_cost(multiplier, rate, distortion) + filter_cost);
                is_apart = !is_apart;
            }
        }
        self.mode.filter = best.0;
        let rate = costs[usize::from(best.0)];
        if is_too_much(best.1 + rd_cost(multiplier, rate, 0)) {
            return None;
        }
        if is_apart {
            self.accept_prediction(0..3);
        }
        Some(rate)
    }

    /// Cost of an inter mode without its reference, unless it is more than `limit`.
    fn inter_cost(&mut self, states: &mut [ReferenceState; 3], limit: i64) -> Option<ModeCost> {
        let multiplier = self.frame.multiplier;
        let (mode, reference) = (self.mode.mode, self.mode.reference);
        let index = reference as usize - 1;
        let mut rate = 0;
        let mut is_cheaper = false;
        let mut vector = states[index].vector(mode);
        if mode == NEWMV {
            let (new, vector_rate) = self.find_vector(reference, states)?;
            vector = new;
            states[index].new_vector = Some(new);
            is_cheaper = new != Mv::ZERO && states[index].candidates.vectors == [Mv::ZERO; 2];
            rate = if is_cheaper {
                (vector_rate / 8).max(1)
            } else {
                vector_rate
            };
        } else {
            vector = self.clamp_vector(vector);
        }
        if !self
            .search_limits()
            .contains([i32::from(vector.row()) >> 3, i32::from(vector.col()) >> 3])
        {
            return None;
        }
        self.mode.mv = vector;
        let costs = &self.frame.inter_costs.mode[usize::from(states[index].candidates.mode_context)];
        let mode_cost = costs[usize::from(mode - NEARESTMV)];
        rate += if is_cheaper { mode_cost.min(costs[0]) } else { mode_cost };
        if rd_cost(multiplier, rate, 0) > limit && mode != NEARESTMV {
            return None;
        }
        if states[index].was_tried(vector, rate) {
            return None;
        }
        rate += self.pick_filter(limit)?;

        let luma = self.luma_cost(limit);
        if luma.rate == NO_RATE {
            return None;
        }
        let cost = rd_cost(multiplier, rate + luma.rate, luma.distortion).min(rd_cost(multiplier, 0, luma.energy));
        let limit = limit.wrapping_sub(cost);
        if limit < 0 {
            return None;
        }
        let chroma = self.chroma_cost(limit)?;
        Some(ModeCost {
            rate,
            coef_rate: luma.rate + chroma.rate,
            distortion: luma.distortion + chroma.distortion,
            energy: luma.energy + chroma.energy,
            is_empty: luma.is_empty && chroma.is_empty,
        })
    }

    /// What makes intra blocks less likely in an inter frame.
    pub fn intra_penalty(&self) -> i32 {
        let shift = match self.block.size {
            size if size <= BLOCK_8X8 => 4,
            size if size <= BLOCK_16X16 => 2,
            _ => 0,
        };
        (20 * dc_quant(self.frame.qindex)) >> shift
    }

    /// Variance of the samples of the source.
    pub fn sample_variance(&self) -> u32 {
        let (width, height) = self.dimensions(0);
        let shift = samples_log2(self.block.size);
        (spread(self.source(0), width, height) + (1 << (shift - 1))) >> shift
    }

    /// Cost of an intra mode without its reference. `chroma` keeps the costs of the chroma, by the transform size.
    fn intra_cost(&mut self, chroma: &mut [Option<(PlaneCost, i32)>; 4], limit: i64) -> Option<ModeCost> {
        let mode = self.mode.mode;
        let luma = self.luma_cost(limit);
        if luma.rate == NO_RATE {
            return None;
        }
        let tx_size = usize::from(self.mode.uv_tx_size());
        let (chroma, chroma_mode_rate) = match chroma[tx_size] {
            Some(chroma) => chroma,
            None => {
                let rate = self.frame.costs.uv_mode[0][usize::from(mode)][usize::from(DC_PRED)];
                *chroma[tx_size].insert((self.intra_chroma_cost(), rate))
            }
        };
        let mut rate = self.frame.costs.mode[usize::from(mode)] + chroma_mode_rate;
        if mode != DC_PRED {
            rate += self.intra_penalty();
        }
        Some(ModeCost {
            rate,
            coef_rate: luma.rate + chroma.rate,
            distortion: luma.distortion + chroma.distortion,
            energy: i64::MAX,
            is_empty: luma.is_empty && chroma.is_empty,
        })
    }

    /// Chooses the mode of a block of an inter frame.
    pub fn pick_inter_mode(&mut self) -> (RdCost, Choice) {
        let size = self.block.size;
        let index = usize::from(size);
        let frame = self.frame;
        let multiplier = frame.multiplier;
        self.source_variance = self.sample_variance();
        let mut states = [ReferenceState {
            sad: i32::MAX,
            ..ReferenceState::default()
        }; 3];
        for (i, state) in states.iter_mut().enumerate() {
            if frame.uses[i] {
                let reference = i as i8 + 1;
                *state = self.look_around(reference, self.candidates(reference));
            }
        }
        let sads = states.map(|state| state.sad);
        for state in &mut states {
            state.is_poor = sads.iter().any(|&sad| state.sad >> 2 > sad);
        }
        let reference_costs = self.reference_costs();
        let skip_prob = frame.probs.skip[self.block.neighbors.skip_context()];
        let (coded, skipped) = (cost_bit(skip_prob, false) as i32, cost_bit(skip_prob, true) as i32);
        let mut chroma = [None; 4];
        let mut only_reference = None;
        let mut best_cost = RdCost::MAX;
        let mut best_mode = 0;
        let mut best = Choice::default();

        for (i, trial) in MODES.iter().enumerate() {
            let Trial { mode, reference, .. } = *trial;
            let is_inter = reference > INTRA_FRAME;
            if i == FIRST_MODES && best_cost.rate != NO_RATE && best.mode.is_inter() {
                only_reference = Some(best.mode.reference);
            }
            if only_reference.is_some_and(|only| only != reference) {
                continue;
            }
            if is_inter {
                let state = &states[reference as usize - 1];
                if !frame.uses[reference as usize - 1] || (state.is_poor && mode != NEWMV) {
                    continue;
                }
            } else if size > frame.features.largest_intra_size || (mode != DC_PRED && MAX_TXSIZE[index] == TX_32X32) {
                continue;
            }
            if i >= FIRST_MODES {
                let factor = i64::from(self.tile.threshold_factors.0[index][i]);
                if best_cost.cost < (i64::from(frame.mode_thresholds[index][i]) * factor) >> 5 {
                    continue;
                }
            }
            if is_inter && self.is_redundant(mode, &states[reference as usize - 1]) {
                continue;
            }
            self.mode.mode = mode;
            self.mode.uv_mode = DC_PRED;
            self.mode.reference = reference;
            self.mode.filter = EIGHTTAP;
            self.mode.mv = Mv::ZERO;
            let cost = if is_inter {
                self.inter_cost(&mut states, best_cost.cost)
            } else {
                self.intra_cost(&mut chroma, best_cost.cost)
            };
            let Some(cost) = cost else {
                continue;
            };
            let mut total = RdCost {
                rate: cost.rate + reference_costs[reference as usize],
                distortion: cost.distortion,
                cost: 0,
            };
            let mut skip = cost.is_empty;
            if !skip && is_inter && !frame.is_lossless() {
                skip = rd_cost(multiplier, cost.coef_rate + coded, cost.distortion)
                    >= rd_cost(multiplier, skipped, cost.energy);
                if skip {
                    total.distortion = cost.energy;
                }
            }
            total.rate += if skip { skipped } else { cost.coef_rate + coded };
            total.update(multiplier);
            if total.cost < best_cost.cost {
                best_cost = total;
                best_mode = i;
                if !is_inter {
                    self.mode.filter = SWITCHABLE_FILTERS;
                }
                best.mode = self.mode;
                best.skip = skip;
                best.zero_blocks = self.zero_blocks[usize::from(self.mode.tx_size)];
            }
        }
        if best_cost.rate == NO_RATE {
            return (RdCost::MAX, best);
        }
        if best.mode.is_inter() {
            let state = &states[best.mode.reference as usize - 1];
            if best.mode.mode == NEWMV {
                let vector = best.mode.mv;
                if let Some(&mode) = [NEARESTMV, NEARMV, ZEROMV]
                    .iter()
                    .find(|&&mode| state.vector(mode) == vector)
                {
                    best.mode.mode = mode;
                }
            }
            best.inter = InterContext {
                nearest: state.candidates.vectors[0],
                mode_context: state.candidates.mode_context,
            };
        }
        let largest = frame.features.adaptive_threshold * 64;
        self.tile.threshold_factors.update(size, best_mode, largest);
        (best_cost, best)
    }
}
