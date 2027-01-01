//! Choice and coding of the macroblocks predicted from another picture.

use super::distortion::{sad, satd};
use super::features::Features;
use super::lines::LineSums;
use super::macroblock::{MbKind, MbRecord, Mv, ABOVE, ABOVE_RIGHT, CORNER, LEFT};
use super::motion::{offset, Block, Buffers, FarSearch, Found, Range};
use super::picture::Picture;
use super::residual::{self, Chroma, Luma, Residual};
use super::scene::Motion;
use super::slice::SliceCoder;
use crate::common::interpolate::{copy, predict_chroma, predict_luma};

/// Below this quantizer, the background and the parts that do not move are good enough.
const GOOD_QUANTIZER: u8 = 26;
/// How much larger the quantizer of the background, or of a part that does not move, can be in the reference.
const BACKGROUND_QUANTIZER_RANGE: u8 = 3;
const STILL_QUANTIZER_RANGE: u8 = 5;
/// The difference of a chroma block of the background is at most this.
const MAX_BACKGROUND_CHROMA: i32 = 640;
/// Nobody sees a difference of the chroma below this.
const MIN_VISIBLE_CHROMA: i32 = 128;
/// Below this variance, the differences of the four blocks of a macroblock are the same.
const MIN_VARIANCE: i32 = 20;

/// What the macroblocks of a P frame use.
#[derive(Clone, Copy)]
pub(super) struct Reference<'a> {
    pub(super) picture: &'a Picture,
    /// The picture before it was encoded, or the same one.
    pub(super) original: &'a Picture,
    /// Longest vector, in samples.
    pub(super) mv_limit: i32,
    /// Differences between the sources of the 8x8 blocks, by macroblock.
    pub(super) sads: &'a [[i32; 4]],
    /// The macroblocks of the background, if they are known.
    pub(super) background: Option<&'a [bool]>,
    /// The motion of the 8x8 blocks of a screen, in raster order.
    pub(super) motion: Option<&'a [Motion]>,
    /// Whether the macroblocks that do not move are found with `motion`, without any search.
    pub(super) skip_still: bool,
    /// By how much a screen scrolled, in samples.
    pub(super) scroll: Option<[i32; 2]>,
    /// Another vector to try for the whole macroblock.
    pub(super) candidate: Option<Mv>,
    /// The search of the blocks with the same sum of samples, if it is worth it.
    pub(super) features: Option<&'a Features<'a>>,
    /// Cost above which a macroblock is searched in its column and in its row.
    pub(super) cross_threshold: u32,
}

/// The state of a slice for these macroblocks.
pub(super) struct InterState {
    /// Prediction of a skipped macroblock.
    skip_luma: Luma,
    skip_chroma: Chroma,
    residual: Residual,
    buffers: Buffers,
    range: Range,
    /// Sums of the samples of the reference.
    sums: LineSums,
    whole: Found,
    rows: [Found; 2],
    columns: [Found; 2],
    quarters: [Found; 4],
    /// The rows or the columns were made from the quarters.
    merged: bool,
    skip_sad: i32,
    /// Whether the macroblock is a copy of the same one in the reference.
    is_still: bool,
    /// Whether the reconstruction is done.
    is_done: bool,
    /// By how much the search with the features made the costs lower.
    pub(super) cost_down: u32,
}

impl InterState {
    /// Prepares the state for the next macroblock. If `rows` is there, only this number of rows of the reference can be
    /// used, from the first one of the macroblock.
    pub(super) fn start(&mut self, rows: Option<i32>) {
        self.is_done = false;
        self.merged = false;
        if let Some(rows) = rows {
            self.range.limit_rows(rows);
        }
    }

    /// Whether the macroblock can have a vector, or others near it.
    pub(super) fn can_use(&self, mv: Mv) -> bool {
        self.range.contains_block(mv)
    }

    /// The target already has the reconstruction.
    pub(super) fn set_done(&mut self) {
        self.is_done = true;
    }

    /// Whether a part of the search was not possible, so that the slice is not the expected one.
    pub(super) fn is_out_of_memory(&self) -> bool {
        self.sums.is_out_of_memory
    }
}

impl Default for InterState {
    fn default() -> Self {
        InterState {
            skip_luma: [0; 256],
            skip_chroma: [0; 128],
            residual: Residual::default(),
            buffers: Buffers::default(),
            range: Range::default(),
            sums: LineSums::default(),
            whole: Found::default(),
            rows: Default::default(),
            columns: Default::default(),
            quarters: Default::default(),
            merged: false,
            skip_sad: 0,
            is_still: false,
            is_done: false,
            cost_down: 0,
        }
    }
}

