//! Choice of the level of the loop filter.

use crate::common::frame::{FrameBuffer, PlaneBuffer};
use crate::common::loop_filter::{Edges, FilterKind, LevelDeltas, LoopFilter, MAX_LEVEL};
use crate::common::modes::ModeGrid;
use crate::common::predict::MbPosition;
use crate::encoder::distortion::row_sse;
use crate::encoder::image::Image;

/// What the choice of the level depends on.
pub(crate) struct FilterSearch<'a> {
    pub(crate) image: &'a Image<'a>,
    /// The frame to filter.
    pub(crate) frame: &'a FrameBuffer,
    /// A buffer for each level that is compared at once, as wide as the frame.
    pub(crate) filtered: &'a mut [FilteredRow; MAX_LEVELS],
    pub(crate) modes: &'a ModeGrid,
    pub(crate) kind: FilterKind,
    pub(crate) deltas: &'a LevelDeltas,
    pub(crate) is_key_frame: bool,
    pub(crate) q_index: i32,
}

/// Largest number of levels to compare at once.
pub(crate) const MAX_LEVELS: usize = 3;

/// Filtered luma of a row of macroblocks, which is the second one of the buffer.
///
/// The last rows of samples of the first one are those above.
#[derive(Debug)]
pub(crate) struct FilteredRow(PlaneBuffer);

impl FilteredRow {
    /// Returns `None` if there is not enough memory.
    pub(crate) fn new(mb_cols: usize) -> Option<Self> {
        PlaneBuffer::new_luma(mb_cols, 2).map(Self)
    }
}

/// The rows of macroblocks that are filtered to compare the levels.
#[derive(Clone, Copy)]
struct Area {
    first_mb_row: usize,
    mb_rows: usize,
    is_partial: bool,
}

