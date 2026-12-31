//! Choice of the level of the loop filter.

use core::ops::Range;

use crate::common::edge_filter::{min_level_of_horizontal_edge, min_level_of_vertical_edge};
use crate::common::frame::{FrameBuffer, PlaneBuffer};
use crate::common::loop_filter::{has_inner_edges, Edges, FilterKind, LevelDeltas, LoopFilter, MAX_LEVEL};
use crate::common::memory::filled;
use crate::common::modes::{ModeGrid, ModeInfo};
use crate::common::predict::MbPosition;
use crate::encoder::distortion::{row_sse, sse_of_rows};
use crate::encoder::image::Image;

/// Largest number of levels to compare at once.
pub(crate) const MAX_LEVELS: usize = 3;

/// Number of rows that the filter of an edge reads on each side.
pub(crate) const OVERLAP: usize = 4;

/// Errors of the levels that are compared at once.
pub(crate) type Errors = [u32; MAX_LEVELS];

/// What the choice of the level depends on, except the samples of the frame.
#[derive(Clone, Copy)]
pub(crate) struct FilterSettings<'a> {
    pub(crate) image: &'a Image<'a>,
    pub(crate) modes: &'a ModeGrid,
    pub(crate) kind: FilterKind,
    pub(crate) deltas: &'a LevelDeltas,
    pub(crate) is_key_frame: bool,
    pub(crate) q_index: i32,
}

impl FilterSettings<'_> {
    pub(crate) fn min_level(&self) -> i32 {
        match self.q_index {
            ..=6 => 0,
            7..=16 => 1,
            q => q / 8,
        }
    }

    /// Filter for the level of a frame.
    pub(crate) fn filter(&self, level: i32) -> LoopFilter {
        LoopFilter::new(self.kind, [level as u8; 4], 0, Some(self.deltas), self.is_key_frame)
    }
}

/// Memory for a row of macroblocks, filtered with each level that is compared at once.
#[derive(Debug)]
pub(crate) struct LevelBuffers {
    /// Luma of the row for each level.
    ///
    /// This is the second row of macroblocks of each buffer. The last samples of the first row are those above.
    pub(crate) filtered: [PlaneBuffer; MAX_LEVELS],
    /// What the filters changed in each macroblock.
    pub(crate) changes: Vec<Changes>,
    /// What the filters changed in the last macroblock, on the side of the next one.
    pub(crate) left_changes: LevelMask,
}

impl LevelBuffers {
    /// Returns `None` if there is not enough memory.
    pub(crate) fn new(mb_cols: usize) -> Option<Self> {
        let row = || PlaneBuffer::new_luma_window(mb_cols);
        Some(Self {
            filtered: [row()?, row()?, row()?],
            changes: filled(Changes::default(), mb_cols)?,
            left_changes: 0,
        })
    }
}

/// Memory for a [`FilterSearch`]. Its content does not matter between two searches.
#[derive(Debug)]
pub(crate) struct SearchBuffers {
    levels: LevelBuffers,
    /// For all macroblocks of the frame.
    unfiltered: Vec<UnfilteredMb>,
}

impl SearchBuffers {
    /// Returns `None` if there is not enough memory.
    pub(crate) fn new(mb_cols: usize, mb_rows: usize) -> Option<Self> {
        Some(Self {
            levels: LevelBuffers::new(mb_cols)?,
            unfiltered: filled(UnfilteredMb::UNKNOWN, mb_cols * mb_rows)?,
        })
    }
}

/// Compares the levels on one thread.
pub(crate) struct FilterSearch<'a> {
    pub(crate) settings: FilterSettings<'a>,
    /// The frame to filter.
    pub(crate) frame: &'a FrameBuffer,
    pub(crate) buffers: &'a mut SearchBuffers,
}

/// A bit for each level that is compared at once, from the lowest bit.
pub(crate) type LevelMask = u8;

/// Calls `f` with the index of each level in a mask.
#[inline]
fn for_each_level(mask: LevelMask, mut f: impl FnMut(usize)) {
    for i in 0..MAX_LEVELS {
        if mask >> i & 1 == 1 {
            f(i);
        }
    }
}

