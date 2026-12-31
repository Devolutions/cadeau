//! Encoding of the macroblocks of a frame, one after the other or on several threads.
//!
//! The choice of the modes depends on thresholds and counters that change after each macroblock of the frame, from the
//! first one to the last one. With several threads, a row starts before they are known: it uses a guess, and remembers
//! the results of its tests. Once the row above is complete, the real values are known. Then the macroblocks for which a
//! test has another result, or that have a neighbor that changed, are encoded again, and the rest of the row does not need
//! a guess. So the result does not depend on the number of threads.

use core::ops::Range;
use std::sync::Mutex;

use crate::common::context::EdgeContext;
use crate::common::frame::{FrameBuffer, Part, RowSamples};
use crate::common::memory::{collected, filled};
use crate::common::modes::{MbEdges, MbMode, ModeGrid, ModeInfo, Mv, RefFrame};
use crate::common::predict::{self, MbPosition};
use crate::common::wavefront::{lock, Round, RowWork, Wavefront};
use crate::common::workers::Workers;
use crate::encoder::bitstream::RefFrameCounts;
use crate::encoder::distortion::LazyWideMb;
use crate::encoder::error::EncodeError;
use crate::encoder::frame_encoder::MOTION;
use crate::encoder::macroblock::{encode_chroma, encode_intra, encode_luma};
use crate::encoder::mode_decision::{
    choose_inter_frame_mode, choose_key_frame_mode, FrameSettings, MbInput, ModeThresholds, Trace,
};
use crate::encoder::motion_vectors::MvCounts;
use crate::encoder::quantizer::Quantizer;
use crate::encoder::refresh::{update_state, REFRESHED};
use crate::encoder::source::SourceMb;
use crate::encoder::speed::ErrorHistogram;
use crate::encoder::tokens::{QuantizedMb, TokenList};
use crate::encoder::Image;

/// Macroblocks to encode before the row below can use them. See [`Round::step`].
const ENCODE_STEP: usize = 8;

/// What is counted while a frame is encoded.
#[derive(Clone, Default)]
#[cfg_attr(test, derive(Debug, PartialEq))]
pub(crate) struct Statistics {
    pub(crate) y_modes: [u32; 5],
    pub(crate) uv_modes: [u32; 4],
    pub(crate) ref_frames: RefFrameCounts,
    pub(crate) skipped_mbs: usize,
    /// Number of macroblocks that are the same as in the last frame.
    pub(crate) static_mbs: usize,
    pub(crate) refreshed_mbs: usize,
    /// Expected size of the modes, in 1/256 of a bit.
    pub(crate) rate: i32,
    pub(crate) prediction_error: i64,
}

/// What does not change while the macroblocks of a frame are encoded.
pub(crate) struct MbEncoder<'a> {
    pub(crate) is_key: bool,
    pub(crate) image: &'a Image<'a>,
    pub(crate) settings: FrameSettings<'a>,
    /// By segment.
    pub(crate) quantizers: [Quantizer; 2],
    /// Whether each macroblock is refreshed, if some are.
    pub(crate) refreshed: Option<&'a [bool]>,
    pub(crate) skin_map: &'a [bool],
}

/// What each macroblock updates for the next frames.
pub(crate) struct MbStates<'a> {
    pub(crate) static_frames: &'a mut [u8],
    pub(crate) unchecked_frames: &'a mut [u8],
    /// See [`BackgroundRefresh`](crate::encoder::refresh::BackgroundRefresh).
    pub(crate) refresh: &'a mut [i8],
}

/// What the macroblocks update one after the other.
pub(crate) struct FrameTotals<'a> {
    pub(crate) thresholds: &'a mut ModeThresholds,
    /// Number of macroblocks that had an artifact.
    pub(crate) checked_mbs: usize,
    pub(crate) statistics: &'a mut Statistics,
    pub(crate) mv_counts: &'a mut MvCounts,
    pub(crate) errors: &'a mut ErrorHistogram,
    pub(crate) tokens: &'a mut TokenList,
}

