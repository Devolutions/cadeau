//! Choice of the prediction of the macroblocks.

use wide::{i16x8, i32x4};

use crate::common::frame::FrameBuffer;
use crate::common::intra::Neighborhood;
use crate::common::memory::filled;
use crate::common::modes::{BlockMode, MbEdges, MbMode, ModeGrid, ModeInfo, Mv, NearMvs, RefFrame};
use crate::common::predict::{self, MbPosition};
use crate::common::rows::{load_row, widen};
use crate::common::tables::{
    DC_QUANT, DEFAULT_BLOCK_MODE_PROBS, DEFAULT_Y_MODE_PROBS, KEY_FRAME_BLOCK_MODE_PROBS, KEY_FRAME_Y_MODE_PROBS,
};
use crate::encoder::bitstream::{mv_mode_probs, RefFrameProbs, Y_MODES};
use crate::encoder::bool_encoder::{cost, symbol_cost};
use crate::encoder::distortion::{
    block_sse, distortion, flat_distortion, sad, sads, Distortion, LazyWideMb, Reference,
};
use crate::encoder::macroblock::encode_block;
use crate::encoder::motion_search::{FullMv, MotionSearch, MvBounds, SAD_PER_BIT};
use crate::encoder::motion_vectors::MvCosts;
use crate::encoder::quantizer::Quantizer;
use crate::encoder::source::SourceMb;
use crate::encoder::speed::{SpeedFeatures, SubPixelSearch};
use crate::encoder::trees;

/// Which modes can be chosen. Large and detailed frames may need less space for them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AllowedModes {
    All,
    /// No macroblock has modes for its 4x4 blocks, which take the most space.
    WholeMacroblocks,
    /// The mode that takes the least space: no motion, or [`MbMode::Dc`] without a reference frame.
    Cheapest,
}

/// A mode to try.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ModeSlot {
    pub(crate) mode: MbMode,
    /// 0 for intra modes, or the position of the reference frame among the enabled ones.
    pub(crate) ref_slot: usize,
}

pub(crate) const MODE_COUNT: usize = 17;

/// The modes in the order in which they are tried.
pub(crate) const MODES: [ModeSlot; MODE_COUNT] = {
    const fn slot(mode: MbMode, ref_slot: usize) -> ModeSlot {
        ModeSlot { mode, ref_slot }
    }
    [
        slot(MbMode::ZeroMv, 1),
        slot(MbMode::Dc, 0),
        slot(MbMode::NearestMv, 1),
        slot(MbMode::NearMv, 1),
        slot(MbMode::ZeroMv, 2),
        slot(MbMode::NearestMv, 2),
        slot(MbMode::ZeroMv, 3),
        slot(MbMode::NearestMv, 3),
        slot(MbMode::NearMv, 2),
        slot(MbMode::NearMv, 3),
        slot(MbMode::Vertical, 0),
        slot(MbMode::Horizontal, 0),
        slot(MbMode::TrueMotion, 0),
        slot(MbMode::NewMv, 1),
        slot(MbMode::NewMv, 2),
        slot(MbMode::NewMv, 3),
        slot(MbMode::Blocks, 0),
    ]
};

/// The modes that are tried for 4x4 blocks.
const BLOCK_MODES: [BlockMode; 4] = [
    BlockMode::Dc,
    BlockMode::TrueMotion,
    BlockMode::Vertical,
    BlockMode::Horizontal,
];

/// Costs of the intra modes, in 1/256 of a bit.
pub(crate) struct ModeCosts {
    /// In the order of [`Y_MODES`], for inter frames then key frames.
    y: [[i32; 5]; 2],
    /// In the order of [`BLOCK_MODES`], for inter frames.
    block: [i32; 4],
    /// For key frames, by modes of the blocks above and on the left.
    key_frame_block: Box<[[[i32; 4]; 10]; 10]>,
}

impl ModeCosts {
    pub(crate) fn new() -> Self {
        Self {
            y: [
                Y_MODES.map(|mode| symbol_cost(trees::y_mode(mode), &DEFAULT_Y_MODE_PROBS)),
                Y_MODES.map(|mode| symbol_cost(trees::key_frame_y_mode(mode), &KEY_FRAME_Y_MODE_PROBS)),
            ],
            block: BLOCK_MODES.map(|mode| symbol_cost(trees::block_mode(mode), &DEFAULT_BLOCK_MODE_PROBS)),
            key_frame_block: Box::new(
                KEY_FRAME_BLOCK_MODE_PROBS.map(|probs| {
                    probs.map(|probs| BLOCK_MODES.map(|mode| symbol_cost(trees::block_mode(mode), &probs)))
                }),
            ),
        }
    }
}

/// Weights of the size and of the differences.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RateDistortion {
    rate_weight: i32,
    distortion_weight: i32,
    error_per_bit: i32,
    sad_per_bit: i32,
    /// Factor of the thresholds.
    threshold_scale: i32,
}

impl RateDistortion {
    /// `over_quant` is how much the rate control would like to go over the highest quantizer.
    pub(crate) fn new(q_index: i32, over_quant: i32) -> Self {
        let step = i32::from(DC_QUANT[q_index as usize]);
        let mut capped_step = f64::from(step.min(160));
        if over_quant > 0 {
            capped_step = f64::from((capped_step * (1.0 + 0.001_562_5 * f64::from(over_quant))) as i32);
        }
        let rate_weight = (2.8 * (capped_step * capped_step)) as i32;
        let is_large = rate_weight > 1000;
        Self {
            rate_weight: if is_large { rate_weight / 100 } else { rate_weight },
            distortion_weight: if is_large { 1 } else { 100 },
            error_per_bit: (rate_weight / 110).max(1),
            sad_per_bit: SAD_PER_BIT[q_index as usize],
            threshold_scale: power_5_4(step as u64).max(8),
        }
    }