impl SliceCoder<'_> {
    /// Reads the neighbors.
    pub(super) fn start_inter(&mut self, reference: &Reference<'_>) {
        let params = self.frame.params;
        let first = self.target.first_row * params.mb_width;
        let background = reference.background.map(|background| &background[first..]);
        self.cache.read_inter(
            self.target.mbs,
            self.target.records,
            background,
            self.index,
            params.mb_width,
        );
        let size = [params.mb_width, params.mb_height];
        self.inter.range = Range::new(self.mb_position, size, reference.mv_limit);
        self.inter.is_still = false;
        self.mb.mv_16x16 = Mv::ZERO;
        self.mb.sad = self.target.mbs[self.index].sad;
    }

    /// Chooses the prediction of the macroblock, and codes it.
    pub(super) fn choose_and_code(&mut self, reference: &Reference<'_>) {
        let width = self.frame.params.mb_width;
        let is_skipped = |flag: u8, distance: usize| {
            self.cache.neighbors & flag != 0 && self.target.mbs[self.index - distance].kind == MbKind::Skip
        };
        let left = is_skipped(LEFT, 1);
        let above = is_skipped(ABOVE, width);
        let corner = is_skipped(CORNER, width + 1);
        let above_right = is_skipped(ABOVE_RIGHT, width.wrapping_sub(1));
        let try_skip = left || above || corner || above_right;
        let mut keep_skip = left && above && above_right;
        let position = self.mb_position[1] * width + self.mb_position[0];
        let record = reference.picture.records[position];
        self.inter.is_done = false;
        self.inter.merged = false;

        if let Some(background) = reference.background {
            keep_skip = keep_skip
                && !background[position - 1]
                && !background[position - width]
                && !background[position + 1 - width];
            if background[position] && self.can_be_background(reference, record) {
                self.code_background(reference);
                return;
            }
        }
        let motion = self.motion(reference);
        if reference.skip_still && self.code_still(reference, record, motion) {
            return;
        }

        let was_skipped = !reference.picture.key && matches!(record.kind, MbKind::Skip | MbKind::Background);
        let skip_cost = if was_skipped || try_skip {
            self.predict_skip(reference, record)
        } else {
            None
        };
        let expected_sad = self.cache.predicted_sad();
        let cost = match skip_cost {
            Some(_) if keep_skip => {
                self.skip();
                return;
            }
            Some(cost) => cost,
            None => self.search_16x16(reference, expected_sad),
        };
        let intra_cost = self.choose_16x16(cost);
        if intra_cost < cost {
            self.code_intra(intra_cost);
        } else if skip_cost.is_some() {
            self.skip();
        } else {
            self.code_found(reference, reference.sads[position], expected_sad, motion, cost);
        }
    }

    /// Codes the macroblock from the vector that [`search_16x16`](Self::search_16x16) found, with this cost, or divides
    /// it. `sads` has the differences between the sources of the 8x8 blocks.
    fn code_found(
        &mut self,
        reference: &Reference<'_>,
        sads: [i32; 4],
        expected_sad: i32,
        motion: [Motion; 4],
        cost: i32,
    ) {
        self.mb.kind = MbKind::Inter16x16;
        self.choose_partitions(reference, sads, expected_sad, motion, cost);
        self.refine(reference);
        self.code_prediction();
        if self.mb.kind == MbKind::Inter16x16 && self.mb.coded == 0 {
            let mv = self.mb.mvs[0];
            if self.cache.skip_mv() == mv {
                self.mb.kind = MbKind::Skip;
            }
            self.inter.is_still = mv == Mv::ZERO;
        }
    }

    /// Chooses the prediction of a macroblock of a desktop that changed, and codes it. Nothing that can be seen is
    /// skipped.
    pub(super) fn choose_changed(&mut self, reference: &Reference<'_>, sads: [i32; 4], motion: [Motion; 4]) {
        let mv = self.cache.skip_mv();
        if self.inter.range.contains_block(mv) {
            let position = self.position_in(reference.picture);
            let (luma, chroma) = (&mut self.inter.skip_luma, &mut self.inter.skip_chroma);
            predict_16x16(reference.picture, position, mv, luma, chroma);
            if residual::can_skip((&self.source_luma, &self.source_chroma), (luma, chroma), self.mb.qp) {
                self.mb.mvs = [mv; 16];
                self.mb.mv_16x16 = mv;
                self.mb.sad = sad::<16, 16>(&self.source_luma, 16, luma, 16);
                self.skip();
                return;
            }
        }
        let expected_sad = self.cache.predicted_sad();
        let cost = self.search_16x16(reference, expected_sad);
        let intra_cost = self.choose_16x16(cost);
        if intra_cost < cost {
            self.code_intra(intra_cost);
        } else {
            self.code_found(reference, sads, expected_sad, motion, cost);
        }
    }

    /// Codes a macroblock from the places where some of its 8x8 blocks are the same. Returns `false` if another
    /// prediction is probably better.
    pub(super) fn code_repeated(&mut self, reference: &Reference<'_>, vectors: [Option<Mv>; 4]) -> bool {
        let is_complete = vectors.iter().all(Option::is_some);
        if is_complete && vectors == [vectors[0]; 4] {
            self.code_copy(reference, vectors[0].unwrap_or(Mv::ZERO), true);
            return true;
        }
        let limit = if is_complete {
            i32::MAX
        } else {
            // The prediction of the 4x4 blocks is better than this one, but not always tried.
            self.choose_16x16(i32::MAX)
        };
        let mut candidates = [Mv::ZERO; 5];
        let mut count = 1;
        for mv in vectors.into_iter().flatten() {
            candidates[count] = mv;
            count += 1;
        }
        let mut cost = 0;
        for (part, vector) in vectors.into_iter().enumerate() {
            let [x, y] = [part % 2, part / 2];
            let predicted = self.cache.predicted_mv([2 * x, 2 * y], 2);
            let block = self.block(reference, [8 * x, 8 * y], predicted);
            let use_satd = self.frame.use_satd;
            let found = match vector {
                Some(mv) => block.stay::<8, 8>([i32::from(mv.x) / 4, i32::from(mv.y) / 4], use_satd),
                None => block.search::<8, 8>(&candidates[..count], None, 0, None, use_satd),
            };
            self.inter.quarters[part] = found;
            self.cache.set_mv([2 * x, 2 * y], [2, 2], found.mv);
            cost += found.cost;
            if cost >= limit {
                return false;
            }
        }
        self.mb.kind = MbKind::Inter8x8;
        self.mb.mv_16x16 = self.inter.quarters[0].mv;
        self.mb.sad = 0;
        for part in 0..4 {
            let [x, y] = [part % 2, part / 2];
            let predicted = self.cache.predicted_mv([2 * x, 2 * y], 2);
            let found = self.inter.quarters[part];
            self.place_part::<8, 8>(reference, part, [8 * x, 8 * y], predicted, found);
        }
        self.code_prediction();
        true
    }

    /// Codes a copy of a part of the reference, with or without the difference.
    pub(super) fn code_copy(&mut self, reference: &Reference<'_>, mv: Mv, with_difference: bool) {
        self.predict(reference, mv);
        self.mb.sad = 0;
        self.mb.mv_16x16 = mv;
        self.mb.mvs = [mv; 16];
        self.mb.kind = MbKind::Inter16x16;
        self.prediction.mvs[0] = self.cache.predicted_mv([0, 0], 4);
        if with_difference {
            self.code_prediction();
        } else {
            self.mb.coded = 0;
            self.mb.counts = [0; 24];
        }
        if self.mb.coded == 0 && self.cache.skip_mv() == mv {
            self.mb.kind = MbKind::Skip;
        }
    }

    /// What the next frame needs to know. Then a macroblock of the background becomes a skipped one.
    pub(super) fn record_inter(&mut self, reference: &Reference<'_>) {
        let position = self.mb_position[1] * self.frame.params.mb_width + self.mb_position[0];
        let is_new = self.mb.coded != 0 || reference.picture.key || !self.inter.is_still;
        self.target.records[self.index] = MbRecord {
            kind: self.mb.kind,
            qp: if is_new {
                self.mb.qp
            } else {
                reference.picture.records[position].qp
            },
            mv: self.mb.mv_16x16,
            skip_sad: if self.mb.kind == MbKind::Skip {
                self.inter.skip_sad
            } else {
                0
            },
        };
        if self.mb.kind == MbKind::Background {
            self.mb.kind = MbKind::Skip;
        }
    }

    /// Writes the reconstruction, if this is not already done.
    pub(super) fn reconstruct(&mut self) {
        if self.inter.is_done || self.mb.kind.is_intra() {
            return;
        }
        let [luma, cb, cr] = &mut self.target.planes;
        residual::reconstruct_inter(
            (&self.luma_prediction, &self.chroma_prediction),
            &self.inter.residual,
            self.mb.coded,
            [&mut luma[self.at[0]..], &mut cb[self.at[1]..], &mut cr[self.at[1]..]],
            self.target.strides,
        );
    }

    /// The motion of the four 8x8 blocks.
    fn motion(&self, reference: &Reference<'_>) -> [Motion; 4] {
        let Some(motion) = reference.motion.filter(|_| reference.skip_still) else {
            return [Motion::Unknown; 4];
        };
        let [x, y] = self.mb_position;
        let width = 2 * self.frame.params.mb_width;
        let at = 2 * (y * width + x);
        [motion[at], motion[at + 1], motion[at + width], motion[at + width + 1]]
    }

    /// Positions of the macroblock in the luma and the chroma of a picture.
    fn position_in(&self, picture: &Picture) -> [usize; 2] {
        picture.position(self.mb_position[0], self.mb_position[1])
    }

    /// Differences of the chroma with a picture, for a vector in whole samples.
    fn chroma_sads(&self, picture: &Picture, position: [i32; 2]) -> [i32; 2] {
        let stride = picture.strides()[1];
        let at = offset(self.position_in(picture)[1], stride, position);
        [0, 1].map(|plane| {
            let samples = &picture.planes[1 + plane].samples()[at..];
            sad::<8, 8>(&self.source_chroma[64 * plane..], 8, samples, stride)
        })
    }

    fn can_be_background(&self, reference: &Reference<'_>, record: MbRecord) -> bool {
        if record.kind.is_intra() || (record.qp > self.mb.qp + BACKGROUND_QUANTIZER_RANGE && record.qp > GOOD_QUANTIZER)
        {
            return false;
        }
        let sads = self.chroma_sads(reference.picture, [0, 0]);
        let sum = sads[0] + sads[1];
        let is_visible = |skip_sad: i32| skip_sad > MIN_VISIBLE_CHROMA && sum >= skip_sad;
        let was_better = !reference.picture.key && record.kind == MbKind::Skip && is_visible(record.skip_sad);
        !is_visible(self.cache.predicted_skip_sad())
            && !was_better
            && sads.into_iter().all(|sad| sad <= MAX_BACKGROUND_CHROMA)
    }

    /// Codes a macroblock of the background, which does not move.
    fn code_background(&mut self, reference: &Reference<'_>) {
        self.predict(reference, Mv::ZERO);
        self.mb.sad = sad::<16, 16>(&self.source_luma, 16, &self.luma_prediction, 16);
        self.mb.mv_16x16 = Mv::ZERO;
        self.mb.mvs = [Mv::ZERO; 16];
        if self.cache.skip_mv() == Mv::ZERO {
            self.mb.kind = MbKind::Background;
            self.finish_skip();
        } else {
            self.mb.kind = MbKind::Inter16x16;
            self.prediction.mvs[0] = self.cache.predicted_mv([0, 0], 4);
            self.code_prediction();
        }
        self.inter.is_still = true;
    }

    /// Codes a macroblock that is the same as in the reference, or that only scrolled. Returns `false` for others.
    fn code_still(&mut self, reference: &Reference<'_>, record: MbRecord, motion: [Motion; 4]) -> bool {
        let [x, y] = match reference.scroll {
            _ if motion == [Motion::Still; 4] => [0, 0],
            Some(scroll) if motion == [Motion::Scrolled; 4] => {
                let params = self.frame.params;
                let size = [params.mb_width, params.mb_height];
                let is_inside = |i: usize| {
                    let position = 16 * self.mb_position[i] as i32 + scroll[i];
                    (0..=16 * (size[i] as i32 - 1)).contains(&position)
                };
                if !is_inside(0) || !is_inside(1) {
                    return false;
                }
                scroll
            }
            _ => return false,
        };
        if self.chroma_sads(reference.original, [x >> 1, y >> 1]) != [0, 0] {
            return false;
        }
        let mv = Mv::new(4 * x, 4 * y);
        self.predict(reference, mv);
        self.mb.sad = sad::<16, 16>(&self.source_luma, 16, &self.luma_prediction, 16);
        self.inter.skip_sad = self.mb.sad;
        self.mb.mv_16x16 = mv;
        self.mb.mvs = [mv; 16];
        let is_good = record.qp <= self.mb.qp + STILL_QUANTIZER_RANGE || record.qp <= GOOD_QUANTIZER;
        if is_good && self.cache.skip_mv() == mv {
            self.mb.kind = MbKind::Skip;
            self.finish_skip();
            self.inter.is_still = mv == Mv::ZERO;
        } else {
            self.mb.kind = MbKind::Inter16x16;
            self.prediction.mvs[0] = self.cache.predicted_mv([0, 0], 4);
            self.code_prediction();
        }
        true
    }

    /// Predicts the whole macroblock.
    fn predict(&mut self, reference: &Reference<'_>, mv: Mv) {
        let position = self.position_in(reference.picture);
        predict_16x16(
            reference.picture,
            position,
            mv,
            &mut self.luma_prediction,
            &mut self.chroma_prediction,
        );
    }

    /// Predicts the macroblock as if it was skipped. Returns the cost if the result is good enough.
    fn predict_skip(&mut self, reference: &Reference<'_>, record: MbRecord) -> Option<i32> {
        let params = self.frame.params;
        let mv = self.cache.skip_mv();
        let size = [params.mb_width, params.mb_height];
        let is_inside = |value: i16, i: usize| {
            let position = 16 * self.mb_position[i] as i32 + i32::from(value >> 2);
            (-29..=16 * size[i] as i32 + 12).contains(&position)
        };
        if !is_inside(mv.x, 0) || !is_inside(mv.y, 1) {
            return None;
        }
        let position = self.position_in(reference.picture);
        let (luma, chroma) = (&mut self.inter.skip_luma, &mut self.inter.skip_chroma);
        predict_16x16(reference.picture, position, mv, luma, chroma);
        let luma_sad = sad::<16, 16>(&self.source_luma, 16, luma, 16);
        let total = luma_sad
            + sad::<8, 8>(&self.source_chroma, 8, chroma, 8)
            + sad::<8, 8>(&self.source_chroma[64..], 8, &chroma[64..], 8);
        let is_good = total == 0
            || total < self.cache.predicted_skip_sad()
            || (!reference.picture.key && record.kind == MbKind::Skip && total < record.skip_sad)
            || residual::can_skip((&self.source_luma, &self.source_chroma), (luma, chroma), self.mb.qp);
        if !is_good {
            return None;
        }
        self.mb.mvs = [mv; 16];
        self.mb.mv_16x16 = mv;
        self.inter.skip_sad = total;
        Some(if self.frame.use_satd {
            satd::<16, 16>(&self.source_luma, 16, luma, 16)
        } else {
            self.mb.sad = luma_sad;
            luma_sad
        })
    }

    /// Skips the macroblock, with the prediction of [`predict_skip`](Self::predict_skip).
    fn skip(&mut self) {
        self.luma_prediction = self.inter.skip_luma;
        self.chroma_prediction = self.inter.skip_chroma;
        self.mb.kind = MbKind::Skip;
        self.finish_skip();
        self.inter.is_still = self.mb.mvs[0] == Mv::ZERO;
    }

    fn finish_skip(&mut self) {
        self.mb.coded = 0;
        self.mb.counts = [0; 24];
        self.mb.set_qp(self.last_qp);
        self.reconstruct();
        self.inter.is_done = true;
    }

    /// Codes the difference with the prediction.
    fn code_prediction(&mut self) {
        residual::code_inter(
            (&self.source_luma, &self.source_chroma),
            (&self.luma_prediction, &self.chroma_prediction),
            &mut self.mb,
            &mut self.levels,
            &mut self.inter.residual,
        );
    }

    /// The block at the column `x` and the row `y` of the macroblock.
    fn block<'b>(&'b self, reference: &Reference<'b>, at: [usize; 2], predicted: Mv) -> Block<'b> {
        let range = self.inter.range;
        block(
            &self.source_luma,
            reference,
            self.mb_position,
            at,
            range,
            self.lambda,
            predicted,
        )
    }

    /// Searches the vector of the whole macroblock. Returns its cost.
    fn search_16x16(&mut self, reference: &Reference<'_>, expected_sad: i32) -> i32 {
        let params = self.frame.params;
        let (width, neighbors) = (params.mb_width, self.cache.neighbors);
        let mut candidates = [Mv::ZERO; 6];
        let mut count = 1;
        let mut add = |mv: Mv| {
            candidates[count] = mv;
            count += 1;
        };
        if neighbors & LEFT != 0 {
            add(self.target.mbs[self.index - 1].mv_16x16);
        }
        if neighbors & ABOVE != 0 {
            add(self.target.mbs[self.index - width].mv_16x16);
        }
        if !reference.picture.key {
            let [x, y] = self.mb_position;
            let records = &reference.picture.records[y * width + x..];
            if x + 1 < width {
                add(records[1].mv);
            }
            if y + 1 < params.mb_height {
                add(records[width].mv);
            }
        }
        if let Some(mv) = reference.candidate {
            add(mv);
        }
        let mut sums = std::mem::take(&mut self.inter.sums);
        let mut unused = 0;
        let far = params.screen.then_some(FarSearch {
            threshold: reference.cross_threshold,
            features: None,
            plane: &reference.picture.planes[0],
            sums: &mut sums,
            cost_down: &mut unused,
        });
        let block = self.block(reference, [0, 0], self.cache.predicted_mv([0, 0], 4));
        let found = block.search::<16, 16>(&candidates[..count], None, expected_sad, far, self.frame.use_satd);
        self.inter.sums = sums;
        self.inter.whole = found;
        self.mb.mv_16x16 = found.mv;
        found.cost
    }

    /// Searches the vectors of two blocks of 16x8. Returns their cost.
    fn search_16x8(&mut self, reference: &Reference<'_>, expected_sad: i32) -> i32 {
        let mut cost = 0;
        for part in 0..2 {
            let predicted = self.cache.predicted_mv_16x8(part);
            let block = self.block(reference, [0, 8 * part], predicted);
            let use_satd = self.frame.use_satd;
            let found = block.search::<16, 8>(&[Mv::ZERO], None, expected_sad >> 1, None, use_satd);
            self.inter.rows[part] = found;
            self.cache.set_mv([0, 2 * part], [4, 2], found.mv);
            cost += found.cost;
        }
        cost
    }

    /// Searches the vectors of two blocks of 8x16. Returns their cost.
    fn search_8x16(&mut self, reference: &Reference<'_>, expected_sad: i32) -> i32 {
        let mut cost = 0;
        for part in 0..2 {
            let predicted = self.cache.predicted_mv_8x16(part);
            let block = self.block(reference, [8 * part, 0], predicted);
            let use_satd = self.frame.use_satd;
            let found = block.search::<8, 16>(&[Mv::ZERO], None, expected_sad >> 1, None, use_satd);
            self.inter.columns[part] = found;
            self.cache.set_mv([2 * part, 0], [2, 4], found.mv);
            cost += found.cost;
        }
        cost
    }

    /// Searches the vectors of four blocks of 8x8. Returns their cost.
    fn search_8x8(&mut self, reference: &Reference<'_>, expected_sad: i32, motion: [Motion; 4]) -> i32 {
        let mut cost = 0;
        let mut sums = std::mem::take(&mut self.inter.sums);
        for (part, motion) in motion.into_iter().enumerate() {
            let [x, y] = [part % 2, part / 2];
            let predicted = self.cache.predicted_mv([2 * x, 2 * y], 2);
            let block = self.block(reference, [8 * x, 8 * y], predicted);
            let use_satd = self.frame.use_satd;
            let scroll = reference.scroll.unwrap_or([0, 0]);
            let found = match motion {
                Motion::Still => block.stay::<8, 8>([0, 0], use_satd),
                Motion::Scrolled => block.stay::<8, 8>(scroll, use_satd),
                Motion::Unknown => {
                    let mut cost_down = self.inter.cost_down;
                    let far = reference.features.map(|features| FarSearch {
                        threshold: features.threshold,
                        features: Some(features),
                        plane: &reference.picture.planes[0],
                        sums: &mut sums,
                        cost_down: &mut cost_down,
                    });
                    let found = block.search::<8, 8>(
                        &[Mv::ZERO],
                        // openh264 compares with the cost of the last search.
                        Some((scroll, self.inter.quarters[part].sad_cost)),
                        expected_sad >> 2,
                        far,
                        use_satd,
                    );
                    self.inter.cost_down = cost_down;
                    found
                }
            };
            self.inter.quarters[part] = found;
            self.cache.set_mv([2 * x, 2 * y], [2, 2], found.mv);
            cost += found.cost;
        }
        self.inter.sums = sums;
        cost
    }

    /// Chooses how to divide the macroblock, compared with a single vector whose cost is `cost`.
    fn choose_partitions(
        &mut self,
        reference: &Reference<'_>,
        sads: [i32; 4],
        expected_sad: i32,
        motion: [Motion; 4],
        cost: i32,
    ) {
        let is_screen = self.frame.params.screen;
        if is_screen || !self.frame.use_satd {
            let shape = shape(sads);
            let (kind, new_cost) = match shape {
                0b1111 => return,
                0b0011 | 0b1100 if !is_screen => (MbKind::Inter16x8, self.search_16x8(reference, expected_sad)),
                0b0101 | 0b1010 if !is_screen => (MbKind::Inter8x16, self.search_8x16(reference, expected_sad)),
                _ => (MbKind::Inter8x8, self.search_8x8(reference, expected_sad, motion)),
            };
            if new_cost >= cost {
                return;
            }
            self.mb.kind = kind;
            if is_screen {
                self.merge_partitions();
                return;
            }
            if matches!(shape, 0b0011 | 0b1100 | 0b0101 | 0b1010 | 0b0110 | 0b1001) {
                return;
            }
            self.compare_halves(reference, expected_sad, new_cost);
        } else {
            let new_cost = self.search_8x8(reference, expected_sad, motion);
            if new_cost < cost {
                self.mb.kind = MbKind::Inter8x8;
                self.compare_halves(reference, expected_sad, new_cost);
            }
        }
    }

    /// Compares two blocks of 16x8 or 8x16 with the four blocks of 8x8, whose cost is `cost`.
    fn compare_halves(&mut self, reference: &Reference<'_>, expected_sad: i32, cost: i32) {
        let rows_cost = self.search_16x8(reference, expected_sad);
        if rows_cost <= cost {
            self.mb.kind = MbKind::Inter16x8;
        }
        if self.search_8x16(reference, expected_sad) <= cost.min(rows_cost) {
            self.mb.kind = MbKind::Inter8x16;
        }
    }

    /// Replaces the 8x8 blocks with the same vectors by two blocks of 16x8 or 8x16.
    fn merge_partitions(&mut self) {
        let [a, b, c, d] = self.inter.quarters;
        let merge = |a: Found, b: Found| Found {
            sad_cost: a.sad_cost.wrapping_add(b.sad_cost),
            cost: a.cost + b.cost,
            ..a
        };
        let rows = a.mv == b.mv && c.mv == d.mv;
        let columns = a.mv == c.mv && b.mv == d.mv;
        if rows && !columns {
            self.mb.kind = MbKind::Inter16x8;
            self.inter.rows = [merge(a, b), merge(c, d)];
        } else if columns && !rows {
            self.mb.kind = MbKind::Inter8x16;
            self.inter.columns = [merge(a, c), merge(b, d)];
        }
        self.inter.merged = rows != columns;
    }

    /// Finds the fractions of the vectors, and makes the prediction.
    fn refine(&mut self, reference: &Reference<'_>) {
        self.mb.sad = 0;
        match self.mb.kind {
            MbKind::Inter16x8 => {
                for part in 0..2 {
                    let predicted = self.cache.predicted_mv_16x8(part);
                    let (at, found) = ([0, 8 * part], self.inter.rows[part]);
                    if self.inter.merged {
                        // openh264 then only compares the first 8x8 block.
                        self.refine_part::<16, 8, 8, 8>(reference, part, at, predicted, found);
                    } else {
                        self.refine_part::<16, 8, 16, 8>(reference, part, at, predicted, found);
                    }
                }
            }
            MbKind::Inter8x16 => {
                for part in 0..2 {
                    let predicted = self.cache.predicted_mv_8x16(part);
                    let (at, found) = ([8 * part, 0], self.inter.columns[part]);
                    if self.inter.merged {
                        self.refine_part::<8, 16, 8, 8>(reference, part, at, predicted, found);
                    } else {
                        self.refine_part::<8, 16, 8, 16>(reference, part, at, predicted, found);
                    }
                }
            }
            MbKind::Inter8x8 => {
                for part in 0..4 {
                    let [x, y] = [part % 2, part / 2];
                    let predicted = self.cache.predicted_mv([2 * x, 2 * y], 2);
                    let found = self.inter.quarters[part];
                    self.refine_part::<8, 8, 8, 8>(reference, part, [8 * x, 8 * y], predicted, found);
                }
            }
            _ => {
                let predicted = self.cache.predicted_mv([0, 0], 4);
                self.refine_part::<16, 16, 16, 16>(reference, 0, [0, 0], predicted, self.inter.whole);
                let chroma = &self.chroma_prediction;
                self.inter.skip_sad = sad::<16, 16>(&self.source_luma, 16, &self.luma_prediction, 16)
                    + sad::<8, 8>(&self.source_chroma, 8, chroma, 8)
                    + sad::<8, 8>(&self.source_chroma[64..], 8, &chroma[64..], 8);
            }
        }
    }

    fn refine_part<const W: usize, const H: usize, const CW: usize, const CH: usize>(
        &mut self,
        reference: &Reference<'_>,
        part: usize,
        [x, y]: [usize; 2],
        predicted: Mv,
        mut found: Found,
    ) {
        let range = self.inter.range;
        block(
            &self.source_luma,
            reference,
            self.mb_position,
            [x, y],
            range,
            self.lambda,
            predicted,
        )
        .refine::<W, H, CW, CH>(
            &mut found,
            self.frame.use_satd,
            &mut self.inter.buffers,
            &mut self.luma_prediction[16 * y + x..],
        );

        self.use_vector::<W, H>(reference, part, [x, y], predicted, found);
    }

    /// Predicts a part of the macroblock with a vector in whole samples.
    fn place_part<const W: usize, const H: usize>(
        &mut self,
        reference: &Reference<'_>,
        part: usize,
        [x, y]: [usize; 2],
        predicted: Mv,
        found: Found,
    ) {
        let plane = &reference.picture.planes[0];
        let start = self.position_in(reference.picture)[0] + y * plane.stride() + x;
        let start = offset(
            start,
            plane.stride(),
            [i32::from(found.mv.x) / 4, i32::from(found.mv.y) / 4],
        );
        let out = &mut self.luma_prediction[16 * y + x..];
        copy(&plane.samples()[start..], plane.stride(), out, 16, [W, H]);
        self.use_vector::<W, H>(reference, part, [x, y], predicted, found);
    }

    /// Keeps the vector of a part of the macroblock, and predicts its chroma.
    fn use_vector<const W: usize, const H: usize>(
        &mut self,
        reference: &Reference<'_>,
        part: usize,
        [x, y]: [usize; 2],
        predicted: Mv,
        found: Found,
    ) {
        self.prediction.mvs[part] = predicted;
        self.mb.sad = self.mb.sad.wrapping_add(found.sad_cost as i32);
        let (column, row, columns, rows) = (x / 4, y / 4, W / 4, H / 4);
        self.cache.set_mv([column, row], [columns, rows], found.mv);
        for mvs in self.mb.mvs[4 * row..].chunks_mut(4).take(rows) {
            mvs[column..column + columns].fill(found.mv);
        }
        let position = self.position_in(reference.picture)[1];
        predict_chroma_part(
            reference.picture,
            position,
            [x / 2, y / 2],
            found.mv,
            &mut self.chroma_prediction,
            [W / 2, H / 2],
        );
    }
}