/// Memory for the macroblock that is encoded. Its content does not matter for the next one.
struct Scratch {
    src: SourceMb,
    wide_src: LazyWideMb,
    quantized: QuantizedMb,
}

impl Scratch {
    fn new() -> Self {
        Self {
            src: SourceMb::new(),
            wide_src: LazyWideMb::new(),
            quantized: QuantizedMb::default(),
        }
    }
}

/// What is known about a macroblock once it is encoded, beside its [`ModeInfo`].
#[derive(Debug, Clone, Copy, Default)]
struct EncodedMb {
    /// Expected size of the modes, in 1/256 of a bit.
    rate: i32,
    distortion: i32,
    /// Prediction of the vector.
    best_mv: Mv,
    /// Whether an artifact was searched, and found.
    is_checked: bool,
    has_dot_artifact: bool,
}

impl MbEncoder<'_> {
    fn mb_index(&self, MbPosition { row, col }: MbPosition) -> usize {
        row * self.settings.mb_cols + col
    }

    /// Whether to search an artifact in a macroblock.
    fn is_checked(&self, unchecked_frames: u8, checked_mbs: usize) -> bool {
        let macroblocks = self.settings.mb_rows * self.settings.mb_cols;
        !self.is_key && !self.settings.is_screen && unchecked_frames > 30 && checked_mbs < macroblocks / 10
    }

    /// Encodes a macroblock, and replaces its [`ModeInfo`] in `modes`. This is where it stays, because a copy of what was
    /// just written makes the processor wait. The coefficients are in `scratch`, if there are some.
    ///
    /// `trace` gets the tests of the thresholds in an inter frame.
    #[allow(clippy::inline_always)] // On Windows, a call saves ten vector registers.
    #[inline(always)]
    fn encode(
        &self,
        position: MbPosition,
        is_checked: bool,
        modes: &mut ModeGrid,
        frame: &mut FrameBuffer,
        thresholds: &mut ModeThresholds,
        trace: Option<&mut Trace>,
        scratch: &mut Scratch,
    ) -> EncodedMb {
        let Scratch {
            src,
            wide_src,
            quantized,
        } = scratch;
        let settings = &self.settings;
        let mb = self.mb_index(position);
        src.read(self.image, position);
        let mut segment_id = match self.refreshed {
            Some(refreshed) if refreshed[mb] => REFRESHED,
            _ => 0,
        };
        let mut has_no_residual = false;
        let index = modes.index(position.row, position.col);
        let encoded = if self.is_key {
            let input = MbInput {
                position,
                src,
                quantizer: &self.quantizers[0],
                is_skin: false,
                is_static: false,
            };
            let (info, rate) = choose_key_frame_mode(settings, &input, modes, frame);
            *modes.get_mut(index) = info;
            EncodedMb {
                rate,
                ..EncodedMb::default()
            }
        } else {
            let input = MbInput {
                position,
                src,
                quantizer: &self.quantizers[usize::from(segment_id)],
                is_skin: !settings.is_screen && self.skin_map[mb],
                is_static: is_checked,
            };
            let choose = if trace.is_some() {
                choose_inter_frame_mode::<true>
            } else {
                choose_inter_frame_mode::<false>
            };
            let decision = choose(settings, &input, modes, frame, thresholds, trace, wide_src);
            let is_static = decision.mode == MbMode::ZeroMv && decision.ref_frame == RefFrame::Last;
            if segment_id == REFRESHED && !is_static {
                segment_id = 0;
            }
            has_no_residual = decision.has_no_residual;
            *modes.get_mut(index) = ModeInfo {
                mode: decision.mode,
                uv_mode: decision.uv_mode,
                ref_frame: decision.ref_frame,
                segment_id,
                mv: decision.mv,
                block_modes: decision.block_modes,
                ..ModeInfo::default()
            };
            EncodedMb {
                rate: decision.rate,
                distortion: decision.distortion,
                best_mv: decision.best_mv,
                is_checked,
                has_dot_artifact: decision.has_dot_artifact,
            }
        };

        let info = modes.get_mut(index);
        let quantizer = &self.quantizers[usize::from(segment_id)];
        if info.ref_frame == RefFrame::Intra {
            encode_intra(src, frame, position, info, quantizer, quantized);
        } else if let Some(reference) = settings.references[info.ref_frame as usize] {
            let edges = MbEdges::new(position.row, position.col, settings.mb_rows, settings.mb_cols);
            predict::predict_inter(frame, reference, position, info, MOTION, &edges);
            if !has_no_residual {
                encode_luma(src, &mut frame.planes[0], position, quantizer, quantized);
                encode_chroma(src, frame, position, quantizer, quantized);
            }
        }
        info.skip_coeff = has_no_residual || quantized.is_empty();
        encoded
    }

    /// Updates what depends on the macroblocks before, except the thresholds.
    #[allow(clippy::inline_always)] // It takes no longer than a call for most macroblocks.
    #[inline(always)]
    fn commit(
        &self,
        info: &ModeInfo,
        encoded: &EncodedMb,
        totals: &mut FrameTotals<'_>,
        states: &mut MbStates<'_>,
        mb: usize,
    ) {
        let statistics = &mut *totals.statistics;
        statistics.rate = statistics.rate.wrapping_add(encoded.rate);
        if !self.is_key {
            let is_static = info.mode == MbMode::ZeroMv && info.ref_frame == RefFrame::Last;
            if info.mode == MbMode::NewMv {
                totals.mv_counts.add(info.mv, encoded.best_mv);
            }
            let errors = &mut *totals.errors;
            errors[(encoded.distortion as usize >> 7).min(errors.len() - 1)] += 1;
            statistics.prediction_error += i64::from(encoded.distortion);
            statistics.ref_frames[info.ref_frame as usize] += 1;
            statistics.static_mbs += usize::from(is_static);
            totals.checked_mbs += usize::from(encoded.has_dot_artifact);
            for (frames, is_reset) in [
                (&mut states.static_frames[mb], false),
                (&mut states.unchecked_frames[mb], encoded.is_checked),
            ] {
                *frames = if is_static && !is_reset {
                    frames.saturating_add(1)
                } else {
                    0
                };
            }
            if self.refreshed.is_some() {
                update_state(&mut states.refresh[mb], info);
            }
        }
        if info.ref_frame == RefFrame::Intra {
            statistics.y_modes[info.mode as usize] += 1;
            statistics.uv_modes[info.uv_mode as usize] += 1;
        }
        statistics.skipped_mbs += usize::from(info.skip_coeff);
        statistics.refreshed_mbs += usize::from(info.segment_id == REFRESHED);
    }

    /// Encodes all macroblocks, one after the other. `above` is a memory for a row.
    pub(crate) fn encode_frame(
        &self,
        frame: &mut FrameBuffer,
        modes: &mut ModeGrid,
        states: &mut MbStates<'_>,
        totals: &mut FrameTotals<'_>,
        above: &mut [EdgeContext],
    ) -> Result<(), EncodeError> {
        let mut scratch = Scratch::new();
        above.fill(EdgeContext::default());
        predict::fill_above_frame(frame);
        for row in 0..self.settings.mb_rows {
            predict::fill_left_of_row(frame, row);
            let mut left = EdgeContext::default();
            for (col, above) in above.iter_mut().enumerate() {
                let position = MbPosition { row, col };
                let mb = self.mb_index(position);
                let is_checked = self.is_checked(states.unchecked_frames[mb], totals.checked_mbs);
                let encoded = self.encode(
                    position,
                    is_checked,
                    modes,
                    frame,
                    totals.thresholds,
                    None,
                    &mut scratch,
                );
                let info = modes.get(modes.index(row, col));
                push_tokens(info, &scratch.quantized, totals.tokens, above, &mut left)?;
                self.commit(info, &encoded, totals, states, mb);
            }
            predict::extend_right_of_row(frame, row);
        }
        Ok(())
    }

    /// Same as [`encode_frame`](Self::encode_frame) on several threads. `contexts` is a memory for all macroblocks.
    pub(crate) fn encode_frame_on_threads(
        &self,
        frame: &mut FrameBuffer,
        modes: &mut ModeGrid,
        states: MbStates<'_>,
        totals: FrameTotals<'_>,
        contexts: &mut [EdgeContext],
        workers: &Workers,
        buffers: &mut [RowBuffers],
    ) -> Result<(), EncodeError> {
        let FrameSettings { mb_rows, mb_cols, .. } = self.settings;
        // The threads have their own copy, but the choice of the filter level can also read these samples.
        predict::fill_above_frame(frame);
        let states = states
            .static_frames
            .chunks_exact_mut(mb_cols)
            .zip(states.unchecked_frames.chunks_exact_mut(mb_cols))
            .zip(states.refresh.chunks_exact_mut(mb_cols))
            .map(|((static_frames, unchecked_frames), refresh)| {
                Some(Mutex::new(MbStates {
                    static_frames,
                    unchecked_frames,
                    refresh,
                }))
            });
        let guess = Guess {
            thresholds: totals.thresholds.clone(),
            checked_mbs: totals.checked_mbs,
        };
        let rows = frame
            .rows_mut()
            .zip(modes.rows_mut())
            .zip(contexts.chunks_exact_mut(mb_cols))
            .map(|((samples, infos), contexts)| {
                Some(Mutex::new(SharedRow {
                    samples,
                    infos,
                    contexts,
                    guess: guess.clone(),
                }))
            });
        let work = ThreadedFrame {
            encoder: self,
            rows: collected(mb_rows, rows).ok_or(EncodeError::OutOfMemory)?,
            states: collected(mb_rows, states).ok_or(EncodeError::OutOfMemory)?,
            first_guess: guess.clone(),
            in_order: Mutex::new(InOrder {
                totals,
                changed: filled(false, mb_cols).ok_or(EncodeError::OutOfMemory)?,
                error: None,
            }),
        };
        let round = Round {
            rows: mb_rows,
            cols: mb_cols,
            step: ENCODE_STEP,
            // The later a row starts, the better its guess. The threads must still all have a row.
            delay: if self.is_key {
                1
            } else {
                mb_cols / (workers.threads() + 1)
            },
        };
        let wavefront = Wavefront::new(&work, round, buffers);
        workers.run(workers.threads(), &|| wavefront.run());
        let in_order = work.in_order.into_inner();
        in_order.map_or(Ok(()), |in_order| in_order.error.map_or(Ok(()), Err))
    }
}