/// For which levels the filter may have changed samples of a macroblock.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Changes {
    /// In the rows whose error is computed with this row of macroblocks. They start [`OVERLAP`] rows above it.
    pub(crate) compared_rows: LevelMask,
    /// In the last rows, which the edge below reads.
    pub(crate) bottom: LevelMask,
}

/// What is the same for all levels, so that it is computed once per frame.
#[derive(Debug, Clone, Copy)]
pub(crate) struct UnfilteredMb {
    /// Below these levels, the filter does not change the left edge and the top edge, if their samples did not change
    /// before.
    min_levels: [u8; 2],
    /// Error without the filter, once it is known.
    error: Option<u32>,
}

impl UnfilteredMb {
    /// Nothing is known, so that all levels are filtered.
    pub(crate) const UNKNOWN: Self = Self {
        min_levels: [0; 2],
        error: None,
    };

    fn is_unknown(&self) -> bool {
        self.min_levels == [0; 2]
    }
}

/// The rows of macroblocks that are filtered to compare the levels.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Area {
    pub(crate) first_mb_row: usize,
    pub(crate) mb_rows: usize,
    pub(crate) is_partial: bool,
}

/// Chooses the levels to compare, until the best one is known.
#[allow(clippy::large_enum_variant)] // There is only one at a time.
#[derive(Debug)]
pub(crate) enum LevelChoice {
    Fast(FastChoice),
    Full(FullChoice),
}

impl LevelChoice {
    /// `last_level` is the one of the last frame.
    pub(crate) fn new(is_full: bool, last_level: u8, min_level: i32, mb_rows: usize) -> Self {
        let start = i32::from(last_level).max(min_level);
        if is_full {
            Self::Full(FullChoice::new(start, min_level, mb_rows))
        } else {
            Self::Fast(FastChoice::new(start, min_level, mb_rows))
        }
    }

    pub(crate) fn area(&self) -> Area {
        match self {
            Self::Fast(choice) => choice.area,
            Self::Full(choice) => choice.area,
        }
    }

    /// The levels to compare. If there are none, [`best`](Self::best) is the level to use.
    pub(crate) fn levels(&self) -> &[i32] {
        match self {
            Self::Fast(choice) => &choice.levels[..choice.level_count],
            Self::Full(choice) => &choice.levels[..choice.level_count],
        }
    }

    /// Continues with the error of each one of [`levels`](Self::levels).
    pub(crate) fn update(&mut self, errors: &Errors) {
        match self {
            Self::Fast(choice) => choice.update(errors.map(|error| error as i32)),
            Self::Full(choice) => choice.update(errors.map(|error| error as i32)),
        }
    }

    pub(crate) fn best(&self) -> u8 {
        match self {
            Self::Fast(choice) => choice.best as u8,
            Self::Full(choice) => choice.middle as u8,
        }
    }
}

/// Tries levels around the one of the last frame, on a part of the frame.
#[derive(Debug)]
pub(crate) struct FastChoice {
    area: Area,
    min_level: i32,
    start: i32,
    best: i32,
    best_error: i32,
    /// Whether the levels are above the first one.
    is_rising: bool,
    levels: [i32; 2],
    level_count: usize,
    is_first: bool,
}

impl FastChoice {
    fn new(start: i32, min_level: i32, mb_rows: usize) -> Self {
        let below = start - Self::step(start);
        Self {
            area: Area {
                first_mb_row: mb_rows / 2,
                mb_rows: (mb_rows / 8).max(1),
                is_partial: true,
            },
            min_level,
            start,
            best: start,
            best_error: 0,
            is_rising: false,
            // Two levels at once take less time than one after the other.
            levels: [start, below],
            level_count: if below >= min_level { 2 } else { 1 },
            is_first: true,
        }
    }

    fn step(level: i32) -> i32 {
        if level > 10 {
            2
        } else {
            1
        }
    }