fn block<'a>(
    source: &'a Luma,
    reference: &Reference<'a>,
    mb_position: [usize; 2],
    [x, y]: [usize; 2],
    range: Range,
    lambda: i32,
    predicted: Mv,
) -> Block<'a> {
    let plane = &reference.picture.planes[0];
    let (column, row) = (16 * mb_position[0] + x, 16 * mb_position[1] + y);
    Block {
        source: &source[16 * y + x..],
        reference: plane.samples(),
        stride: plane.stride(),
        at: plane.position(column, row),
        position: [column as i32, row as i32],
        range,
        lambda,
        predicted,
    }
}

/// The blocks with a larger difference than the average: 8, 4, 2 and 1 in raster order. If all the differences are
/// close, this is 15.
fn shape(sads: [i32; 4]) -> u8 {
    let average = sads.iter().sum::<i32>() >> 2;
    let variance: i32 = sads
        .iter()
        .map(|sad| (sad >> 6) - (average >> 6))
        .map(|difference| difference * difference)
        .sum();
    if variance < MIN_VARIANCE {
        return 0b1111;
    }
    sads.iter().fold(0, |shape, &sad| shape << 1 | u8::from(sad > average))
}

/// Predicts a macroblock with a single vector. `position` is the one of the macroblock in the picture.
fn predict_16x16(picture: &Picture, position: [usize; 2], mv: Mv, luma: &mut Luma, chroma: &mut Chroma) {
    let plane = &picture.planes[0];
    let at = offset(
        position[0],
        plane.stride(),
        [i32::from(mv.x >> 2), i32::from(mv.y >> 2)],
    );
    let fraction = [(mv.x & 3) as u8, (mv.y & 3) as u8];
    predict_luma(plane.samples(), at, plane.stride(), luma, 16, fraction, [16, 16]);
    predict_chroma_part(picture, position[1], [0, 0], mv, chroma, [8, 8]);
}