/// Adds the coefficients of a macroblock to `tokens`.
#[allow(clippy::inline_always)] // See `MbEncoder::commit`.
#[inline(always)]
fn push_tokens(
    info: &ModeInfo,
    quantized: &QuantizedMb,
    tokens: &mut TokenList,
    above: &mut EdgeContext,
    left: &mut EdgeContext,
) -> Result<(), EncodeError> {
    if info.skip_coeff {
        let has_y2 = !info.mode.is_4x4();
        above.reset(has_y2);
        left.reset(has_y2);
        Ok(())
    } else {
        tokens.push_mb(quantized, above, left)
    }
}

/// A frame that several threads encode.
struct ThreadedFrame<'a, 'b> {
    encoder: &'a MbEncoder<'a>,
    /// A thread never waits for the lock of a row while it has another one of these.
    rows: Vec<Mutex<SharedRow<'b>>>,
    /// By row.
    states: Vec<Mutex<MbStates<'b>>>,
    /// What is known before the first row.
    first_guess: Guess,
    in_order: Mutex<InOrder<'b>>,
}

/// What a row gives to the next one, and to the frame.
struct SharedRow<'a> {
    samples: RowSamples<'a>,
    infos: &'a mut [ModeInfo],
    /// Under each macroblock.
    contexts: &'a mut [EdgeContext],
    /// After the last macroblock that was encoded.
    guess: Guess,
}