    fn cost(&self, rate: i32, distortion: i32) -> i32 {
        ((128 + rate.wrapping_mul(self.rate_weight)) >> 8).wrapping_add(distortion.wrapping_mul(self.distortion_weight))
    }

    /// Cost without any distortion. If this is not better than another mode, the distortion does not matter.
    #[inline]
    fn min_cost(&self, rate: i32) -> i32 {
        self.cost(rate, 0)
    }

    fn scale_threshold(&self, threshold: i32) -> i32 {
        if self.distortion_weight == 1 {
            threshold * self.threshold_scale / 100
        } else {
            threshold * self.threshold_scale
        }
    }
}

/// The value to the power of 1.25, rounded down.
fn power_5_4(value: u64) -> i32 {
    let target = value.pow(5);
    (0u64..)
        .take_while(|root| root.pow(4) <= target)
        .last()
        .map_or(0, |root| root as i32)
}

/// Errors under which the modes are not tried. They adapt to which modes are useful.
#[derive(Clone)]
#[cfg_attr(test, derive(Debug, PartialEq))]
pub(crate) struct ModeThresholds {
    /// For the current frame. `None` never tries the mode.
    baselines: [Option<i32>; MODE_COUNT],
    current: [i32; MODE_COUNT],
    /// In 1/128. They are kept between frames.
    multipliers: [i32; MODE_COUNT],
    /// Number of times each mode was tried in the frame.
    hits: [u32; MODE_COUNT],
    tested_mbs: u32,
}

impl ModeThresholds {
    const MIN_MULTIPLIER: i32 = 32;
    const MAX_MULTIPLIER: i32 = 512;

    pub(crate) fn new() -> Self {
        Self {
            baselines: [None; MODE_COUNT],
            current: [i32::MAX; MODE_COUNT],
            multipliers: [128; MODE_COUNT],
            hits: [0; MODE_COUNT],
            tested_mbs: 0,
        }
    }

    /// Forgets which modes were useful.
    pub(crate) fn reset(&mut self) {
        self.multipliers = [128; MODE_COUNT];
    }

    pub(crate) fn start_frame(&mut self, features: &SpeedFeatures, weights: &RateDistortion) {
        self.baselines = features
            .thresholds
            .map(|threshold| threshold.map(|threshold| weights.scale_threshold(threshold)));
        self.current = self.baselines.map(|baseline| baseline.unwrap_or(i32::MAX));
        self.hits = [0; MODE_COUNT];
        self.tested_mbs = 0;
    }

    fn set_multiplier(&mut self, mode: usize, multiplier: i32) {
        self.multipliers[mode] = multiplier;
        if let Some(baseline) = self.baselines[mode] {
            self.current[mode] = (baseline >> 7) * multiplier;
        }
    }

    /// Tries a mode less often.
    fn raise(&mut self, mode: usize) {
        self.set_multiplier(mode, (self.multipliers[mode] + 4).min(Self::MAX_MULTIPLIER));
    }

    /// Tries a mode more often.
    fn lower(&mut self, mode: usize, step: i32) {
        self.set_multiplier(mode, (self.multipliers[mode] - step).max(Self::MIN_MULTIPLIER));
    }

    /// Whether a mode was already tried often enough.
    fn is_left_out(&self, mode: usize, period: u32, tested_mbs: u32) -> bool {
        period > 1 && self.hits[mode] > 0 && tested_mbs <= period * self.hits[mode]
    }

    /// Tries the chosen mode of a macroblock more often.
    fn end_macroblock(&mut self, best: usize) {
        if matches!(self.baselines[best], Some(baseline) if baseline > 0 && baseline < i32::MAX >> 2) {
            self.lower(best, self.multipliers[best] >> 3);
        }
    }

    /// Guesses the thresholds after `mbs` macroblocks of the frame, from these ones.
    pub(crate) fn guess_after(&mut self, mbs: u32) {
        let tested_mbs = u64::from(self.tested_mbs.max(1));
        for hits in &mut self.hits {
            *hits = (u64::from(*hits) * u64::from(mbs) / tested_mbs) as u32;
        }
        self.tested_mbs = mbs;
    }
}

/// The tests of the thresholds for a macroblock, to know later whether other thresholds give the same choice.
///
/// Except `costs`, the fields have a bit for each one of [`MODES`].
#[derive(Debug, Clone, Default)]
pub(crate) struct Trace {
    /// The modes whose threshold was compared with the best cost.
    tested: u32,
    /// The best cost when the threshold of each mode was compared.
    costs: [i32; MODE_COUNT],
    /// The modes whose threshold was high enough...
    passed: u32,
    /// ... but that were left out because of their period.
    left_out: u32,
    raised: u32,
    lowered: u32,
    /// The chosen mode.
    best: usize,
}

impl Trace {
    /// `best_cost` is the one before the first mode.
    fn new(allowed_modes: AllowedModes, slot_count: usize, best_cost: i32) -> Self {
        let is_tested = |slot: &ModeSlot| {
            slot.ref_slot < slot_count && (allowed_modes == AllowedModes::All || slot.mode != MbMode::Blocks)
        };
        let bits = MODES
            .iter()
            .enumerate()
            .map(|(i, slot)| u32::from(is_tested(slot)) << i);
        Self {
            tested: bits.fold(0, |mask, bit| mask | bit),
            costs: [best_cost; MODE_COUNT],
            ..Self::default()
        }
    }

