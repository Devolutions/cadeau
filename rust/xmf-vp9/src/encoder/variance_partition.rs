//! Divides the superblocks where their difference from the last frame is not uniform (`choose_partitioning` in
//! `vp9_encodeframe.c`).

use std::collections::TryReserveError;
use std::ops::Range;

use super::block::BILINEAR;
use super::block::{PARTITION_HORIZONTAL, PARTITION_VERTICAL};
use super::dsp::{average, by_width, difference_range, differences, sad as sad_of, View};
use super::motion::Search;
use super::picture::try_filled;
use super::quantize::ac_quant;
use super::speed::{Speed, SpeedFeatures, BLOCK_32X32, BLOCK_4X4};
use super::tile::{SourceChange, Superblock, TileCoder};
use crate::codec::frame::Mv;
use crate::codec::tables::{
    BLOCK_16X16, BLOCK_64X64, BLOCK_8X8, LAST_FRAME, NUM_8X8_HIGH, NUM_8X8_WIDE, SUBSIZE_LOOKUP,
};

/// What decides whether a block is uniform enough.
#[derive(Clone, Copy, Debug, Default)]
pub struct PartitionThresholds {
    /// Largest variances of the blocks of 64x64, 32x32 and 16x16 samples.
    pub variances: [i64; 3],
    /// Under this sum of absolute differences, a superblock is never divided.
    pub sad: u32,
    /// Under this one, it can be divided like in the last frame.
    pub copy: u32,
    /// Largest difference between the ranges of the quarters of a 16x16 block.
    pub range: i32,
}

/// What the thresholds depend on.
#[derive(Clone, Copy, Debug)]
pub struct ThresholdConditions {
    pub qindex: i32,
    pub average_inter_qindex: i32,
    pub is_scene_change: bool,
    pub width: usize,
    pub height: usize,
}

/// Changes of a superblock under this sum of absolute differences do not count.
const STEADY_SAD: u32 = 12_000;

/// Number of frames that can have the same blocks without a new measure.
const MAX_COPIES: u8 = 4;

/// What the fastest preset remembers of the superblocks of a tile from one frame to the next.
#[derive(Clone, Debug, Default)]
pub struct SuperblockHistory {
    /// The first superblock of a row of the tile, and their number.
    first: usize,
    columns: usize,
    /// The sizes of the blocks the last time that they were measured, for each 8x8 samples.
    sizes: Vec<u8>,
    /// For each superblock, how many frames took these sizes.
    copies: Vec<u8>,
    /// For each superblock, for how many frames it has changed little.
    steady_frames: Vec<u8>,
    /// Whether the last block that started at a position had no coefficients, for the current frame and for the one
    /// before it. A frame starts with the flags of the frame before the last one.
    skips: [Vec<bool>; 2],
}

impl SuperblockHistory {
    /// For a tile with these numbers of rows and columns of 8x8 samples.
    pub fn new(rows: usize, tile: &Range<usize>) -> Result<Self, TryReserveError> {
        let columns = tile.len();
        let superblocks = rows.div_ceil(8) * columns.div_ceil(8);
        Ok(SuperblockHistory {
            first: tile.start / 8,
            columns: columns.div_ceil(8),
            sizes: try_filled(BLOCK_4X4, rows * columns)?,
            copies: try_filled(0, superblocks)?,
            steady_frames: try_filled(0, superblocks)?,
            skips: [try_filled(false, rows * columns)?, try_filled(false, rows * columns)?],
        })
    }

    pub fn start_key_frame(&mut self) {
        self.skips[1].fill(false);
    }

    pub fn finish_frame(&mut self) {
        self.skips.swap(0, 1);
    }

    /// The flag of the last block at a position. The estimates see it until a block is coded.
    pub fn old_skip(&self, position: usize) -> bool {
        self.skips[0][position]
    }

    pub fn set_skip(&mut self, position: usize, skip: bool) {
        self.skips[0][position] = skip;
    }

    /// Number of the superblock at a position.
    #[inline]
    fn index(&self, row: usize, column: usize) -> usize {
        row / 8 * self.columns + column / 8 - self.first
    }