/// What a row starts with before the row above is complete.
#[derive(Clone)]
struct Guess {
    thresholds: ModeThresholds,
    checked_mbs: usize,
}

/// What the complete rows update, in their order.
struct InOrder<'a> {
    totals: FrameTotals<'a>,
    /// Which macroblocks of the last row changed after the next row could use them.
    changed: Vec<bool>,
    error: Option<EncodeError>,
}

/// Memory for a row that a thread encodes.
pub(crate) struct RowBuffers {
    /// The row, and the one above.
    frame: FrameBuffer,
    modes: ModeGrid,
    above_contexts: Vec<EdgeContext>,
    /// See [`MbStates::unchecked_frames`].
    unchecked_frames: Vec<u8>,
    guess: Guess,
    mbs: Vec<RowMb>,
    /// In any order, see [`RowMb::tokens`].
    tokens: TokenList,
    /// Whether [`tokens`](Self::tokens) are in the order of the macroblocks.
    is_in_order: bool,
    /// Whether the macroblocks that were encoded with a guess are checked, so that the next ones do not need one.
    is_checked: bool,
    scratch: Scratch,
    error: Option<EncodeError>,
}

impl RowBuffers {
    /// Returns `None` if there is not enough memory.
    pub(crate) fn new(mb_cols: usize) -> Option<Self> {
        Some(Self {
            frame: FrameBuffer::new_window(mb_cols)?,
            modes: ModeGrid::new_window(mb_cols)?,
            above_contexts: filled(EdgeContext::default(), mb_cols)?,
            unchecked_frames: filled(0, mb_cols)?,
            guess: Guess {
                thresholds: ModeThresholds::new(),
                checked_mbs: 0,
            },
            mbs: filled(RowMb::default(), mb_cols)?,
            tokens: TokenList::new(),
            is_in_order: true,
            is_checked: false,
            scratch: Scratch::new(),
            error: None,
        })
    }