    /// Updates the thresholds in the same way as the choice of the mode did with other ones.
    ///
    /// Returns `false`, without any change, if the mode has to be chosen again: some tests have another result.
    pub(crate) fn replay(&self, thresholds: &mut ModeThresholds, features: &SpeedFeatures) -> bool {
        let modes = |bits: u32| (0..MODE_COUNT).filter(move |mode| bits >> mode & 1 == 1);
        let mut passed = 0;
        for (mode, (cost, threshold)) in self.costs.iter().zip(&thresholds.current).enumerate() {
            passed |= u32::from(cost > threshold) << mode;
        }
        let tested_mbs = thresholds.tested_mbs + 1;
        let is_left_out = |mode: usize| thresholds.is_left_out(mode, features.periods[mode], tested_mbs);
        if passed & self.tested != self.passed
            || modes(self.passed).any(|mode| is_left_out(mode) != (self.left_out >> mode & 1 == 1))
        {
            return false;
        }
        thresholds.tested_mbs = tested_mbs;
        for mode in modes(self.passed & !self.left_out) {
            thresholds.hits[mode] += 1;
        }
        for mode in modes(self.raised) {
            thresholds.raise(mode);
        }
        for mode in modes(self.lowered) {
            thresholds.lower(mode, 2);
        }
        thresholds.end_macroblock(self.best);
        true
    }
}

/// Vectors of the last frame, surrounded by intra macroblocks.
pub(crate) struct LastFrameMvs {
    mvs: Vec<(RefFrame, Mv)>,
    stride: usize,
}

impl LastFrameMvs {
    /// Returns `None` if there is not enough memory.
    pub(crate) fn new(mb_cols: usize, mb_rows: usize) -> Option<Self> {
        let stride = mb_cols + 2;
        let mvs = filled((RefFrame::Intra, Mv::ZERO), stride * (mb_rows + 2))?;
        Some(Self { mvs, stride })
    }

    pub(crate) fn update(&mut self, modes: &ModeGrid, mb_rows: usize) {
        for (mb_row, mvs) in self.mvs.chunks_exact_mut(self.stride).skip(1).take(mb_rows).enumerate() {
            for (mv, info) in mvs[1..].iter_mut().zip(modes.row(mb_row)) {
                *mv = (info.ref_frame, info.mv);
            }
        }
    }

    /// Vectors at the position of a macroblock, then above, on the left, on the right and below.
    fn around(&self, MbPosition { row, col }: MbPosition) -> [(RefFrame, Mv); 5] {
        let center = (row + 1) * self.stride + col + 1;
        [
            center,
            center - self.stride,
            center - 1,
            center + 1,
            center + self.stride,
        ]
        .map(|index| self.mvs[index])
    }
}

/// What the choice of the modes needs, and that does not change during a frame.
pub(crate) struct FrameSettings<'a> {
    pub(crate) mb_rows: usize,
    pub(crate) mb_cols: usize,
    /// The reference frames that can be used, in the order of [`RefFrame`]. The first one is never present.
    pub(crate) references: [Option<&'a FrameBuffer>; 4],
    /// The last frame, even if it cannot be used as a reference.
    pub(crate) last_frame: &'a FrameBuffer,
    /// Vectors of the last frame, if it was not a key frame.
    pub(crate) last_mvs: Option<&'a LastFrameMvs>,
    pub(crate) features: &'a SpeedFeatures,
    pub(crate) allowed_modes: AllowedModes,
    pub(crate) weights: RateDistortion,
    pub(crate) mode_costs: &'a ModeCosts,
    pub(crate) mv_costs: &'a MvCosts,
    pub(crate) ref_frame_costs: [i32; 4],
    pub(crate) is_screen: bool,
    pub(crate) static_threshold: u32,
    /// Whether no other reference frame is more recent than the last one.
    pub(crate) is_last_frame_closest: bool,
    /// How many macroblocks of the last frame did not move, in percents.
    pub(crate) static_percents: usize,
}

/// What the choice of the modes knows about a macroblock.
pub(crate) struct MbInput<'a> {
    pub(crate) position: MbPosition,
    pub(crate) src: &'a SourceMb,
    pub(crate) quantizer: &'a Quantizer,
    pub(crate) is_skin: bool,
    /// Whether to look for artifacts that stay in static areas.
    pub(crate) is_static: bool,
}

/// The chosen prediction of an inter frame macroblock.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Decision {
    pub(crate) mode: MbMode,
    pub(crate) uv_mode: MbMode,
    pub(crate) ref_frame: RefFrame,
    pub(crate) mv: Mv,
    pub(crate) block_modes: [BlockMode; 16],
    pub(crate) rate: i32,
    pub(crate) distortion: i32,
    /// Whether the prediction is good enough without any residual.
    pub(crate) has_no_residual: bool,
    /// Prediction of the vector.
    pub(crate) best_mv: Mv,
    /// Whether a static macroblock has an artifact that the source does not have.
    pub(crate) has_dot_artifact: bool,
}

/// Costs of the reference frames, in 1/256 of a bit.
pub(crate) fn ref_frame_costs(probs: RefFrameProbs) -> [i32; 4] {
    let inter = cost(true, probs.intra);
    let not_last = inter + cost(true, probs.last);
    [
        cost(false, probs.intra),
        inter + cost(false, probs.last),
        not_last + cost(false, probs.golden),
        not_last + cost(true, probs.golden),
    ]
}