    /// For how many frames the superblock at a position has changed little.
    pub fn steady_frames(&self, row: usize, column: usize) -> u8 {
        self.steady_frames[self.index(row, column)]
    }
}

fn is_small(width: usize, height: usize) -> bool {
    width <= 352 && height <= 288
}

impl PartitionThresholds {
    /// The thresholds of an inter frame. `keeps_average` is for the superblocks that only change around their average.
    pub fn new(features: &SpeedFeatures, conditions: &ThresholdConditions, keeps_average: bool) -> Self {
        let ThresholdConditions {
            qindex, width, height, ..
        } = *conditions;
        let step = ac_quant(qindex);
        let is_fastest = features.speed == Speed::Nine;
        let mut base = features.partition_threshold_factor * i64::from(step);
        if is_fastest && ((width <= 640 && height <= 480) || keeps_average) {
            base = (5 * base) >> 2;
        }
        let is_large = !is_fastest && width >= 1280 && height >= 720;
        let mut variances = [base, 0, base << (features.speed.number() + u32::from(is_large))];
        if is_small(width, height) {
            let shift = match conditions.average_inter_qindex {
                221.. => 5,
                201.. => 4,
                _ => 3,
            };
            variances = [base >> 3, base >> 1, base << shift];
        } else if width < 1280 && height < 720 {
            variances[1] = (5 * base) >> 2;
        } else if width < 1920 && height < 1080 {
            variances[1] = base << 1;
        } else {
            variances[1] = (5 * base) >> 1;
        }
        if features.no_16x16_partition {
            variances[2] = i64::MAX;
        }
        let sad = if conditions.is_scene_change {
            0
        } else if is_small(width, height) {
            10
        } else {
            (step * 2).max(1000) as u32
        };
        let copy = if conditions.is_scene_change {
            0
        } else if width <= 640 && height <= 360 {
            8000
        } else {
            (step * 8).max(8000) as u32
        };
        PartitionThresholds {
            variances,
            sad,
            copy,
            range: if is_fastest { i32::MAX } else { 15 + (qindex >> 3) },
        }
    }
}

/// Sums over some averages.
#[derive(Clone, Copy, Debug, Default)]
struct Moments {
    squares: u32,
    sum: i32,
    count_log2: u32,
}

impl Moments {
    fn of(difference: i32) -> Self {
        Moments {
            squares: (difference * difference) as u32,
            sum: difference,
            count_log2: 0,
        }
    }

    fn join(a: &Self, b: &Self) -> Self {
        Moments {
            squares: a.squares.wrapping_add(b.squares),
            sum: a.sum + b.sum,
            count_log2: a.count_log2 + 1,
        }
    }

    fn join_all([a, b, c, d]: &[Self; 4]) -> Self {
        Self::join(&Self::join(a, b), &Self::join(c, d))
    }

    fn variance(&self) -> i64 {
        let mean = ((i64::from(self.sum) * i64::from(self.sum)) >> self.count_log2) as u32;
        let variance = self.squares.wrapping_sub(mean).wrapping_mul(256) >> self.count_log2;
        i64::from(variance as i32)
    }
}

/// Differences of the averages of the 4x4 or 8x8 blocks of a square.
struct Averages<'a> {
    source: View<'a>,
    /// Nothing for a key frame, which compares with gray.
    prediction: Option<View<'a>>,
    /// Size of the part that is inside the frame.
    visible: [usize; 2],
}