    fn update(&mut self, [first_error, second_error, _]: [i32; MAX_LEVELS]) {
        let (mut level, error) = if self.is_first {
            self.is_first = false;
            self.best_error = first_error;
            if self.level_count < 2 {
                return self.rise(self.levels[1]);
            }
            (self.levels[1], second_error)
        } else {
            (self.levels[0], first_error)
        };
        let is_better = error < self.best_error;
        if self.is_rising {
            if is_better {
                self.best_error = error - (error >> 10);
                self.best = level;
            }
            return self.try_level(
                level + Self::step(level),
                is_better && level + Self::step(level) < MAX_LEVEL,
            );
        }
        if is_better {
            self.best_error = error;
            self.best = level;
            level -= Self::step(level);
            if level >= self.min_level {
                return self.try_level(level, true);
            }
        }
        self.rise(level);
    }

    /// Tries the higher levels, if no lower one is better. `level` is the last one below.
    fn rise(&mut self, level: i32) {
        self.is_rising = true;
        // A higher level must be clearly better.
        self.best_error -= self.best_error >> 10;
        let level = self.start + Self::step(level);
        self.try_level(level, self.best == self.start && level < MAX_LEVEL);
    }

    /// Continues with a level, or stops.
    fn try_level(&mut self, level: i32, continues: bool) {
        self.levels[0] = level;
        self.level_count = usize::from(continues);
    }
}

/// Tries levels on the whole frame, with smaller and smaller steps.
#[derive(Debug)]
pub(crate) struct FullChoice {
    area: Area,
    min_level: i32,
    errors: [Option<i32>; MAX_LEVEL as usize + 1],
    middle: i32,
    step: i32,
    direction: i32,
    levels: [i32; MAX_LEVELS],
    level_count: usize,
}

impl FullChoice {
    fn new(start: i32, min_level: i32, mb_rows: usize) -> Self {
        let mut choice = Self {
            area: Area {
                first_mb_row: 0,
                mb_rows,
                is_partial: false,
            },
            min_level,
            errors: [None; MAX_LEVEL as usize + 1],
            middle: start,
            step: if start < 16 { 4 } else { start / 4 },
            direction: 0,
            levels: [0; MAX_LEVELS],
            level_count: 0,
        };
        choice.find_levels();
        choice
    }

    fn candidates(&self) -> impl Iterator<Item = i32> {
        let lower = (self.middle - self.step).max(self.min_level);
        let higher = (self.middle + self.step).min(MAX_LEVEL);
        // The levels on the side that the search comes from are not better.
        let levels = [
            Some(self.middle),
            (self.direction <= 0).then_some(lower),
            (self.direction >= 0).then_some(higher),
        ];
        levels.into_iter().flatten()
    }

    fn update(&mut self, errors: [i32; MAX_LEVELS]) {
        for (&level, error) in self.levels[..self.level_count].iter().zip(errors) {
            self.errors[level as usize] = Some(error);
        }
        self.find_levels();
    }

    /// Finds the next levels whose errors are not known, or none at the end.
    fn find_levels(&mut self) {
        self.level_count = 0;
        while self.step > 0 {
            for level in self.candidates() {
                if self.errors[level as usize].is_none() && !self.levels[..self.level_count].contains(&level) {
                    self.levels[self.level_count] = level;
                    self.level_count += 1;
                }
            }
            if self.level_count > 0 {
                return;
            }

            // The first one of the best levels.
            let best = self
                .candidates()
                .min_by_key(|&level| self.errors[level as usize])
                .unwrap_or(self.middle);
            if best == self.middle {
                self.step /= 2;
                self.direction = 0;
            } else {
                self.direction = (best - self.middle).signum();
                self.middle = best;
            }
        }
    }
}

/// Finds what is the same for all levels, which are around the one of `filter`, in a row of macroblocks.
///
/// Returns whether this is useful: with noise or many details, the levels change most macroblocks. Keeping track of the
/// changes is slower then. `position` is the one of the first macroblock in `luma`.
pub(crate) fn find_unfiltered(
    filter: &LoopFilter,
    luma: &PlaneBuffer,
    position: usize,
    infos: &[ModeInfo],
    has_top_edge: bool,
    unfiltered: &mut [UnfilteredMb],
) -> bool {
    let mut unchanged_mbs = 0;
    for (col, (info, unfiltered)) in infos.iter().zip(unfiltered).enumerate() {
        // Most levels change something when there are inner edges.
        if has_inner_edges(info) {
            continue;
        }
        let position = position + col * 16;
        // There are no edges on the sides of the frame.
        let left = (col > 0).then(|| min_level_of_vertical_edge(luma, position));
        let top = has_top_edge.then(|| min_level_of_horizontal_edge(luma, position));
        unfiltered.min_levels = [left, top].map(|level| level.unwrap_or(u8::MAX));
        let level = filter.level(info);
        unchanged_mbs += usize::from(unfiltered.min_levels.iter().all(|&min_level| level < min_level));
    }
    unchanged_mbs >= infos.len() / 2
}