/// Chooses the mode of a macroblock of an inter frame. Leaves intermediate results in the area of the macroblock.
///
/// The content of `wide_src` does not matter. It is an argument because clearing it for each macroblock takes time.
/// Without `HAS_TRACE`, `trace` is ignored. This is a constant because its tests would slow down the encoder with one thread.
pub(crate) fn choose_inter_frame_mode<const HAS_TRACE: bool>(
    settings: &FrameSettings<'_>,
    input: &MbInput<'_>,
    modes: &ModeGrid,
    frame: &mut FrameBuffer,
    thresholds: &mut ModeThresholds,
    trace: Option<&mut Trace>,
    wide_src: &mut LazyWideMb,
) -> Decision {
    let mut trace = trace.filter(|_| HAS_TRACE);
    let MbPosition { row, col } = input.position;
    let index = modes.index(row, col);
    let src = input.src;
    let weights = &settings.weights;
    let features = settings.features;

    // The enabled reference frames.
    let mut slots = [RefFrame::Intra; 4];
    let mut slot_count = 1;
    for ref_frame in [RefFrame::Last, RefFrame::Golden, RefFrame::AltRef] {
        if settings.references[ref_frame as usize].is_some() {
            slots[slot_count] = ref_frame;
            slot_count += 1;
        }
    }

    let has_dot_artifact = input.is_static
        && settings.references[RefFrame::Last as usize].is_some_and(|last| has_dot_artifact(src, last, input.position));
    let edges = MbEdges::new(row, col, settings.mb_rows, settings.mb_cols);
    let near = NearMvs::find(modes.neighbors(index), slots[1], &[false; 4]);
    let [nearest_mv, near_mv, best_mv] = [near.nearest, near.near, near.best].map(|mv| edges.clamp(mv));
    let mv_mode_probs = mv_mode_probs(&near.counts);
    let bounds = MvBounds::new(row, col, settings.mb_rows, settings.mb_cols);

    let static_percents = if input.is_skin {
        100
    } else if has_dot_artifact {
        150
    } else if features.speed < 12 && settings.static_percents > 40 {
        static_bias(modes, index, input.position)
    } else {
        100
    };

    let mut decision = Decision {
        mode: MbMode::Dc,
        uv_mode: MbMode::Dc,
        ref_frame: RefFrame::Intra,
        mv: Mv::ZERO,
        block_modes: [BlockMode::Dc; 16],
        rate: 0,
        distortion: 0,
        has_no_residual: false,
        best_mv,
        has_dot_artifact,
    };
    let mut best_cost = i32::MAX;
    let mut best_sse = u32::MAX;
    let mut best_index = 0;
    let mut mv_candidates = None;
    let mut intra_neighbors = None;
    wide_src.clear();

    thresholds.tested_mbs += 1;
    if let Some(trace) = &mut trace {
        **trace = Trace::new(settings.allowed_modes, slot_count, best_cost);
    }
    for (mode_index, &ModeSlot { mode, ref_slot }) in MODES.iter().enumerate() {
        let is_forced = match settings.allowed_modes {
            AllowedModes::All => false,
            AllowedModes::WholeMacroblocks if mode == MbMode::Blocks => continue,
            AllowedModes::WholeMacroblocks => false,
            // The first two modes are the one without motion and `Dc`.
            AllowedModes::Cheapest if mode_index == usize::from(slot_count == 1) => true,
            AllowedModes::Cheapest => continue,
        };
        let bit = 1u32 << mode_index;
        // Most modes end here, so that this does not fill the trace.
        if (best_cost <= thresholds.current[mode_index] && !is_forced) || ref_slot >= slot_count {
            continue;
        }
        let period = if is_forced { 0 } else { features.periods[mode_index] };
        let is_left_out = thresholds.is_left_out(mode_index, period, thresholds.tested_mbs);
        if let Some(trace) = &mut trace {
            trace.passed |= bit;
            trace.left_out |= if is_left_out { bit } else { 0 };
            // Unless the mode becomes the best one.
            trace.raised |= bit;
        }
        if is_left_out {
            thresholds.raise(mode_index);
            continue;
        }
        thresholds.hits[mode_index] += 1;

        let ref_frame = slots[ref_slot];
        let mut rate = settings.ref_frame_costs[ref_frame as usize];
        let mut mv = Mv::ZERO;
        let result;
        let mut total_cost;
        let mut has_no_residual = false;
        let mut block_modes = decision.block_modes;
        if let Some(reference_frame) = settings.references[ref_frame as usize] {
            let luma = &reference_frame.planes[0];
            let reference = Reference {
                data: &luma.data,
                stride: luma.stride,
                position: luma.at(col * 16, row * 16),
            };
            let mut searched = None;
            match mode {
                MbMode::NearestMv => mv = nearest_mv,
                MbMode::NearMv => mv = near_mv,
                MbMode::NewMv => {
                    let predicted = features.predicts_mvs.then(|| {
                        mv_candidates
                            .get_or_insert_with(|| MvCandidates::new(settings, input.position, modes))
                            .predict(settings, input, frame, ref_frame)
                    });
                    let search = MotionSearch {
                        src: &src.y,
                        wide_src: wide_src.get(&src.y),
                        reference,
                        bounds,
                        best: best_mv,
                        sad_per_bit: weights.sad_per_bit,
                        error_per_bit: weights.error_per_bit,
                        costs: settings.mv_costs,
                    };
                    let (new_mv, distortion) = search_mv(&search, features, predicted, &edges);
                    mv = new_mv;
                    searched = distortion;
                    rate += settings.mv_costs.approximate(mv, best_mv);
                }
                _ => {}
            }
            if (mode != MbMode::ZeroMv && mv.is_zero()) || !bounds.contains(FullMv::from_mv(mv)) {
                if let Some(trace) = &mut trace {
                    trace.raised &= !bit;
                }
                continue;
            }
            rate += symbol_cost(trees::mv_mode(mode), &mv_mode_probs);
            if mode != MbMode::ZeroMv && settings.static_threshold == 0 && weights.min_cost(rate) >= best_cost {
                thresholds.raise(mode_index);
                continue;
            }
            result = match searched {
                Some(distortion) => distortion,
                // Often, no other vector is tried.
                None if mv.is_zero() => distortion(&src.y, reference.at(0, 0), reference.stride),
                None => reference.distortion(wide_src.get(&src.y), mv),
            };
            total_cost = weights.cost(rate, result.variance as i32);
            if !settings.is_screen
                && mode == MbMode::ZeroMv
                && ref_frame == RefFrame::Last
                && settings.is_last_frame_closest
            {
                total_cost = (i64::from(total_cost) * static_percents / 100) as i32;
            }

            let y_step = input.quantizer.y1_ac_step();
            // Without a threshold, the chroma does not matter.
            if settings.static_threshold > 0 && result.sse < ((y_step * y_step) >> 4).max(settings.static_threshold) {
                let sse: u32 = reference_frame.planes[1..]
                    .iter()
                    .zip(&src.uv)
                    .map(|(plane, src)| {
                        let reference = Reference {
                            data: &plane.data,
                            stride: plane.stride,
                            position: plane.at(col * 8, row * 8),
                        };
                        reference.chroma_sse(src, mv)
                    })
                    .sum();
                has_no_residual = sse * 2 < settings.static_threshold;
            }
        } else if mode == MbMode::Blocks {
            let costs = |_: usize, _: &[BlockMode; 16]| settings.mode_costs.block;
            let Some(blocks) = choose_block_modes(input, frame, weights, best_sse as i32, costs) else {
                thresholds.raise(mode_index);
                continue;
            };
            rate += blocks.rate + settings.mode_costs.y[0][4];
            block_modes = blocks.modes;
            result = distortion(&src.y, &blocks.prediction, 16);
            total_cost = weights.cost(rate, result.variance as i32);
        } else {
            rate += settings.mode_costs.y[0][mode as usize];
            if weights.min_cost(rate) >= best_cost {
                thresholds.raise(mode_index);
                continue;
            }
            let neighbors = intra_neighbors.get_or_insert_with(|| read_luma_neighbors(frame, input.position));
            result = if mode == MbMode::Dc {
                // This is the only mode that is often tried.
                flat_distortion(&src.y, neighbors.average())
            } else {
                let mut prediction = [0; 256];
                neighbors.predict(mode, &mut prediction, 16);
                distortion(&src.y, &prediction, 16)
            };
            total_cost = weights.cost(rate, result.variance as i32);
        }

        if total_cost < best_cost || has_no_residual {
            best_cost = total_cost;
            best_sse = result.sse;
            best_index = mode_index;
            decision = Decision {
                mode,
                ref_frame,
                mv,
                block_modes,
                rate,
                distortion: result.variance as i32,
                has_no_residual,
                ..decision
            };
            thresholds.lower(mode_index, 2);
            if let Some(trace) = &mut trace {
                trace.raised &= !bit;
                trace.lowered |= bit;
                trace.costs[mode_index + 1..].fill(best_cost);
            }
        } else {
            thresholds.raise(mode_index);
        }
        if has_no_residual {
            if let Some(trace) = &mut trace {
                // The next modes are not tested.
                trace.tested &= (bit << 1) - 1;
            }
            break;
        }
    }

    thresholds.end_macroblock(best_index);
    if let Some(trace) = &mut trace {
        trace.best = best_index;
    }
    if decision.ref_frame == RefFrame::Intra && settings.allowed_modes != AllowedModes::Cheapest {
        decision.uv_mode = choose_chroma_mode(src, frame, input.position);
    }
    decision
}