impl Averages<'_> {
    fn quarters<const W: usize>(&self, x: usize, y: usize) -> [Moments; 4] {
        std::array::from_fn(|i| {
            let (x, y) = (x + i % 2 * W, y + i / 2 * W);
            if x < self.visible[0] && y < self.visible[1] {
                let average = |samples: View<'_>| average::<W>(samples.at(x, y));
                Moments::of(average(self.source) - self.prediction.map_or(128, average))
            } else {
                Moments::default()
            }
        })
    }

    /// Difference between the largest and the smallest range of the quarters of a 16x16 block.
    fn range(&self, x: usize, y: usize) -> i32 {
        let Some(prediction) = self.prediction else { return 0 };
        let (mut smallest, mut largest) = (255, 0);
        for i in 0..4 {
            let (x, y) = (x + i % 2 * 8, y + i / 2 * 8);
            if x < self.visible[0] && y < self.visible[1] {
                let range = difference_range(self.source.at(x, y), prediction.at(x, y));
                smallest = smallest.min(range);
                largest = largest.max(range);
            }
        }
        largest - smallest
    }
}

/// A 32x32 block with its parts.
#[derive(Clone, Copy, Default)]
struct Quarter {
    must_split: bool,
    parts: [Moments; 4],
    /// Whether to split each of the 16x16 blocks, and their variances.
    splits: [(bool, i64); 4],
}

