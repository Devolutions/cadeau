//! Encoding of the frames, one after the other.

use crate::common::context::EdgeContext;
use crate::common::frame::FrameBuffer;
use crate::common::inter::Interpolation;
use crate::common::loop_filter::{LevelDeltas, LoopFilter};
use crate::common::memory::{copied, filled};
use crate::common::modes::{MbEdges, MbMode, ModeGrid, ModeInfo, RefFrame};
use crate::common::predict::{self, MbPosition, MotionConfig};
use crate::common::quant::QuantDeltas;
use crate::encoder::bitstream::{
    FrameToWrite, RefFrameCounts, RefFrameProbs, Refreshes, Segmentation, MAX_FIRST_PARTITION_LEN,
};
use crate::encoder::config::{EncoderConfig, ScreenContent};
use crate::encoder::distortion::LazyWideMb;
use crate::encoder::error::EncodeError;
use crate::encoder::filter_level::{FilterSearch, SearchBuffers};
use crate::encoder::macroblock::{encode_chroma, encode_intra, encode_luma};
use crate::encoder::mode_decision::{
    choose_inter_frame_mode, choose_key_frame_mode, ref_frame_costs, AllowedModes, FrameSettings, LastFrameMvs,
    MbInput, ModeCosts, ModeThresholds, RateDistortion,
};
use crate::encoder::motion_vectors::{MvCosts, MvCounts};
use crate::encoder::quantizer::Quantizer;
use crate::encoder::rate_control::{FrameCount, FrameKind, FrameQuantizer, RateControl};
use crate::encoder::refresh::{BackgroundRefresh, RefreshInput, REFRESHED};
use crate::encoder::skin;
use crate::encoder::source::SourceMb;
use crate::encoder::speed::{ErrorHistogram, SpeedFeatures};
use crate::encoder::tokens::{QuantizedMb, TokenList};
use crate::encoder::{FrameFlags, Image, References};

/// Differences between the filter levels of the macroblocks.
const FILTER_DELTAS: LevelDeltas = LevelDeltas {
    by_ref_frame: [2, 0, -2, -2],
    by_mode: [4, -12, 2, 4],
};

const MOTION: MotionConfig = MotionConfig {
    interpolation: Interpolation::SixTap,
    has_full_pixel_chroma: false,
};

/// Probabilities of the reference frames when the last frame gives none.
const INITIAL_REF_FRAME_PROBS: RefFrameProbs = RefFrameProbs {
    intra: 63,
    last: 128,
    golden: 128,
};

/// The modes to allow until the first partition is small enough.
const ATTEMPTS: &[AllowedModes] = &[
    AllowedModes::All,
    AllowedModes::WholeMacroblocks,
    AllowedModes::Cheapest,
];

/// What the caller has to know about a frame.
pub(crate) struct EncodedFrame {
    pub(crate) is_key: bool,
    pub(crate) updated_references: References,
}

/// What to encode.
pub(crate) struct FrameRequest<'a> {
    pub(crate) image: &'a Image<'a>,
    pub(crate) flags: FrameFlags,
    pub(crate) framerate: f64,
}

pub(crate) struct FrameEncoder {
    mb_rows: usize,
    mb_cols: usize,
    rate_control: RateControl,

    /// The reference frames, and a buffer for the next frame.
    frames: [FrameBuffer; 4],
    references: ReferenceSlots,
    /// For the choice of the level of the loop filter.
    filter_search: SearchBuffers,

    /// Number of frames, with the dropped ones.
    frame_count: u32,
    frames_since_key: i32,
    is_last_frame_key: bool,
    refreshes: Refreshes,

    modes: ModeGrid,
    last_mvs: LastFrameMvs,
    /// Number of frames since each macroblock last changed.
    static_frames: Vec<u8>,
    /// The same, reset when an artifact is searched.
    unchecked_frames: Vec<u8>,
    skin_map: Vec<bool>,
    background_refresh: BackgroundRefresh,
    above: Vec<EdgeContext>,