/// Finds a new vector. Also returns the differences that it gives, if they were computed.
fn search_mv(
    search: &MotionSearch<'_>,
    features: &SpeedFeatures,
    predicted: Option<(Mv, usize)>,
    edges: &MbEdges,
) -> (Mv, Option<Distortion>) {
    // The first steps are not useful when the start is good.
    let speed_steps = match features.speed {
        ..=5 => 1,
        6 | 7 => 2,
        _ => 3,
    };
    let (start, first_step) = match predicted {
        Some((start, good_steps)) => (edges.clamp(start), good_steps.max(1) + speed_steps),
        None => (search.best, 1 + speed_steps),
    };
    let start = FullMv::from_mv(start);
    let found = if features.has_diamond_search {
        search.diamonds(start, first_step)
    } else {
        let mv = search.hexagon(start).to_mv();
        if features.sub_pixel == SubPixelSearch::None {
            return (edges.clamp(mv), None);
        }
        search.matched(mv)
    };
    let found = match features.sub_pixel {
        SubPixelSearch::Iterative => search.sub_pixel_iterative(found),
        SubPixelSearch::Quarter => search.sub_pixel(found, true),
        SubPixelSearch::Half => search.sub_pixel(found, false),
        SubPixelSearch::None => return (edges.clamp(found.mv), None),
    };
    (edges.clamp(found.mv), Some(found.distortion))
}