impl TileCoder<'_> {
    /// Sets the sizes of the blocks of a superblock in the grid of the modes.
    pub fn divide_superblock(&mut self, row: usize, column: usize) {
        self.set_block(row, column, BLOCK_64X64);
        self.compare_sources();
        self.superblock.is_static = matches!(self.superblock.change, Some(SourceChange::None | SourceChange::Low));
        let must_split = self.must_split_superblock();
        if self.superblock.is_static && !must_split && self.copy_partition() {
            self.superblock.vector = Some(Mv::ZERO);
            return;
        }
        let mut thresholds = self.frame.partition_thresholds[usize::from(self.superblock.keeps_average)];
        if must_split {
            thresholds.variances[1] = (3 * thresholds.variances[1]) >> 2;
        }
        let sad = self.predict_superblock(&mut thresholds);
        let fits_half = self.is_inside(row + 4, column + 4);
        if sad < thresholds.sad && fits_half {
            self.set_size(row, column, BLOCK_64X64);
            self.remember_partition();
            return;
        }
        if sad < thresholds.copy && self.copy_partition() {
            return;
        }
        self.divide_by_variance(&thresholds, must_split);
        self.remember_partition();
    }

    /// Sets the sizes of the blocks from the differences between the source and a prediction.
    fn divide_by_variance(&mut self, thresholds: &PartitionThresholds, mut must_split: bool) {
        let (row, column) = (self.block.row, self.block.column);
        let [columns, rows] = self.block.visible;
        let averages = Averages {
            source: self.source(0),
            prediction: Some(self.output(0)),
            visible: [4 * columns, 4 * rows],
        };
        let is_small = {
            let plane = &self.frame.source.planes[0];
            is_small(plane.crop_width, plane.crop_height)
        };
        let quarters: [Quarter; 4] =
            std::array::from_fn(|i| divide_quarter(&averages, i % 2 * 32, i / 2 * 32, thresholds, is_small));
        must_split |= quarters.iter().any(|quarter| quarter.must_split);

        let parts = quarters.map(|quarter| Moments::join_all(&quarter.parts));
        if !must_split {
            let variances = parts.map(|part| part.variance());
            let largest = variances.iter().fold(0, |a, &b| a.max(b));
            let smallest = variances.iter().fold(i64::from(i32::MAX), |a, &b| a.min(b));
            let limit = thresholds.variances[0];
            must_split = largest - smallest > 3 * (limit >> 3) && largest > limit >> 1;
        }
        let fits = row + 8 <= self.modes.rows && column + 8 <= self.modes.columns;
        if fits && !must_split && self.accept_size(row, column, BLOCK_64X64, &parts, thresholds.variances[0]) {
            return;
        }
        for (i, quarter) in quarters.iter().enumerate() {
            let (row, column) = (row + i / 2 * 4, column + i % 2 * 4);
            let limit = thresholds.variances[1];
            if !quarter.must_split && self.accept_size(row, column, BLOCK_32X32, &quarter.parts, limit) {
                continue;
            }
            for (i, &(must_split, variance)) in quarter.splits.iter().enumerate() {
                let (row, column) = (row + i / 2 * 2, column + i % 2 * 2);
                if !must_split && self.is_inside(row + 1, column + 1) && variance < thresholds.variances[2] {
                    self.set_size(row, column, BLOCK_16X16);
                } else {
                    for i in 0..4 {
                        self.set_size(row + i / 2, column + i % 2, BLOCK_8X8);
                    }
                }
            }
        }
    }

    /// Like [`divide_superblock`](Self::divide_superblock), for a key frame.
    pub fn divide_key_superblock(&mut self, row: usize, column: usize) {
        self.set_block(row, column, BLOCK_64X64);
        self.compare_sources();
        let base = 20 * i64::from(self.frame.quantizer.steps()[1]);
        let limits = [
            if self.must_split_superblock() {
                (3 * (base >> 2)) >> 2
            } else {
                base >> 2
            },
            base >> 2,
            base << 2,
        ];
        let [columns, rows] = self.block.visible;
        let blocks: [[[Moments; 4]; 4]; 4] = {
            let averages = Averages {
                source: self.source(0),
                prediction: None,
                visible: [4 * columns, 4 * rows],
            };
            std::array::from_fn(|i| {
                std::array::from_fn(|j| {
                    let (x, y) = (i % 2 * 32 + j % 2 * 16, i / 2 * 32 + j / 2 * 16);
                    std::array::from_fn(|k| Moments::join_all(&averages.quarters::<4>(x + k % 2 * 8, y + k / 2 * 8)))
                })
            })
        };
        for (i, quarters) in blocks.iter().enumerate() {
            let (row, column) = (row + i / 2 * 4, column + i % 2 * 4);
            let parts = quarters.map(|quarter| Moments::join_all(&quarter));
            let must_split = parts.map(|part| part.variance() > limits[1]);
            if !must_split.contains(&true)
                && Moments::join_all(&parts).variance() <= limits[0]
                && self.accept_size(row, column, BLOCK_32X32, &parts, limits[0])
            {
                continue;
            }
            for (i, parts) in quarters.iter().enumerate() {
                let (row, column) = (row + i / 2 * 2, column + i % 2 * 2);
                if !must_split[i] && self.accept_size(row, column, BLOCK_16X16, parts, limits[1]) {
                    continue;
                }
                for (i, part) in parts.iter().enumerate() {
                    let size = if part.variance() < limits[2] {
                        BLOCK_8X8
                    } else {
                        BLOCK_4X4
                    };
                    self.set_size(row + i / 2, column + i % 2, size);
                }
            }
        }
    }

    /// Whether a superblock cannot be a single block, unless its prediction is almost perfect.
    fn must_split_superblock(&self) -> bool {
        self.frame.is_scene_change || matches!(self.superblock.change, Some(change) if change != SourceChange::None)
    }

    /// Forgets the last superblock, and finds how much the source of this one changed since the last frame.
    pub fn compare_sources(&mut self) {
        self.superblock = Superblock::default();
        self.block.predicted = [None; 3];
        let frame = self.frame;
        let Some(last) = frame.last_source.filter(|_| frame.features.is_estimating) else {
            return;
        };
        let (x, y) = self.block.origin(0);
        let last = View::of(&last.planes[0], x, y);
        let sad = sad_of::<64>(self.source(0), last, 64);
        let change = match sad {
            0 => SourceChange::None,
            1..=9_999 => SourceChange::Low,
            10_000..=20_000 => SourceChange::High,
            _ => SourceChange::VeryHigh,
        };
        self.superblock.change = Some(change);
        if frame.features.speed == Speed::Nine {
            self.superblock.keeps_average = match change {
                SourceChange::None => true,
                SourceChange::VeryHigh => false,
                SourceChange::Low | SourceChange::High => {
                    let (_, sum) = differences(self.source(0), last, 64, 64);
                    (i64::from(sum) * i64::from(sum)) >> 12 < 25
                }
            };
            let index = self.history.index(self.block.row, self.block.column);
            let steady_frames = &mut self.history.steady_frames[index];
            *steady_frames = if sad < STEADY_SAD {
                steady_frames.saturating_add(1)
            } else {
                0
            };
        }
    }

    /// Divides the superblock like the last time that it was measured, unless this was too long ago.
    fn copy_partition(&mut self) -> bool {
        let frame = self.frame;
        let (row, column) = (self.block.row, self.block.column);
        let index = self.history.index(row, column);
        if !frame.features.copies_partition || frame.frames_since_key <= 1 || self.history.copies[index] >= MAX_COPIES {
            return false;
        }
        self.history.copies[index] += 1;
        let width = 8.min(self.modes.columns - column);
        for row in row..(row + 8).min(self.modes.rows) {
            let start = self.modes.index(row, column);
            let cells = start..start + width;
            for (mode, &size) in self.modes.modes[cells.clone()]
                .iter_mut()
                .zip(&self.history.sizes[cells])
            {
                // A superblock that was never measured only has the smallest blocks.
                mode.size = size.max(BLOCK_8X8);
            }
        }
        true
    }

    /// Keeps the sizes of the blocks of the superblock for the next frames.
    fn remember_partition(&mut self) {
        if !self.frame.features.copies_partition {
            return;
        }
        let (row, column) = (self.block.row, self.block.column);
        let index = self.history.index(row, column);
        self.history.copies[index] = 0;
        let width = 8.min(self.modes.columns - column);
        for row in row..(row + 8).min(self.modes.rows) {
            let start = self.modes.index(row, column);
            let cells = start..start + width;
            for (mode, size) in self.modes.modes[cells.clone()]
                .iter()
                .zip(&mut self.history.sizes[cells])
            {
                *size = mode.size;
            }
        }
    }

    /// Compares the part of a superblock that is mostly inside the frame with a reference.
    pub fn whole_search(&self, reference: usize) -> Search<'_> {
        let (row, column) = (self.block.row, self.block.column);
        let size = BLOCK_32X32 + 2 * u8::from(column + 4 < self.modes.columns) + u8::from(row + 4 < self.modes.rows);
        Search {
            source: self.source(0),
            reference: &self.frame.references[reference].planes[0],
            origin: [row * 8, column * 8],
            width: 8 * usize::from(NUM_8X8_WIDE[usize::from(size)]),
            height: 8 * usize::from(NUM_8X8_HIGH[usize::from(size)]),
            limits: self.search_limits(),
            costs: &self.frame.motion,
            center: Mv::ZERO,
        }
    }

    /// Predicts a superblock from the last or the golden frame, and returns the sum of the absolute differences of its
    /// luma.
    fn predict_superblock(&mut self, thresholds: &mut PartitionThresholds) -> u32 {
        let frame = self.frame;
        let (width, height) = {
            let search = self.whole_search(0);
            (search.width, search.height)
        };
        let is_fastest = frame.features.speed == Speed::Nine;
        let has_golden = !is_fastest && frame.uses[1] && !std::ptr::eq(frame.references[0], frame.references[1]);
        let golden_sad = if has_golden {
            self.whole_search(1).sad([0, 0])
        } else {
            u32::MAX
        };
        let change = self.superblock.change;
        let is_searched = !is_fastest || change == Some(SourceChange::VeryHigh);
        let (vector, mut sad) = if is_searched {
            self.whole_search(0).estimate()
        } else {
            (Mv::ZERO, self.whole_search(0).sad([0, 0]))
        };
        if is_fastest && is_searched {
            self.superblock.vector = Some(vector);
        }
        let plane = &frame.source.planes[0];
        if !is_fastest && change == Some(SourceChange::VeryHigh) {
            thresholds.range <<= 1;
        }
        if frame.has_motion
            && change != Some(SourceChange::None)
            && plane.crop_width > 640
            && plane.crop_height > 480
            && sad < 100_000
        {
            // Scrolling.
            let (rows, columns) = (vector.row().unsigned_abs(), vector.col().unsigned_abs());
            if (rows >= 48 && columns <= 8) || (columns >= 48 && rows <= 8) {
                thresholds.range = i32::MAX;
                thresholds.variances[2] = i64::MAX;
            }
        }
        self.mode.size = BLOCK_64X64;
        self.mode.filter = BILINEAR;
        if golden_sad < sad {
            self.mode.reference = LAST_FRAME + 1;
            self.mode.mv = Mv::ZERO;
            sad = golden_sad;
        } else {
            self.mode.reference = LAST_FRAME;
            self.mode.mv = vector;
            self.best_vectors[0] = Some(vector);
        }
        if !frame.features.is_estimating {
            self.predict_inter(0..1);
            return sad;
        }
        self.predict_inter(0..3);
        self.superblock.predicted = self.block.predicted;
        if is_fastest && i64::from(sad) > frame.partition_thresholds[0].variances[1] {
            return sad;
        }
        // The estimates only look at the chroma where it changes more than the luma.
        let shift = if frame.is_scene_change { 5 } else { 2 };
        let (width, height) = (width >> frame.chroma_shift, height >> frame.chroma_shift);
        self.superblock.uses_chroma = std::array::from_fn(|i| {
            let (source, output) = (self.source(i + 1), self.output(i + 1));
            by_width!(width, sad_of(source, output, height)) > sad >> shift
        });
        sad
    }

    fn set_size(&mut self, row: usize, column: usize, size: u8) {
        if self.is_inside(row, column) {
            let index = self.modes.index(row, column);
            self.modes.modes[index].size = size;
        }
    }

    /// Keeps a square whole or divides it into halves, if they are uniform enough.
    fn accept_size(&mut self, row: usize, column: usize, size: u8, parts: &[Moments; 4], limit: i64) -> bool {
        let half = usize::from(NUM_8X8_WIDE[usize::from(size)]) / 2;
        let (has_rows, has_columns) = (row + half < self.modes.rows, column + half < self.modes.columns);
        let is_uniform = |[a, b]: [usize; 2]| Moments::join(&parts[a], &parts[b]).variance() < limit;
        if has_rows && has_columns && Moments::join_all(parts).variance() < limit {
            self.set_size(row, column, size);
            return true;
        }
        if has_rows && is_uniform([0, 2]) && is_uniform([1, 3]) {
            let part = SUBSIZE_LOOKUP[PARTITION_VERTICAL][usize::from(size)];
            self.set_size(row, column, part);
            self.set_size(row, column + half, part);
            return true;
        }
        if has_columns && is_uniform([0, 1]) && is_uniform([2, 3]) {
            let part = SUBSIZE_LOOKUP[PARTITION_HORIZONTAL][usize::from(size)];
            self.set_size(row, column, part);
            self.set_size(row + half, column, part);
            return true;
        }
        false
    }
}