    mode_costs: ModeCosts,
    mv_costs: MvCosts,
    thresholds: ModeThresholds,
    errors: Box<ErrorHistogram>,
    ref_frame_probs: RefFrameProbs,
    filter_level: u8,
    tokens: TokenList,
    statistics: Statistics,
    mv_counts: MvCounts,
    /// [`MAX_FIRST_PARTITION_LEN`], except in the tests.
    pub(super) max_first_partition_len: usize,
    /// [`ATTEMPTS`], except in the tests.
    pub(super) attempts: &'static [AllowedModes],
}

/// What a frame changes before it is certain that it can be written.
#[cfg_attr(test, derive(Debug, PartialEq))]
pub(super) struct Checkpoint {
    rate_control: RateControl,
    enabled_references: References,
    refreshes: Refreshes,
    static_frames: Vec<u8>,
    unchecked_frames: Vec<u8>,
    background_refresh: BackgroundRefresh,
    mv_costs: MvCosts,
    thresholds: ModeThresholds,
    errors: Box<ErrorHistogram>,
    ref_frame_probs: RefFrameProbs,
    filter_level: u8,
    statistics: Statistics,
}

/// Result of an attempt to encode a frame.
enum Attempt {
    Encoded,
    /// The frame has to be dropped.
    Dropped,
    /// The first partition is too large.
    TooLarge,
}

/// What is counted while a frame is encoded.
#[derive(Clone, Default)]
#[cfg_attr(test, derive(Debug, PartialEq))]
struct Statistics {
    y_modes: [u32; 5],
    uv_modes: [u32; 4],
    ref_frames: RefFrameCounts,
    skipped_mbs: usize,
    /// Number of macroblocks that are the same as in the last frame.
    static_mbs: usize,
    refreshed_mbs: usize,
    /// Expected size of the modes, in 1/256 of a bit.
    rate: i32,
    prediction_error: i64,
}

/// Which buffers hold the reference frames.
struct ReferenceSlots {
    /// Buffer of each reference frame, in the order of [`RefFrame`] without the first one.
    slots: [usize; 3],
    /// When each reference frame was updated.
    updated_at: [u32; 3],
    /// The references that the next frame can use.
    enabled: References,
    is_golden_last: bool,
    is_alt_ref_last: bool,
    is_golden_alt_ref: bool,
}

impl ReferenceSlots {
    fn free_slot(&self) -> usize {
        (0..4).find(|slot| !self.slots.contains(slot)).unwrap_or_default()
    }

    fn enabled(&self) -> [bool; 3] {
        [self.enabled.last, self.enabled.golden, self.enabled.alt_ref]
    }

    /// Whether the last frame is the most recent reference among those that can be used.
    fn is_last_frame_closest(&self, frame_count: u32) -> bool {
        let mut closest = None;
        for (i, _) in self.enabled().iter().enumerate().filter(|(_, &is_enabled)| is_enabled) {
            let distance = frame_count.wrapping_sub(self.updated_at[i]);
            if closest.map_or(true, |(_, closest)| distance < closest) {
                closest = Some((i, distance));
            }
        }
        matches!(closest, None | Some((0, _)))
    }

    /// Replaces the references with the frame in `slot`.
    fn update(&mut self, slot: usize, refreshes: Refreshes, frame_count: u32) {
        let is_refreshed = [refreshes.last, refreshes.golden, refreshes.alt_ref];
        for (i, _) in is_refreshed
            .iter()
            .enumerate()
            .filter(|(_, &is_refreshed)| is_refreshed)
        {
            self.slots[i] = slot;
            self.updated_at[i] = frame_count;
        }
        let update_equality = |is_equal: &mut bool, a: bool, b: bool| {
            if a || b {
                *is_equal = a && b;
            }
        };
        update_equality(&mut self.is_golden_last, refreshes.golden, refreshes.last);
        update_equality(&mut self.is_alt_ref_last, refreshes.alt_ref, refreshes.last);
        update_equality(&mut self.is_golden_alt_ref, refreshes.golden, refreshes.alt_ref);
        // The same frame is not useful twice.
        self.enabled = References {
            last: true,
            golden: !self.is_golden_last,
            alt_ref: !self.is_alt_ref_last && !self.is_golden_alt_ref,
        };
    }
}