/// Largest number of [`MvCandidates`].
const MAX_CANDIDATES: usize = 8;

/// Where the [`MvCandidates`] come from: whether the macroblock is inside, and the offsets of its row and column.
///
/// The first three are in the current frame, and the others in the last frame.
fn candidate_offsets(
    settings: &FrameSettings<'_>,
    MbPosition { row, col }: MbPosition,
) -> [(bool, isize, isize); MAX_CANDIDATES] {
    let (above, left) = ((row > 0, -1, 0), (col > 0, 0, -1));
    [
        above,
        left,
        (row > 0 && col > 0, -1, -1),
        (true, 0, 0),
        above,
        left,
        (col + 1 < settings.mb_cols, 0, 1),
        (row + 1 < settings.mb_rows, 1, 0),
    ]
}

/// Vectors of the neighbors in the frame and in the last frame.
#[derive(Debug, Clone)]
struct MvCandidates {
    /// Only the first `len` ones are used. Those out of the frame are intra.
    mvs: [(RefFrame, Mv); MAX_CANDIDATES],
    len: usize,
    /// Differences between the macroblock and those of the candidates, once they are needed.
    differences: Option<[u32; MAX_CANDIDATES]>,
}

impl MvCandidates {
    fn new(settings: &FrameSettings<'_>, position: MbPosition, modes: &ModeGrid) -> Self {
        let neighbors = modes.neighbors(modes.index(position.row, position.col));
        let mut mvs = [(RefFrame::Intra, Mv::ZERO); MAX_CANDIDATES];
        for (mv, info) in mvs
            .iter_mut()
            .zip([neighbors.above, neighbors.left, neighbors.above_left])
        {
            *mv = (info.ref_frame, info.mv);
        }
        let mut len = 3;
        if let Some(last_mvs) = settings.last_mvs {
            mvs[len..].copy_from_slice(&last_mvs.around(position));
            len = MAX_CANDIDATES;
        }
        Self {
            mvs,
            len,
            differences: None,
        }
    }

    fn median(&self) -> Mv {
        let median = |component: fn(Mv) -> i16| {
            let mut values = [0; MAX_CANDIDATES];
            let values = &mut values[..self.len];
            for (value, &(ref_frame, mv)) in values.iter_mut().zip(&self.mvs) {
                *value = if ref_frame == RefFrame::Intra { 0 } else { component(mv) };
            }
            values.sort_unstable();
            values[self.len / 2]
        };
        Mv {
            row: median(|mv| mv.row),
            col: median(|mv| mv.col),
        }
    }

    /// Predicts a vector: the one of the most similar macroblock that uses the same reference.
    ///
    /// Also returns how many steps of the motion search can be left out.
    fn predict(
        &mut self,
        settings: &FrameSettings<'_>,
        input: &MbInput<'_>,
        frame: &FrameBuffer,
        ref_frame: RefFrame,
    ) -> (Mv, usize) {
        let mvs = &self.mvs[..self.len];
        let mut same_reference = mvs.iter().filter(|candidate| candidate.0 == ref_frame);
        let Some(&(_, first)) = same_reference.next() else {
            return (self.median(), 0);
        };
        // Often, the differences do not matter.
        if same_reference.all(|&(_, mv)| mv == first)
            && mvs.iter().filter(|candidate| candidate.0 != ref_frame).count() < 3
        {
            return (first, 3);
        }

        let len = self.len;
        let differences = &*self
            .differences
            .get_or_insert_with(|| Self::differences(settings, input, frame, len));
        let key = |i: usize| (differences[i], i);
        let best = (0..len)
            .filter(|&i| mvs[i].0 == ref_frame)
            .min_by_key(|&i| key(i))
            .unwrap_or_default(); // There is at least the first one.
        let more_similar = (0..len).filter(|&i| key(i) < key(best)).count();
        (mvs[best].1, if more_similar < 3 { 3 } else { 2 })
    }

    fn differences(
        settings: &FrameSettings<'_>,
        input: &MbInput<'_>,
        frame: &FrameBuffer,
        len: usize,
    ) -> [u32; MAX_CANDIDATES] {
        let MbPosition { row, col } = input.position;
        let mut samples = [None; MAX_CANDIDATES];
        for (i, (is_inside, row_offset, col_offset)) in candidate_offsets(settings, input.position)
            .into_iter()
            .enumerate()
            .take(len)
        {
            let luma = &if i < 3 { frame } else { settings.last_frame }.planes[0];
            if is_inside {
                let x = (col as isize + col_offset) as usize * 16;
                let y = (row as isize + row_offset) as usize * 16;
                samples[i] = Some(&luma.data[luma.at(x, y)..]);
            }
        }

        let (src, stride) = (&input.src.y, frame.planes[0].stride);
        // A macroblock out of the frame is the least similar.
        let mut differences = [i32::MAX as u32; MAX_CANDIDATES];
        for (differences, samples) in differences.chunks_exact_mut(4).zip(samples.chunks_exact(4)) {
            if let &[Some(a), Some(b), Some(c), Some(d)] = samples {
                differences.copy_from_slice(&sads(src, [a, b, c, d], stride));
                continue;
            }
            for (difference, samples) in differences.iter_mut().zip(samples) {
                if let Some(samples) = samples {
                    *difference = sad(src, samples, stride);
                }
            }
        }
        differences
    }
}

