//! Choice of the level of the loop filter.

use crate::common::frame::{FrameBuffer, PlaneBuffer};
use crate::common::loop_filter::{FilterKind, LevelDeltas, LoopFilter, MAX_LEVEL};
use crate::common::modes::ModeGrid;
use crate::encoder::distortion::row_sse;

/// What the choice of the level depends on.
pub(crate) struct FilterSearch<'a> {
    pub(crate) source: &'a FrameBuffer,
    /// The frame to filter.
    pub(crate) frame: &'a FrameBuffer,
    /// Filtered copies of the luma of the frame: with the best level, then with another one.
    ///
    /// After [`full`](Self::full), the first copy is complete, except for its borders.
    pub(crate) filtered: &'a mut [PlaneBuffer; 2],
    pub(crate) modes: &'a ModeGrid,
    pub(crate) kind: FilterKind,
    pub(crate) deltas: &'a LevelDeltas,
    pub(crate) is_key_frame: bool,
    pub(crate) q_index: i32,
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

    /// Difference between the source and the filtered frame, which goes to the second copy.
    fn error(&mut self, level: i32, area: Area) -> i32 {
        let filter = self.filter(level);
        let (source, luma) = (&self.source.planes[0], &self.frame.planes[0]);
        let filtered = &mut self.filtered[1];
        // The position is the one of the first sample of the rows.
        let copy_rows = |filtered: &mut PlaneBuffer, position: usize, count: usize| {
            let start = position - luma.border;
            let range = start..start + count * luma.stride;
            filtered.data[range.clone()].copy_from_slice(&luma.data[range]);
        };

        let mut error = 0u32;
        let first_row = area.first_mb_row * 16;
        let end_mb_row = area.first_mb_row + area.mb_rows;
        if area.is_partial {
            // The filter reads some rows above. They are in the border if the frame has a single row of macroblocks.
            copy_rows(filtered, luma.at(0, first_row) - 4 * luma.stride, 4);
        }
        let mut row = first_row;
        // All steps for a row of macroblocks, then for the next one, because a whole frame does not fit in the cache.
        for mb_row in area.first_mb_row..end_mb_row {
            copy_rows(filtered, luma.at(0, mb_row * 16), 16);
            let has_top_edge = area.is_partial || mb_row > 0;
            filter.filter_luma_row(filtered, mb_row, has_top_edge, self.modes.row(mb_row));

            // The next row of macroblocks still changes the last rows of samples.
            let end_row = (mb_row + 1) * 16 - if mb_row + 1 < end_mb_row { 4 } else { 0 };
            while row < end_row {
                let samples = |plane: &'_ PlaneBuffer| {
                    let start = plane.at(0, row);
                    start..start + plane.width
                };
                error = error.wrapping_add(row_sse(
                    &source.data[samples(source)],
                    &filtered.data[samples(filtered)],
                ));
                row += 1;
            }
        }
        error as i32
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
        let mut best_error = self.error(start, area);

        let mut level = start - step(start);
        while level >= min_level {
            let error = self.error(level, area);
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
                let error = self.error(level, area);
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
        let mut has_tried = [false; MAX_LEVEL as usize + 1];
        let mut middle = i32::from(last_level).max(min_level);
        let mut best = middle;
        let mut best_error = self.error(middle, area);
        self.filtered.swap(0, 1);
        has_tried[middle as usize] = true;
        let mut step = if middle < 16 { 4 } else { middle / 4 };
        let mut direction = 0;
        while step > 0 {
            for (side, level) in [
                (-1, (middle - step).max(min_level)),
                (1, (middle + step).min(MAX_LEVEL)),
            ] {
                if direction == -side || level == middle {
                    continue;
                }
                // No level that was tried before is better than the best one.
                if has_tried[level as usize] {
                    continue;
                }
                has_tried[level as usize] = true;
                let error = self.error(level, area);
                if error < best_error {
                    best_error = error;
                    best = level;
                    self.filtered.swap(0, 1);
                }
            }
            if best == middle {
                step /= 2;
                direction = 0;
            } else {
                direction = (best - middle).signum();
                middle = best;
            }
        }
        best as u8
    }
}