/// What is chosen for a frame before its macroblocks are encoded.
struct FramePlan {
    is_key: bool,
    kind: FrameKind,
    q: FrameQuantizer,
    q_deltas: QuantDeltas,
    has_background_refresh: bool,
    features: SpeedFeatures,
}

impl FrameEncoder {
    /// Returns `None` if there is not enough memory.
    pub(crate) fn new(config: &EncoderConfig) -> Option<Self> {
        let (mb_cols, mb_rows) = size_in_mbs(config);
        let new_frame = || FrameBuffer::new(mb_cols, mb_rows);
        let frames = [new_frame()?, new_frame()?, new_frame()?, new_frame()?];
        Self::with_frames(config, frames, RateControl::new(config, mb_cols * mb_rows))
    }

    /// For a single key frame with a fixed quantizer, without memory for reference frames.
    ///
    /// Returns `None` if there is not enough memory.
    pub(crate) fn for_key_frame(config: &EncoderConfig, q_index: u8) -> Option<Self> {
        let (mb_cols, mb_rows) = size_in_mbs(config);
        let mut frames: [FrameBuffer; 4] = Default::default();
        // The first frame goes to the first buffer.
        frames[0] = FrameBuffer::new(mb_cols, mb_rows)?;
        let rate_control = RateControl::with_quantizer(config, mb_cols * mb_rows, q_index);
        Self::with_frames(config, frames, rate_control)
    }

    fn with_frames(config: &EncoderConfig, frames: [FrameBuffer; 4], rate_control: RateControl) -> Option<Self> {
        let (mb_cols, mb_rows) = size_in_mbs(config);
        let macroblocks = mb_cols * mb_rows;
        let mut errors = Box::new([0; 1024]);
        errors[0] = macroblocks as u32;
        Some(Self {
            mb_rows,
            mb_cols,
            rate_control,
            filter_search: SearchBuffers::new(mb_cols, mb_rows)?,
            frames,
            references: ReferenceSlots {
                slots: [1, 2, 3],
                updated_at: [0; 3],
                enabled: References::ALL,
                is_golden_last: false,
                is_alt_ref_last: false,
                is_golden_alt_ref: false,
            },
            frame_count: 0,
            // libvpx starts with this value.
            frames_since_key: 8,
            is_last_frame_key: false,
            refreshes: Refreshes {
                last: true,
                golden: false,
                alt_ref: false,
            },
            modes: ModeGrid::new(mb_cols, mb_rows)?,
            last_mvs: LastFrameMvs::new(mb_cols, mb_rows)?,
            static_frames: filled(0, macroblocks)?,
            unchecked_frames: filled(0, macroblocks)?,
            skin_map: filled(false, macroblocks)?,
            background_refresh: BackgroundRefresh::new(macroblocks)?,
            above: filled(EdgeContext::default(), mb_cols)?,
            mode_costs: ModeCosts::new(),
            mv_costs: MvCosts::new(),
            thresholds: ModeThresholds::new(),
            errors,
            ref_frame_probs: INITIAL_REF_FRAME_PROBS,
            filter_level: 0,
            tokens: TokenList::new(),
            statistics: Statistics::default(),
            mv_counts: MvCounts::new(),
            max_first_partition_len: MAX_FIRST_PARTITION_LEN,
            attempts: ATTEMPTS,
        })
    }

    /// The frame that the next ones are predicted from, unless their flags say otherwise.
    #[cfg(test)]
    pub(super) fn last_frame(&self) -> &FrameBuffer {
        &self.frames[self.references.slots[0]]
    }