/// A row of macroblocks that is filtered with several levels.
pub(crate) struct LevelRow<'a> {
    /// Luma of the frame, without any filter.
    pub(crate) luma: &'a PlaneBuffer,
    pub(crate) image: &'a Image<'a>,
    /// By level.
    pub(crate) filters: &'a [LoopFilter],
    pub(crate) mb_row: usize,
    pub(crate) infos: &'a [ModeInfo],
    pub(crate) has_top_edge: bool,
    /// The lines whose error is computed, in the buffers. See [`compared_lines`].
    pub(crate) lines: Range<usize>,
}

/// The lines whose error is computed with a row of macroblocks, in the buffers of [`LevelBuffers`].
pub(crate) fn compared_lines(area: &Area, mb_row: usize) -> Range<usize> {
    // The next row of macroblocks still changes the last lines.
    let start = if mb_row == area.first_mb_row { 16 } else { 16 - OVERLAP };
    let is_last = mb_row + 1 == area.first_mb_row + area.mb_rows;
    start..if is_last { 32 } else { 32 - OVERLAP }
}

impl LevelRow<'_> {
    fn all_levels(&self) -> LevelMask {
        (1 << self.filters.len()) - 1
    }

    /// Copies some macroblocks to the buffer of each level.
    ///
    /// This comes well before the filters: they would wait for samples that were just written.
    fn copy(&self, cols: &Range<usize>, filtered: &mut [PlaneBuffer]) {
        let stride = self.luma.stride;
        // The filter reads some rows above. They are not filtered at the start of a part of the frame.
        let is_first = self.lines.start == 16;
        let first_line = if is_first && self.has_top_edge {
            16 - OVERLAP
        } else {
            16
        };
        let from = self.luma.at(cols.start * 16, self.mb_row * 16) - (16 - first_line) * stride;
        // One copy for the whole row is faster.
        let (width, lines) = if cols.len() == self.infos.len() {
            (stride * (32 - first_line), 1)
        } else {
            (cols.len() * 16, 32 - first_line)
        };
        for filtered in filtered {
            let to = filtered.at(cols.start * 16, first_line);
            for line in 0..lines {
                let (from, to) = (from + line * stride, to + line * stride);
                let width = width.min(filtered.data.len() - to);
                filtered.data[to..to + width].copy_from_slice(&self.luma.data[from..from + width]);
            }
        }
    }

    /// Filters some macroblocks with each level. Where a level changes nothing, there is nothing to filter.
    ///
    /// `buffers.changes` has the changes of the row above, and is updated. The buffers already have the last samples of
    /// the row above, if it is in the area.
    pub(crate) fn filter(&self, cols: Range<usize>, unfiltered: &[UnfilteredMb], buffers: &mut LevelBuffers) {
        let LevelBuffers {
            filtered,
            changes,
            left_changes,
        } = buffers;
        let filtered = &mut filtered[..self.filters.len()];
        self.copy(&cols, filtered);
        // The levels alternate for the same reason as the rows in `LoopFilter::filter_rows`.
        if is_unknown(unfiltered) {
            // The same without keeping track of the changes.
            for col in cols.clone() {
                for edges in [Edges::Vertical, Edges::Horizontal] {
                    for (filter, filtered) in self.filters.iter().zip(&mut *filtered) {
                        let position = MbPosition { row: 1, col };
                        filter.filter_luma(filtered, position, self.has_top_edge, &self.infos[col], edges);
                    }
                }
            }
            changes[cols].fill(Changes {
                compared_rows: self.all_levels(),
                bottom: self.all_levels(),
            });
        } else {
            self.filter_changed_edges(cols, filtered, unfiltered, changes, left_changes);
        }
    }

    /// Adds the differences between the source and some macroblocks filtered with each level.
    ///
    /// Where a level changes nothing, the error is the one without the filter.
    pub(crate) fn add_errors(
        &self,
        cols: Range<usize>,
        unfiltered: &mut [UnfilteredMb],
        buffers: &LevelBuffers,
        errors: &mut Errors,
    ) {
        let filtered = &buffers.filtered[..self.filters.len()];
        let lines = self.lines.clone();
        if is_unknown(unfiltered) {
            let xs = cols.start * 16..cols.end * 16;
            for (filtered, total) in filtered.iter().zip(errors) {
                for y in lines.clone() {
                    let samples = &filtered.data[filtered.at(xs.start, y)..][..xs.len()];
                    let src = self.image.row(0, self.mb_row * 16 + y - 16);
                    let src = &src[xs.start.min(src.len())..xs.end.min(src.len())];
                    *total = total.wrapping_add(row_sse(src, samples));
                }
            }
            return;
        }

        let first_y = self.mb_row * 16 + lines.start - 16;
        // `first_line` is the position of the lines in the plane.
        let error = |plane: &PlaneBuffer, first_line: usize, col: usize| {
            let (x, y) = (col * 16, first_y);
            if let Some(src) = self.image.area(0, (x, y), 16, lines.len()) {
                let samples = &plane.data[plane.at(x, first_line)..];
                return sse_of_rows(src.data, src.stride, samples, plane.stride, lines.len());
            }
            (0..lines.len()).fold(0u32, |error, line| {
                let src = &self.image.row(0, y + line)[x..];
                let samples = &plane.data[plane.at(x, first_line + line)..][..16];
                error.wrapping_add(row_sse(&src[..src.len().min(16)], samples))
            })
        };
        for col in cols {
            let changed = buffers.changes[col].compared_rows;
            for_each_level(changed, |i| {
                errors[i] = errors[i].wrapping_add(error(&filtered[i], lines.start, col));
            });
            let unchanged = self.all_levels() & !changed;
            if unchanged != 0 {
                let error = *unfiltered[col]
                    .error
                    .get_or_insert_with(|| error(self.luma, first_y, col));
                for_each_level(unchanged, |i| errors[i] = errors[i].wrapping_add(error));
            }
        }
    }

    /// Filters some macroblocks with each level, except the edges that a level does not change.
    fn filter_changed_edges(
        &self,
        cols: Range<usize>,
        filtered: &mut [PlaneBuffer],
        unfiltered: &[UnfilteredMb],
        changes: &mut [Changes],
        left_changes: &mut LevelMask,
    ) {
        let (filters, has_top_edge) = (self.filters, self.has_top_edge);
        for col in cols {
            let (info, unfiltered) = (&self.infos[col], &unfiltered[col]);
            let mut levels = [0; MAX_LEVELS];
            for (level, filter) in levels.iter_mut().zip(filters) {
                *level = filter.level(info);
            }
            let at_least = |min_level: u8| {
                let bits = (0..filters.len()).map(|i| LevelMask::from(levels[i] >= min_level) << i);
                bits.fold(0, |mask, bit| mask | bit)
            };
            let [mut left, mut top] = unfiltered.min_levels.map(at_least);
            let above_changes = changes[col].bottom;
            if left | top | *left_changes | above_changes == 0 {
                changes[col] = Changes::default();
                continue;
            }

            let position = MbPosition { row: 1, col };
            // The lowest level is another one if the samples changed.
            for_each_level(*left_changes & !left, |i| {
                let min_level = min_level_of_vertical_edge(&filtered[i], filtered[i].at(col * 16, 16));
                left |= LevelMask::from(levels[i] >= min_level) << i;
            });
            for_each_level(left, |i| {
                filters[i].filter_luma(&mut filtered[i], position, has_top_edge, info, Edges::Vertical);
            });
            if col > 0 {
                changes[col - 1].compared_rows |= left;
                changes[col - 1].bottom |= left;
            }
            for_each_level((above_changes | left) & !top, |i| {
                let min_level = min_level_of_horizontal_edge(&filtered[i], filtered[i].at(col * 16, 16));
                top |= LevelMask::from(levels[i] >= min_level) << i;
            });
            for_each_level(top, |i| {
                filters[i].filter_luma(&mut filtered[i], position, has_top_edge, info, Edges::Horizontal);
            });

            let inner_edges = if has_inner_edges(info) { LevelMask::MAX } else { 0 };
            *left_changes = top | left & inner_edges;
            changes[col] = Changes {
                compared_rows: above_changes | left | top,
                bottom: left | top & inner_edges,
            };
        }
    }
}