/// How much to favor a static macroblock, in percents: less is more.
fn static_bias(modes: &ModeGrid, index: usize, MbPosition { row, col }: MbPosition) -> i64 {
    let neighbors = modes.neighbors(index);
    let count = [neighbors.left, neighbors.above_left, neighbors.above]
        .into_iter()
        .filter(|info| {
            info.ref_frame != RefFrame::Intra && info.mv.row.unsigned_abs() < 8 && info.mv.col.unsigned_abs() < 8
        })
        .count();
    match count {
        0 => 100,
        3 => 80,
        _ if row == 0 || col == 0 => 80,
        _ => 90,
    }
}

/// Whether a corner of a macroblock has a dot in the last frame, but not in the source.
fn has_dot_artifact(src: &SourceMb, last: &FrameBuffer, MbPosition { row, col }: MbPosition) -> bool {
    let sources = [&src.y[..], &src.uv[0], &src.uv[1]];
    last.planes.iter().zip(sources).enumerate().any(|(p, (plane, src))| {
        let size = predict::mb_size(p);
        let last = &plane.data[plane.at(col * size, row * size)..];
        let end = size - 1;
        [(0, 0), (0, end), (end, 0), (end, end)]
            .into_iter()
            .any(|corner| corner_gradient(last, plane.stride, corner) >= 6 && corner_gradient(src, size, corner) <= 3)
    })
}

/// Largest difference between a corner and the three samples next to it inside the block.
fn corner_gradient(block: &[u8], stride: usize, (y, x): (usize, usize)) -> u8 {
    let inside = |position: usize| if position == 0 { 1 } else { position - 1 };
    let corner = block[y * stride + x];
    [(y, inside(x)), (inside(y), x), (inside(y), inside(x))]
        .into_iter()
        .map(|(y, x)| block[y * stride + x].abs_diff(corner))
        .max()
        .unwrap_or(0)
}

fn read_luma_neighbors(frame: &FrameBuffer, MbPosition { row, col }: MbPosition) -> Neighborhood<16> {
    let luma = &frame.planes[0];
    Neighborhood::read(&luma.data, luma.at(col * 16, row * 16), luma.stride, row > 0, col > 0)
}

/// Finds the chroma mode with the lowest squared differences.
fn choose_chroma_mode(src: &SourceMb, frame: &FrameBuffer, MbPosition { row, col }: MbPosition) -> MbMode {
    let mut errors = [0; 4];
    for (plane, src) in frame.planes[1..].iter().zip(&src.uv) {
        let position = plane.at(col * 8, row * 8);
        let neighbors = Neighborhood::<8>::read(&plane.data, position, plane.stride, row > 0, col > 0);
        for (error, sse) in errors.iter_mut().zip(chroma_mode_errors(src, &neighbors)) {
            *error += sse;
        }
    }
    let mut best = 0;
    for mode in 1..4 {
        if errors[mode] < errors[best] {
            best = mode;
        }
    }
    Y_MODES[best]
}

/// Sum of the squared differences between a block and its prediction with each one of [`Y_MODES`].
///
/// The predictions stay in registers, which is much faster than [`Neighborhood::predict`].
fn chroma_mode_errors(src: &[u8; 64], neighbors: &Neighborhood<8>) -> [u32; 4] {
    let [above, _] = widen(load_row::<8>(&neighbors.above, 0));
    let average = i16x8::splat(neighbors.average().into());
    let mut errors = [i32x4::ZERO; 4];
    for (y, &left) in neighbors.left.iter().enumerate() {
        let [src, _] = widen(load_row::<8>(src, y * 8));
        let step = i16x8::splat(i16::from(left) - i16::from(neighbors.above_left));
        let true_motion = (above + step).max(i16x8::ZERO).min(i16x8::splat(255));
        for (error, prediction) in errors
            .iter_mut()
            .zip([average, above, i16x8::splat(left.into()), true_motion])
        {
            let differences = src - prediction;
            *error += differences.dot(differences);
        }
    }
    errors.map(|error| error.reduce_add() as u32)
}

/// Modes of the 4x4 blocks of a macroblock.
struct BlockChoice {
    modes: [BlockMode; 16],
    prediction: [u8; 256],
    rate: i32,
    distortion: i32,
}

/// Chooses the modes of the 4x4 blocks, and encodes them because each one is the neighbor of the next ones.
///
/// Returns `None` if the squared differences are higher than `max_distortion`. `costs` gives the costs of the modes for
/// a block, from the modes of the blocks before.
fn choose_block_modes(
    input: &MbInput<'_>,
    frame: &mut FrameBuffer,
    weights: &RateDistortion,
    max_distortion: i32,
    costs: impl Fn(usize, &[BlockMode; 16]) -> [i32; 4],
) -> Option<BlockChoice> {
    let luma = &mut frame.planes[0];
    let mb_position = luma.at(input.position.col * 16, input.position.row * 16);
    let above_right = predict::above_right(luma, mb_position);
    let mut choice = BlockChoice {
        modes: [BlockMode::Dc; 16],
        prediction: [0; 256],
        rate: 0,
        distortion: 0,
    };
    for block in 0..16 {
        let src = input.src.block(block);
        let neighbors = predict::block_neighborhood(luma, mb_position, block, above_right);
        let costs = costs(block, &choice.modes);
        let mut best_cost = i32::MAX;
        let mut best = (0, 0, [[0; 4]; 4]);
        for (i, &mode) in BLOCK_MODES.iter().enumerate() {
            let prediction = neighbors.predict(mode);
            let distortion = block_sse(&src, &prediction) as i32;
            let cost = weights.cost(costs[i], distortion);
            if cost < best_cost {
                best_cost = cost;
                best = (i, distortion, prediction);
            }
        }
        let (mode, distortion, prediction) = best;
        choice.modes[block] = BLOCK_MODES[mode];
        choice.rate += costs[mode];
        choice.distortion += distortion;
        let output = &mut choice.prediction[predict::block_offset(block, 16)..];
        for (output, row) in output.chunks_mut(16).zip(prediction) {
            output[..4].copy_from_slice(&row);
        }
        encode_block(input.src, luma, mb_position, block, &prediction, &input.quantizer.y1);
        if choice.distortion > max_distortion {
            return None;
        }
    }
    Some(choice)
}