impl FilterSearch<'_> {
    fn min_level(&self) -> i32 {
        match self.q_index {
            ..=6 => 0,
            7..=16 => 1,
            q => q / 8,
        }
    }

    /// Filter for the level of a frame.
    fn filter(&self, level: i32) -> LoopFilter {
        LoopFilter::new(self.kind, [level as u8; 4], 0, Some(self.deltas), self.is_key_frame)
    }

    /// Differences between the source and the frame filtered with each level. There are at most [`MAX_LEVELS`].
    ///
    /// This does all steps for a row of macroblocks, then for the next one, because a frame does not fit in the cache.
    fn errors(&mut self, levels: &[i32], area: Area) -> [i32; MAX_LEVELS] {
        /// Number of rows that the filter of an edge reads on each side.
        const OVERLAP: usize = 4;

        let filters = [0, 1, 2].map(|i| levels.get(i).map(|&level| self.filter(level)));
        let luma = &self.frame.planes[0];
        let mut errors = [0u32; MAX_LEVELS];
        let end_mb_row = area.first_mb_row + area.mb_rows;
        for mb_row in area.first_mb_row..end_mb_row {
            let (is_first, is_last) = (mb_row == area.first_mb_row, mb_row + 1 == end_mb_row);
            let has_top_edge = area.is_partial || mb_row > 0;
            // The next row of macroblocks still changes the last rows of samples.
            let start = if is_first { 16 } else { 16 - OVERLAP };
            let end = if is_last { 32 } else { 32 - OVERLAP };

            let mut levels: [Option<(&LoopFilter, &mut PlaneBuffer)>; MAX_LEVELS] = Default::default();
            for ((level, filter), FilteredRow(filtered)) in levels.iter_mut().zip(&filters).zip(&mut *self.filtered) {
                *level = filter.as_ref().map(|filter| (filter, filtered));
            }

            // The filter reads some rows above. They are not filtered at the start of a part of the frame.
            let copied = if is_first && has_top_edge { 16 - OVERLAP } else { 16 };
            let luma_start = luma.at(0, mb_row * 16) - (16 - copied) * luma.stride;
            for (_, filtered) in levels.iter_mut().flatten() {
                let rows = filtered.at(0, copied)..filtered.at(0, 32);
                let len = rows.len();
                filtered.data[rows].copy_from_slice(&luma.data[luma_start..luma_start + len]);
            }
            // The levels alternate for the same reason as the rows in `LoopFilter::filter_rows`.
            for (col, info) in self.modes.row(mb_row).iter().enumerate() {
                for edges in [Edges::Vertical, Edges::Horizontal] {
                    for (filter, filtered) in levels.iter_mut().flatten() {
                        filter.filter_luma(filtered, MbPosition { row: 1, col }, has_top_edge, info, edges);
                    }
                }
            }

            for ((_, filtered), error) in levels.iter_mut().flatten().zip(&mut errors) {
                for y in start..end {
                    let filtered_start = filtered.at(0, y);
                    *error = error.wrapping_add(row_sse(
                        self.image.row(0, mb_row * 16 + y - 16),
                        &filtered.data[filtered_start..filtered_start + luma.width],
                    ));
                }
                let last_rows = filtered.at(0, 32 - OVERLAP)..filtered.at(0, 32);
                let above = filtered.at(0, 16 - OVERLAP);
                filtered.data.copy_within(last_rows, above);
            }
        }
        errors.map(|error| error as i32)
    }

    /// Tries levels around the one of the last frame, on a part of the frame.
    pub(crate) fn fast(&mut self, last_level: u8) -> u8 {
        let mb_rows = self.frame.planes[0].height / 16;
        let area = Area {
            first_mb_row: mb_rows / 2,
            mb_rows: (mb_rows / 8).max(1),
            is_partial: true,
        };
        let step = |level: i32| if level > 10 { 2 } else { 1 };
        let min_level = self.min_level();
        let start = i32::from(last_level).max(min_level);
        let mut best = start;
        let mut level = start - step(start);
        // Two levels at once take less time than one after the other.
        let first_levels = [start, level];
        let count = if level >= min_level { 2 } else { 1 };
        let [mut best_error, first_error, _] = self.errors(&first_levels[..count], area);
        while level >= min_level {
            let error = if level == first_levels[1] {
                first_error
            } else {
                self.errors(&[level], area)[0]
            };
            if error >= best_error {
                break;
            }
            best_error = error;
            best = level;
            level -= step(level);
        }
        if best == start {
            level = start + step(level);
            // A higher level must be clearly better.
            best_error -= best_error >> 10;
            while level < MAX_LEVEL {
                let error = self.errors(&[level], area)[0];
                if error >= best_error {
                    break;
                }
                best_error = error - (error >> 10);
                best = level;
                level += step(level);
            }
        }
        best as u8
    }

    /// Tries levels on the whole frame, with smaller and smaller steps.
    pub(crate) fn full(&mut self, last_level: u8) -> u8 {
        let area = Area {
            first_mb_row: 0,
            mb_rows: self.frame.planes[0].height / 16,
            is_partial: false,
        };
        let min_level = self.min_level();
        let mut errors = [None; MAX_LEVEL as usize + 1];
        let mut middle = i32::from(last_level).max(min_level);
        let mut step = if middle < 16 { 4 } else { middle / 4 };
        let mut direction = 0;
        while step > 0 {
            let lower = (middle - step).max(min_level);
            let higher = (middle + step).min(MAX_LEVEL);
            // The levels on the side that the search comes from are not better.
            let levels = [
                Some(middle),
                (direction <= 0).then_some(lower),
                (direction >= 0).then_some(higher),
            ];

            let mut new_levels = [0; MAX_LEVELS];
            let mut new_count = 0;
            for level in levels.into_iter().flatten() {
                if errors[level as usize].is_none() && !new_levels[..new_count].contains(&level) {
                    new_levels[new_count] = level;
                    new_count += 1;
                }
            }
            let new_levels = &new_levels[..new_count];
            for (&level, error) in new_levels.iter().zip(self.errors(new_levels, area)) {
                errors[level as usize] = Some(error);
            }

            // The first one of the best levels.
            let best = levels
                .into_iter()
                .flatten()
                .min_by_key(|&level| errors[level as usize])
                .unwrap_or(middle);
            if best == middle {
                step /= 2;
                direction = 0;
            } else {
                direction = (best - middle).signum();
                middle = best;
            }
        }
        middle as u8
    }
}