    /// Copies what some macroblocks of `row` need from the row above.
    ///
    /// `samples` are the macroblocks whose samples to copy.
    fn load_above(
        &mut self,
        row: usize,
        cols: Range<usize>,
        samples: Range<usize>,
        has_all_lines: bool,
        above: &SharedRow<'_>,
    ) {
        let is_last = samples.end == self.mbs.len();
        let part = Part {
            // Without the predictions of vectors, only the last line is used.
            lines: if has_all_lines { 0..16 } else { 14..16 },
            ..Part::of_mbs(&samples)
        };
        self.frame.copy_from_row(row - 1, &part, &above.samples);
        if is_last {
            predict::extend_right_of_row(&mut self.frame, row - 1);
        }
        self.modes.row_above_mut(row)[cols.clone()].copy_from_slice(&above.infos[cols.clone()]);
        self.above_contexts[cols.clone()].copy_from_slice(&above.contexts[cols]);
    }

    /// Gives some macroblocks to the frame and to the row below.
    fn share(&self, row: usize, cols: Range<usize>, shared: &mut SharedRow<'_>) {
        self.frame.copy_to_row(row, &Part::of_mbs(&cols), &mut shared.samples);
        shared.infos[cols.clone()].copy_from_slice(&self.modes.row(row)[cols.clone()]);
        for col in cols {
            shared.contexts[col] = self.mbs[col].contexts[0];
        }
    }