    /// The modes of the macroblocks of the last frame.
    #[cfg(test)]
    pub(super) fn modes(&self) -> impl Iterator<Item = MbMode> + '_ {
        (0..self.mb_rows).flat_map(|row| self.modes.row(row).iter().map(|info| info.mode))
    }

    /// Returns an error if there is not enough memory.
    pub(super) fn checkpoint(&self) -> Result<Checkpoint, EncodeError> {
        self.try_checkpoint().ok_or(EncodeError::OutOfMemory)
    }

    fn try_checkpoint(&self) -> Option<Checkpoint> {
        Some(Checkpoint {
            rate_control: self.rate_control.clone(),
            enabled_references: self.references.enabled,
            refreshes: self.refreshes,
            static_frames: copied(&self.static_frames)?,
            unchecked_frames: copied(&self.unchecked_frames)?,
            background_refresh: self.background_refresh.try_clone()?,
            mv_costs: self.mv_costs.clone(),
            thresholds: self.thresholds.clone(),
            errors: self.errors.clone(),
            ref_frame_probs: self.ref_frame_probs,
            filter_level: self.filter_level,
            statistics: self.statistics.clone(),
        })
    }

    fn restore(&mut self, checkpoint: &Checkpoint) {
        // Without `..`, so that a new field cannot be forgotten.
        let Checkpoint {
            rate_control,
            enabled_references,
            refreshes,
            static_frames,
            unchecked_frames,
            background_refresh,
            mv_costs,
            thresholds,
            errors,
            ref_frame_probs,
            filter_level,
            statistics,
        } = checkpoint;
        self.rate_control.clone_from(rate_control);
        self.references.enabled = *enabled_references;
        self.refreshes = *refreshes;
        self.static_frames.clone_from(static_frames);
        self.unchecked_frames.clone_from(unchecked_frames);
        self.background_refresh.restore(background_refresh);
        self.mv_costs.clone_from(mv_costs);
        self.thresholds.clone_from(thresholds);
        self.errors.clone_from(errors);
        self.ref_frame_probs = *ref_frame_probs;
        self.filter_level = *filter_level;
        self.statistics.clone_from(statistics);
    }

    /// Encodes a frame in `packet`. Returns `None` if it is dropped.
    ///
    /// After an error, the encoder is as if this frame had not been given.
    ///
    /// `choose_speed` takes the frame rate. It is called if the frame is not dropped before it is encoded.
    pub(crate) fn encode(
        &mut self,
        config: &EncoderConfig,
        request: FrameRequest<'_>,
        packet: &mut Vec<u8>,
        choose_speed: impl FnOnce(f64) -> u8,
    ) -> Result<Option<EncodedFrame>, EncodeError> {
        let FrameRequest {
            image,
            flags,
            framerate,
        } = request;
        let start = self.checkpoint()?;
        self.apply_reference_flags(flags);
        self.rate_control.set_framerate(framerate);

        let result = self.encode_unless_dropped(config, image, flags.force_key_frame, packet, choose_speed);
        if result.is_err() {
            self.restore(&start);
        } else {
            self.frame_count = self.frame_count.wrapping_add(1);
            self.frames_since_key = self.frames_since_key.saturating_add(1);
        }
        result
    }

    fn apply_reference_flags(&mut self, flags: FrameFlags) {
        if !flags.unused_references.is_empty() {
            self.references.enabled = flags.unused_references.complement();
        }
        if !flags.kept_references.is_empty() || flags.update_golden || flags.update_alt_ref {
            let References { last, golden, alt_ref } = flags.kept_references.complement();
            self.refreshes = Refreshes { last, golden, alt_ref };
        }
    }

    fn encode_unless_dropped(
        &mut self,
        config: &EncoderConfig,
        image: &Image<'_>,
        is_forced: bool,
        packet: &mut Vec<u8>,
        choose_speed: impl FnOnce(f64) -> u8,
    ) -> Result<Option<EncodedFrame>, EncodeError> {
        let is_first = self.frame_count == 0;
        let is_key = is_first
            || is_forced
            || (config.max_key_frame_interval > 0 && self.frames_since_key as u32 % config.max_key_frame_interval == 0);
        let kind = if is_key {
            FrameKind::Key
        } else if self.refreshes.alt_ref {
            FrameKind::AltRef
        } else if self.refreshes.golden {
            FrameKind::Golden
        } else {
            FrameKind::Inter
        };
        if is_key {
            self.thresholds.reset();
            self.static_frames.fill(0);
            self.unchecked_frames.fill(0);
        }
        self.predict_ref_frame_probs(is_key);

        let count = FrameCount {
            is_first,
            since_key: self.frames_since_key,
        };
        if !self.rate_control.start_frame(kind, is_forced, count) {
            return Ok(None);
        }
        let q = self.rate_control.choose_quantizer(kind, self.frames_since_key);
        let is_screen = config.screen_content != ScreenContent::Off;
        if !is_screen {
            skin::detect(&mut self.skin_map, image, self.mb_cols, &self.static_frames);
        }
        let has_background_refresh = !(self.rate_control.forces_worst_quantizer()
            || (config.screen_content.limits_overshoot() && self.refreshes.golden));
        if has_background_refresh {
            self.background_refresh.start_frame(RefreshInput {
                is_key_frame: is_key,
                q_index: q.index,
                frames_since_key: self.frames_since_key,
                skipped_mbs: self.statistics.skipped_mbs,
                screen_content: config.screen_content,
            });
        }
        if is_key {
            self.mv_costs.reset();
            self.filter_level = (q.index * 3 / 8) as u8;
            self.refreshes = Refreshes {
                last: true,
                golden: true,
                alt_ref: true,
            };
        }

        let ref_frames = self
            .references
            .enabled()
            .iter()
            .filter(|&&is_enabled| is_enabled)
            .count();
        let plan = FramePlan {
            is_key,
            kind,
            q,
            q_deltas: q_deltas(q.index, is_screen),
            has_background_refresh,
            features: SpeedFeatures::new(
                choose_speed(self.rate_control.framerate()),
                ref_frames,
                config.static_threshold,
                self.mb_rows * self.mb_cols,
                &self.errors,
            ),
        };
        let slot = self.references.free_slot();
        let mut frame = core::mem::take(&mut self.frames[slot]);
        let is_encoded = self.encode_planned(config, image, &plan, &mut frame, packet);
        self.frames[slot] = frame;
        if !is_encoded? {
            return Ok(None);
        }

        self.references.update(slot, self.refreshes, self.frame_count);
        let Refreshes { last, golden, alt_ref } = self.refreshes;
        self.refreshes = Refreshes {
            last: true,
            golden: false,
            alt_ref: false,
        };
        self.is_last_frame_key = is_key;
        if is_key {
            self.frames_since_key = 0;
        }
        Ok(Some(EncodedFrame {
            is_key,
            updated_references: References { last, golden, alt_ref },
        }))
    }

    /// Estimates how often each reference frame will be used.
    fn predict_ref_frame_probs(&mut self, is_key: bool) {
        let probs = &mut self.ref_frame_probs;
        if is_key {
            *probs = RefFrameProbs {
                intra: 255,
                last: 128,
                golden: 128,
            };
        } else if self.statistics.ref_frames == RefFrameCounts::default() {
            *probs = INITIAL_REF_FRAME_PROBS;
        }
        if self.refreshes.alt_ref {
            probs.intra = probs.intra.saturating_add(40);
            probs.last = 200;
        } else {
            probs.last = 214;
        }
        probs.golden = 255;
    }

    /// Encodes the frame, with fewer modes if they take too much space. Returns `false` if the frame has to be dropped.
    fn encode_planned(
        &mut self,
        config: &EncoderConfig,
        image: &Image<'_>,
        plan: &FramePlan,
        frame: &mut FrameBuffer,
        packet: &mut Vec<u8>,
    ) -> Result<bool, EncodeError> {
        let start = self.checkpoint()?;
        for &allowed_modes in self.attempts {
            match self.try_encode(config, image, plan, allowed_modes, frame, packet)? {
                Attempt::Encoded => return Ok(true),
                Attempt::Dropped => return Ok(false),
                Attempt::TooLarge => self.restore(&start),
            }
        }
        Err(EncodeError::TooManyModeBits)
    }

    fn try_encode(
        &mut self,
        config: &EncoderConfig,
        image: &Image<'_>,
        plan: &FramePlan,
        allowed_modes: AllowedModes,
        frame: &mut FrameBuffer,
        packet: &mut Vec<u8>,
    ) -> Result<Attempt, EncodeError> {
        self.encode_macroblocks(config, image, plan, allowed_modes, frame)?;
        let macroblocks = self.mb_rows * self.mb_cols;
        if !plan.is_key && !self.refreshes.golden && !self.refreshes.alt_ref {
            self.ref_frame_probs = RefFrameProbs::from_counts(&self.statistics.ref_frames);
        }

        let estimated_size = self.statistics.rate >> 8;
        let prediction_error = self.statistics.prediction_error;
        if self
            .rate_control
            .drops_overshoot(plan.kind, plan.q.index, estimated_size, prediction_error)
        {
            return Ok(Attempt::Dropped);
        }

        let coef_probs = self.tokens.probabilities();
        let mut savings = coef_probs.savings;
        if !plan.is_key {
            savings = savings.saturating_add(ref_frame_savings(&self.statistics.ref_frames, self.ref_frame_probs));
        }
        let estimated_size = estimated_size.saturating_sub(savings).max(0);

        self.filter_frame(image, plan, frame);

        if !plan.is_key {
            self.ref_frame_probs = RefFrameProbs::from_counts(&self.statistics.ref_frames);
        }
        let segmentation = plan.has_background_refresh.then(|| Segmentation {
            q_delta: plan.q.index / 2 - plan.q.index,
            probs: [
                255,
                ((macroblocks - self.statistics.refreshed_mbs) * 255 / macroblocks).max(1) as u8,
            ],
        });
        let frame_to_write = FrameToWrite {
            width: config.width,
            height: config.height,
            is_key_frame: plan.is_key,
            segmentation,
            filter_kind: plan.features.filter_kind,
            filter_level: self.filter_level,
            filter_deltas: &FILTER_DELTAS,
            q_index: plan.q.index,
            q_deltas: plan.q_deltas,
            refreshes: self.refreshes,
            modes: &self.modes,
            mb_rows: self.mb_rows,
            mb_cols: self.mb_cols,
            skipped_mbs: self.statistics.skipped_mbs,
            ref_frame_probs: self.ref_frame_probs,
            y_mode_counts: &self.statistics.y_modes,
            uv_mode_counts: &self.statistics.uv_modes,
            mv_counts: &self.mv_counts,
        };
        if !frame_to_write.write(
            &self.tokens,
            &coef_probs,
            &mut self.mv_costs,
            self.max_first_partition_len,
            packet,
        )? {
            return Ok(Attempt::TooLarge);
        }
        self.last_mvs.update(&self.modes, self.mb_rows);
        self.rate_control
            .end_frame(plan.kind, plan.q, estimated_size, packet.len(), self.frames_since_key);
        Ok(Attempt::Encoded)
    }

    /// Chooses the level of the loop filter, and filters the frame.
    fn filter_frame(&mut self, image: &Image<'_>, plan: &FramePlan, frame: &mut FrameBuffer) {
        let mut search = FilterSearch {
            image,
            frame,
            buffers: &mut self.filter_search,
            modes: &self.modes,
            kind: plan.features.filter_kind,
            deltas: &FILTER_DELTAS,
            is_key_frame: plan.is_key,
            q_index: plan.q.index,
        };
        self.filter_level = if plan.features.has_full_filter_search {
            search.full(self.filter_level)
        } else {
            search.fast(self.filter_level)
        };
        let is_reference = self.refreshes.last || self.refreshes.golden || self.refreshes.alt_ref;
        if self.filter_level > 0 && is_reference {
            let filter = LoopFilter::new(
                plan.features.filter_kind,
                [self.filter_level; 4],
                0,
                Some(&FILTER_DELTAS),
                plan.is_key,
            );
            let row = |mb_row: usize| self.modes.row(mb_row);
            for mb_row in (1..self.mb_rows).step_by(2).map(|last| last - 1) {
                filter.filter_rows(frame, mb_row, [row(mb_row), row(mb_row + 1)]);
            }
            if self.mb_rows % 2 == 1 {
                filter.filter_rows(frame, self.mb_rows - 1, [row(self.mb_rows - 1)]);
            }
        }
        frame.extend();
    }

    fn encode_macroblocks(
        &mut self,
        config: &EncoderConfig,
        image: &Image<'_>,
        plan: &FramePlan,
        allowed_modes: AllowedModes,
        frame: &mut FrameBuffer,
    ) -> Result<(), EncodeError> {
        let macroblocks = self.mb_rows * self.mb_cols;
        let weights = RateDistortion::new(plan.q.index, plan.q.over_quant);
        self.thresholds.start_frame(&plan.features, &weights);
        let static_percents = self.statistics.static_mbs * 100 / macroblocks;
        self.statistics = Statistics::default();
        self.mv_counts.clear();
        self.tokens.clear();
        self.errors.fill(0);
        self.above.fill(EdgeContext::default());

        let enabled = self.references.enabled();
        let reference = |i: usize| enabled[i].then(|| &self.frames[self.references.slots[i]]);
        let probs = if enabled == [true, false, false] {
            RefFrameProbs {
                last: 255,
                golden: 128,
                ..self.ref_frame_probs
            }
        } else {
            self.ref_frame_probs
        };
        let settings = FrameSettings {
            mb_rows: self.mb_rows,
            mb_cols: self.mb_cols,
            references: [None, reference(0), reference(1), reference(2)],
            last_frame: &self.frames[self.references.slots[0]],
            last_mvs: (!self.is_last_frame_key).then_some(&self.last_mvs),
            features: &plan.features,
            allowed_modes,
            weights,
            mode_costs: &self.mode_costs,
            mv_costs: &self.mv_costs,
            ref_frame_costs: ref_frame_costs(probs),
            is_screen: config.screen_content != ScreenContent::Off,
            static_threshold: config.static_threshold,
            is_last_frame_closest: self.references.is_last_frame_closest(self.frame_count),
            static_percents,
        };
        // By segment.
        let quantizers = [plan.q.index, plan.q.index / 2].map(|q| Quantizer::new(q, &plan.q_deltas));
        let mut checked_mbs = 0;
        let mut src = SourceMb::new();
        let mut wide_src = LazyWideMb::new();
        let mut quantized = QuantizedMb::default();

        predict::fill_above_frame(frame);
        for row in 0..self.mb_rows {
            predict::fill_left_of_row(frame, row);
            let mut left = EdgeContext::default();
            for col in 0..self.mb_cols {
                let position = MbPosition { row, col };
                let mb = row * self.mb_cols + col;
                let index = self.modes.index(row, col);
                src.read(image, position);
                let mut segment_id = if plan.has_background_refresh {
                    self.background_refresh.segment(mb)
                } else {
                    0
                };
                let mut has_no_residual = false;
                let info;
                if plan.is_key {
                    let input = MbInput {
                        position,
                        src: &src,
                        quantizer: &quantizers[0],
                        is_skin: false,
                        is_static: false,
                    };
                    let (key_info, rate) = choose_key_frame_mode(&settings, &input, &self.modes, frame);
                    info = key_info;
                    self.statistics.rate = self.statistics.rate.wrapping_add(rate);
                } else {
                    let input = MbInput {
                        position,
                        src: &src,
                        quantizer: &quantizers[usize::from(segment_id)],
                        is_skin: !settings.is_screen && self.skin_map[mb],
                        is_static: !settings.is_screen
                            && self.unchecked_frames[mb] > 30
                            && checked_mbs < macroblocks / 10,
                    };
                    let decision = choose_inter_frame_mode(
                        &settings,
                        &input,
                        &self.modes,
                        frame,
                        &mut self.thresholds,
                        &mut self.errors,
                        &mut wide_src,
                    );
                    let is_static = decision.mode == MbMode::ZeroMv && decision.ref_frame == RefFrame::Last;
                    if segment_id == REFRESHED && !is_static {
                        segment_id = 0;
                    }
                    if decision.mode == MbMode::NewMv {
                        self.mv_counts.add(decision.mv, decision.best_mv);
                    }
                    self.statistics.rate = self.statistics.rate.wrapping_add(decision.rate);
                    self.statistics.prediction_error += i64::from(decision.distortion);
                    self.statistics.ref_frames[decision.ref_frame as usize] += 1;
                    checked_mbs += usize::from(decision.has_dot_artifact);
                    for (frames, is_reset) in [
                        (&mut self.static_frames[mb], false),
                        (&mut self.unchecked_frames[mb], input.is_static),
                    ] {
                        *frames = if is_static && !is_reset {
                            frames.saturating_add(1)
                        } else {
                            0
                        };
                    }
                    self.statistics.static_mbs += usize::from(is_static);
                    has_no_residual = decision.has_no_residual;
                    info = ModeInfo {
                        mode: decision.mode,
                        uv_mode: decision.uv_mode,
                        ref_frame: decision.ref_frame,
                        segment_id,
                        mv: decision.mv,
                        block_modes: decision.block_modes,
                        ..ModeInfo::default()
                    };
                }

                let quantizer = &quantizers[usize::from(segment_id)];
                if info.ref_frame == RefFrame::Intra {
                    self.statistics.y_modes[info.mode as usize] += 1;
                    self.statistics.uv_modes[info.uv_mode as usize] += 1;
                    encode_intra(&src, frame, position, &info, quantizer, &mut quantized);
                } else if let Some(reference) = settings.references[info.ref_frame as usize] {
                    let edges = MbEdges::new(row, col, self.mb_rows, self.mb_cols);
                    predict::predict_inter(frame, reference, position, &info, MOTION, &edges);
                    if !has_no_residual {
                        encode_luma(&src, &mut frame.planes[0], position, quantizer, &mut quantized);
                        encode_chroma(&src, frame, position, quantizer, &mut quantized);
                    }
                }

                let skip_coeff = has_no_residual || quantized.is_empty();
                if skip_coeff {
                    let has_y2 = !info.mode.is_4x4();
                    self.above[col].reset(has_y2);
                    left.reset(has_y2);
                    self.statistics.skipped_mbs += 1;
                } else {
                    self.tokens.push_mb(&quantized, &mut self.above[col], &mut left)?;
                }
                let info = ModeInfo { skip_coeff, ..info };
                self.statistics.refreshed_mbs += usize::from(segment_id == REFRESHED);
                if plan.has_background_refresh && !plan.is_key {
                    self.background_refresh.update(mb, &info);
                }
                *self.modes.get_mut(index) = info;
            }
            predict::extend_right_of_row(frame, row);
        }
        Ok(())
    }
}

/// Number of columns and of rows of macroblocks.
fn size_in_mbs(config: &EncoderConfig) -> (usize, usize) {
    let mbs = |size: u32| (size as usize).div_ceil(16);
    (mbs(config.width), mbs(config.height))
}

fn q_deltas(q: i32, is_screen: bool) -> QuantDeltas {
    let uv = if is_screen && q > 40 {
        -((0.15 * f64::from(q)) as i32).min(15)
    } else {
        0
    };
    QuantDeltas {
        y1_dc: 0,
        y2_dc: (4 - q).max(0),
        y2_ac: 0,
        uv_dc: uv,
        uv_ac: uv,
    }
}

/// How many bits the new probabilities of the reference frames save.
fn ref_frame_savings(counts: &RefFrameCounts, current: RefFrameProbs) -> i32 {
    let total = |costs: [i32; 4]| -> i32 {
        counts
            .iter()
            .zip(costs)
            .map(|(&count, cost)| (count as i32).wrapping_mul(cost))
            .fold(0, i32::wrapping_add)
    };
    let new = total(ref_frame_costs(RefFrameProbs::unlimited_from_counts(counts)));
    total(ref_frame_costs(current)).wrapping_sub(new) / 256
}