/// Predicts the chroma at the column `x` and the row `y` of a macroblock.
fn predict_chroma_part(
    picture: &Picture,
    position: usize,
    [x, y]: [usize; 2],
    mv: Mv,
    out: &mut Chroma,
    size: [usize; 2],
) {
    let stride = picture.strides()[1];
    let whole = [i32::from(mv.x >> 3), i32::from(mv.y >> 3)];
    let at = offset(position + y * stride + x, stride, whole);
    let fraction = [(mv.x & 7) as u8, (mv.y & 7) as u8];
    for (plane, out) in picture.planes[1..].iter().zip(out.chunks_exact_mut(64)) {
        predict_chroma(plane.samples(), at, stride, &mut out[8 * y + x..], 8, fraction, size);
    }
}

/// Copies the macroblocks of the background from `reference` to `source`, so that they do not change slowly.
pub(super) fn keep_background(source: &mut Picture, reference: &Picture, records: &[MbRecord], width: usize) {
    for (index, _) in records
        .iter()
        .enumerate()
        .filter(|(_, record)| record.kind == MbKind::Background)
    {
        let position = source.position(index % width, index / width);
        for (p, (to, from)) in source.planes.iter_mut().zip(&reference.planes).enumerate() {
            let (at, size) = if p == 0 { (position[0], 16) } else { (position[1], 8) };
            let stride = to.stride();
            copy(
                &from.samples()[at..],
                stride,
                &mut to.samples_mut()[at..],
                stride,
                [size, size],
            );
        }
    }
}