    /// Encodes a macroblock whose neighbors are ready. `thresholds` replaces the guess.
    fn encode(
        &mut self,
        encoder: &MbEncoder<'_>,
        position: MbPosition,
        is_checked: bool,
        thresholds: Option<&mut ModeThresholds>,
    ) {
        let MbPosition { row, col } = position;
        let mut left = match col.checked_sub(1) {
            Some(left) => self.mbs[left].contexts[1],
            None => EdgeContext::default(),
        };
        let mut above = self.above_contexts[col];
        let mb = &mut self.mbs[col];
        let (thresholds, trace) = match thresholds {
            Some(thresholds) => (thresholds, None),
            None => (&mut self.guess.thresholds, Some(&mut mb.trace)),
        };
        mb.encoded = encoder.encode(
            position,
            is_checked,
            &mut self.modes,
            &mut self.frame,
            thresholds,
            trace,
            &mut self.scratch,
        );
        let first_token = self.tokens.len();
        let info = &self.modes.row(row)[col];
        if let Err(error) = push_tokens(info, &self.scratch.quantized, &mut self.tokens, &mut above, &mut left) {
            self.error = Some(error);
        }
        mb.tokens = first_token..self.tokens.len();
        mb.contexts = [above, left];
    }
}

/// What a row remembers about a macroblock.
#[derive(Clone, Default)]
struct RowMb {
    encoded: EncodedMb,
    trace: Trace,
    /// Above, then on the right.
    contexts: [EdgeContext; 2],
    tokens: Range<usize>,
}

impl ThreadedFrame<'_, '_> {
    /// Checks the macroblocks that were encoded with a guess, once the rows above are finished.
    ///
    /// Encodes them again where the result can be different.
    fn check(&self, row: usize, cols: usize, in_order: &mut InOrder<'_>, buffers: &mut RowBuffers) {
        let encoder = self.encoder;
        let features = encoder.settings.features;
        let mb_cols = encoder.settings.mb_cols;
        let states = &mut *lock(&self.states[row]);
        let InOrder { totals, changed, .. } = in_order;
        // For the macroblocks on the left of the current one, `changed` is already about this row.
        let mut has_left_changed = false;
        let mut has_above_left_changed = false;
        for col in 0..cols {
            let has_above_changed = has_above_left_changed | changed[col] | (col + 1 < mb_cols && changed[col + 1]);
            has_above_left_changed = changed[col];
            let is_checked = encoder.is_checked(buffers.unchecked_frames[col], totals.checked_mbs);
            let mb = &buffers.mbs[col];
            let is_right = !has_left_changed
                && !has_above_changed
                && is_checked == mb.encoded.is_checked
                && (encoder.is_key || mb.trace.replay(totals.thresholds, features));
            has_left_changed = !is_right && {
                let end = col + 1;
                if let Some(above) = row.checked_sub(1).filter(|_| has_above_changed) {
                    let around = col.saturating_sub(1)..(col + 2).min(mb_cols);
                    let cols = around.start..end;
                    buffers.load_above(row, cols, around, features.predicts_mvs, &lock(&self.rows[above]));
                }
                let first_try = (buffers.modes.row(row)[col], buffers.mbs[col].contexts);
                buffers.encode(encoder, MbPosition { row, col }, is_checked, Some(totals.thresholds));
                buffers.is_in_order = false;

                let shared = &mut *lock(&self.rows[row]);
                let is_same = first_try == (buffers.modes.row(row)[col], buffers.mbs[col].contexts)
                    && buffers
                        .frame
                        .has_same_part(row, &Part::of_mbs(&(col..end)), &shared.samples);
                if !is_same {
                    buffers.share(row, col..end, shared);
                }
                !is_same
            };
            changed[col] = has_left_changed;
            let info = &buffers.modes.row(row)[col];
            encoder.commit(info, &buffers.mbs[col].encoded, totals, states, col);
        }
    }

    /// Copies what some macroblocks need from the row above.
    fn load_above(&self, row: usize, cols: Range<usize>, samples: Range<usize>, buffers: &mut RowBuffers) {
        if let Some(above) = row.checked_sub(1) {
            let has_all_lines = self.encoder.settings.features.predicts_mvs;
            buffers.load_above(row, cols, samples, has_all_lines, &lock(&self.rows[above]));
        }
    }
}