/// Chooses the mode of a macroblock of a key frame. Also returns the size of the mode, in 1/256 of a bit.
pub(crate) fn choose_key_frame_mode(
    FrameSettings {
        weights,
        mode_costs,
        allowed_modes,
        ..
    }: &FrameSettings<'_>,
    input: &MbInput<'_>,
    modes: &ModeGrid,
    frame: &mut FrameBuffer,
) -> (ModeInfo, i32) {
    let src = input.src;
    let mut info = ModeInfo::default();
    let y_modes = if *allowed_modes == AllowedModes::Cheapest {
        info.uv_mode = MbMode::Dc;
        &Y_MODES[..1]
    } else {
        info.uv_mode = choose_chroma_mode(src, frame, input.position);
        &Y_MODES[..4]
    };
    let mode_costs_y = &mode_costs.y[1];
    let neighbors = read_luma_neighbors(frame, input.position);
    let mut best_cost = i32::MAX;
    let mut best_sse = 0;
    let mut best_rate = 0;
    for (&mode, &rate) in y_modes.iter().zip(mode_costs_y) {
        let mut prediction = [0; 256];
        neighbors.predict(mode, &mut prediction, 16);
        let result = distortion(&src.y, &prediction, 16);
        let cost = weights.cost(rate, result.variance as i32);
        if cost < best_cost {
            best_cost = cost;
            best_sse = result.sse;
            best_rate = rate;
            info.mode = mode;
        }
    }

    if *allowed_modes != AllowedModes::All {
        return (info, best_rate);
    }

    let around = modes.neighbors(modes.index(input.position.row, input.position.col));
    let costs = |block: usize, chosen: &[BlockMode; 16]| {
        let above = if block < 4 {
            around.above.block_mode(block + 12)
        } else {
            chosen[block - 4]
        };
        let left = if block % 4 == 0 {
            around.left.block_mode(block + 3)
        } else {
            chosen[block - 1]
        };
        mode_costs.key_frame_block[above as usize][left as usize]
    };
    if let Some(blocks) = choose_block_modes(input, frame, weights, best_sse as i32, costs) {
        let rate = blocks.rate + mode_costs_y[4];
        if weights.cost(rate, blocks.distortion) < best_cost {
            info.mode = MbMode::Blocks;
            info.block_modes = blocks.modes;
            best_rate = rate;
        }
    }
    (info, best_rate)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoder::distortion::sse;

    #[test]
    fn traces_only_replay_the_same_choice() {
        let features = SpeedFeatures::new(4, 3, 0, 100, &[0; 1024]);
        let mut thresholds = ModeThresholds::new();
        thresholds.start_frame(&features, &RateDistortion::new(30, 0));
        thresholds.current[..3].copy_from_slice(&[10, 20, 30]);
        let mut trace = Trace {
            tested: 0b111,
            passed: 0b011,
            left_out: 0,
            raised: 0b010,
            lowered: 0b001,
            best: 0,
            ..Trace::default()
        };
        trace.costs[..3].copy_from_slice(&[i32::MAX, 25, 25]);

        let mut replayed = thresholds.clone();
        assert!(trace.replay(&mut replayed, &features));
        let mut expected = thresholds.clone();
        expected.tested_mbs += 1;
        expected.hits[0] += 1;
        expected.hits[1] += 1;
        expected.raise(1);
        expected.lower(0, 2);
        expected.end_macroblock(0);
        assert_eq!(replayed, expected);

        // The second mode would not be tried, or the third one would be.
        for (mode, threshold) in [(1, 25), (2, 24)] {
            let mut other = thresholds.clone();
            other.current[mode] = threshold;
            let before = other.clone();
            assert!(!trace.replay(&mut other, &features));
            assert_eq!(other, before);
        }
    }

    #[test]
    fn chroma_modes_have_the_errors_of_their_predictions() {
        let mut state = 11u32;
        let mut random = || {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 8) as u8
        };
        for i in 0..200 {
            // Also with the largest differences.
            let mut sample = || if i % 2 == 0 { random() } else { random() / 128 * 255 };
            let src: [u8; 64] = core::array::from_fn(|_| sample());
            let plane: [u8; 81] = core::array::from_fn(|_| sample());
            let neighbors = Neighborhood::<8>::read(&plane, 10, 9, i % 3 > 0, i % 5 > 0);
            let expected = [0, 1, 2, 3].map(|mode| {
                let mut prediction = [0; 64];
                neighbors.predict(Y_MODES[mode], &mut prediction, 8);
                sse::<8>(&src, 8, &prediction, 8)
            });
            assert_eq!(chroma_mode_errors(&src, &neighbors), expected);
        }
    }
}