/// Measures a 32x32 block.
fn divide_quarter(
    averages: &Averages<'_>,
    x: usize,
    y: usize,
    thresholds: &PartitionThresholds,
    is_small: bool,
) -> Quarter {
    let [_, middle, smallest] = thresholds.variances;
    let mut quarter = Quarter::default();
    let mut sum = 0;
    for i in 0..4 {
        let (x, y) = (x + i % 2 * 16, y + i / 2 * 16);
        let part = Moments::join_all(&averages.quarters::<8>(x, y));
        let mut variance = part.variance();
        let mut must_split = variance > smallest
            || (variance > middle && thresholds.range < i32::MAX && averages.range(x, y) > thresholds.range);
        quarter.parts[i] = part;
        quarter.must_split |= must_split;
        sum += variance;
        if is_small && variance > middle << 1 {
            // The averages of smaller blocks take over.
            let parts =
                std::array::from_fn(|i| Moments::join_all(&averages.quarters::<4>(x + i % 2 * 8, y + i / 2 * 8)));
            variance = Moments::join_all(&parts).variance();
            must_split = variance > smallest;
            quarter.must_split |= must_split;
        }
        quarter.splits[i] = (must_split, variance);
    }
    if !quarter.must_split {
        let variance = Moments::join_all(&quarter.parts).variance();
        quarter.must_split = variance > middle || (variance > middle >> 1 && variance > sum >> 1);
    }
    quarter
}