impl RowWork for ThreadedFrame<'_, '_> {
    type Buffers = RowBuffers;

    fn start(&self, row: usize, buffers: &mut RowBuffers) {
        buffers.frame.move_window(row);
        buffers.modes.move_window(row);
        buffers.tokens.clear();
        buffers.is_in_order = true;
        buffers.is_checked = false;
        buffers.error = None;
        predict::fill_left_of_row(&mut buffers.frame, row);
        match row.checked_sub(1) {
            Some(above) => {
                predict::fill_left_of_row(&mut buffers.frame, above);
                buffers.guess.clone_from(&lock(&self.rows[above]).guess);
            }
            None => {
                predict::fill_above_frame(&mut buffers.frame);
                buffers.above_contexts.fill(EdgeContext::default());
                buffers.guess.clone_from(&self.first_guess);
            }
        }
        let mbs = row * self.encoder.settings.mb_cols;
        buffers.guess.thresholds.guess_after(mbs as u32);
        let states = lock(&self.states[row]);
        buffers.unchecked_frames.copy_from_slice(states.unchecked_frames);
    }

    fn advance(&self, row: usize, cols: Range<usize>, is_first: bool, buffers: &mut RowBuffers) {
        let encoder = self.encoder;
        let end = (cols.end + 1).min(encoder.settings.mb_cols);
        if is_first {
            let in_order = &mut *lock(&self.in_order);
            let mut start = cols.start;
            if !buffers.is_checked {
                self.check(row, cols.start, in_order, buffers);
                buffers.is_checked = true;
                // The macroblocks above may have changed.
                start = start.saturating_sub(1);
            }
            // From here, nothing is a guess.
            self.load_above(row, start..cols.end, start..end, buffers);
            let states = &mut *lock(&self.states[row]);
            let InOrder { totals, changed, .. } = in_order;
            for col in cols.clone() {
                let is_checked = encoder.is_checked(buffers.unchecked_frames[col], totals.checked_mbs);
                buffers.encode(encoder, MbPosition { row, col }, is_checked, Some(totals.thresholds));
                let info = &buffers.modes.row(row)[col];
                encoder.commit(info, &buffers.mbs[col].encoded, totals, states, col);
                changed[col] = false;
            }
            buffers.guess.thresholds.clone_from(totals.thresholds);
            buffers.guess.checked_mbs = totals.checked_mbs;
        } else {
            // The samples up to the macroblock above, on the right.
            let first = if cols.start == 0 { 0 } else { cols.start + 1 };
            self.load_above(row, cols.clone(), first..end, buffers);
            for col in cols.clone() {
                let is_checked = encoder.is_checked(buffers.unchecked_frames[col], buffers.guess.checked_mbs);
                buffers.encode(encoder, MbPosition { row, col }, is_checked, None);
                buffers.guess.checked_mbs += usize::from(buffers.mbs[col].encoded.has_dot_artifact);
            }
        }
        let shared = &mut *lock(&self.rows[row]);
        buffers.share(row, cols, shared);
        shared.guess.clone_from(&buffers.guess);
    }

    fn finish(&self, row: usize, buffers: &mut RowBuffers) {
        let in_order = &mut *lock(&self.in_order);
        if !buffers.is_checked {
            self.check(row, self.encoder.settings.mb_cols, in_order, buffers);
        }
        let InOrder { totals, error, .. } = in_order;
        let tokens = &buffers.tokens;
        let result = if buffers.is_in_order {
            totals.tokens.append(tokens, 0..tokens.len())
        } else {
            let mut ranges = buffers.mbs.iter().map(|mb| mb.tokens.clone());
            ranges.try_for_each(|range| totals.tokens.append(tokens, range))
        };
        if error.is_none() {
            *error = buffers.error.take().or_else(|| result.err());
        }

        let guess = &mut lock(&self.rows[row]).guess;
        guess.thresholds.clone_from(totals.thresholds);
        guess.checked_mbs = totals.checked_mbs;
    }
}