/// Whether nothing is known in a row of macroblocks.
fn is_unknown(unfiltered: &[UnfilteredMb]) -> bool {
    unfiltered.iter().all(UnfilteredMb::is_unknown)
}

impl FilterSearch<'_> {
    /// Chooses a level.
    pub(crate) fn choose(&mut self, mut choice: LevelChoice) -> u8 {
        self.prepare(choice.levels(), choice.area());
        while !choice.levels().is_empty() {
            let errors = self.errors(choice.levels(), choice.area());
            choice.update(&errors);
        }
        choice.best()
    }

    /// Finds what is the same for all levels, which are around the first one of `levels`. This must come before the first
    /// call of [`errors`](Self::errors).
    fn prepare(&mut self, levels: &[i32], area: Area) {
        /// How many rows to leave out after a row where this is useless.
        const LEFT_OUT: usize = 3;

        let luma = &self.frame.planes[0];
        let filter = self.settings.filter(levels.first().copied().unwrap_or(0));
        let mut left_out: usize = 0;
        for mb_row in area.first_mb_row..area.first_mb_row + area.mb_rows {
            let infos = self.settings.modes.row(mb_row);
            let unfiltered = &mut self.buffers.unfiltered[mb_row * infos.len()..][..infos.len()];
            unfiltered.fill(UnfilteredMb::UNKNOWN);
            if self.settings.kind == FilterKind::Simple || left_out > 0 {
                left_out = left_out.saturating_sub(1);
                continue;
            }
            let has_top_edge = area.is_partial || mb_row > 0;
            if !find_unfiltered(&filter, luma, luma.at(0, mb_row * 16), infos, has_top_edge, unfiltered) {
                left_out = LEFT_OUT;
            }
        }
    }

    /// Differences between the source and the frame filtered with each level. There are at most [`MAX_LEVELS`].
    ///
    /// This does all steps for a row of macroblocks, then for the next one, because a frame does not fit in the cache.
    fn errors(&mut self, levels: &[i32], area: Area) -> Errors {
        let filters = [0, 1, 2].map(|i| self.settings.filter(levels.get(i).copied().unwrap_or(0)));
        let filters = &filters[..levels.len()];
        let luma = &self.frame.planes[0];
        let SearchBuffers {
            levels: buffers,
            unfiltered,
        } = &mut *self.buffers;
        buffers.changes.fill(Changes::default());

        let mut errors = [0; MAX_LEVELS];
        for mb_row in area.first_mb_row..area.first_mb_row + area.mb_rows {
            let infos = self.settings.modes.row(mb_row);
            let cols = 0..infos.len();
            let unfiltered = &mut unfiltered[mb_row * infos.len()..][..infos.len()];
            let row = LevelRow {
                luma,
                image: self.settings.image,
                filters,
                mb_row,
                infos,
                has_top_edge: area.is_partial || mb_row > 0,
                lines: compared_lines(&area, mb_row),
            };

            buffers.left_changes = 0;
            row.filter(cols.clone(), unfiltered, buffers);
            row.add_errors(cols, unfiltered, buffers, &mut errors);
            for filtered in &mut buffers.filtered[..levels.len()] {
                // They are above the next row of macroblocks.
                let last_lines = (32 - OVERLAP) * filtered.stride..32 * filtered.stride;
                filtered.data.copy_within(last_lines, (16 - OVERLAP) * filtered.stride);
            }
        }
        errors
    }
}
