//! Choice of the level of the loop filter.

use crate::common::frame::{FrameBuffer, PlaneBuffer};
use crate::common::loop_filter::{FilterKind, LevelDeltas, LoopFilter, MAX_LEVEL};
use crate::common::modes::ModeGrid;
use crate::encoder::distortion::sse;

/// What the choice of the level depends on.
pub(crate) struct FilterSearch<'a> {
    pub(crate) source: &'a FrameBuffer,
    /// The frame to filter.
    pub(crate) frame: &'a FrameBuffer,
    /// Copy of the luma of the frame.
    pub(crate) scratch: &'a mut PlaneBuffer,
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

    /// Difference between the source and the filtered frame.
    fn error(&mut self, level: i32, area: Area) -> i32 {
        let luma = &self.frame.planes[0];
        // The filter changes some rows above.
        let start = luma.at(0, area.first_mb_row * 16) - luma.border - 4 * luma.stride;
        let end = start + (area.mb_rows * 16 + 4) * luma.stride;
        self.scratch.data[start..end].copy_from_slice(&luma.data[start..end]);

        let filter = self.filter(level);
        let mut error = 0i32;
        for mb_row in area.first_mb_row..area.first_mb_row + area.mb_rows {
            let has_top_edge = area.is_partial || mb_row > 0;
            filter.filter_luma_row(self.scratch, mb_row, has_top_edge, self.modes.row(mb_row));
        }
        let source = &self.source.planes[0];
        for mb_row in area.first_mb_row..area.first_mb_row + area.mb_rows {
            for x in (0..source.width).step_by(16) {
                let filtered = &self.scratch.data[self.scratch.at(x, mb_row * 16)..];
                let source_mb = &source.data[source.at(x, mb_row * 16)..];
                error = error.wrapping_add(sse::<16>(source_mb, source.stride, filtered, self.scratch.stride) as i32);
            }
        }
        error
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
        let mut errors = [None; MAX_LEVEL as usize + 1];
        let mut middle = i32::from(last_level).max(min_level);
        let mut best = middle;
        let mut best_error = self.error(middle, area);
        errors[middle as usize] = Some(best_error);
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
                // A null error is computed again, which gives the same result.
                let error = errors[level as usize].unwrap_or_else(|| self.error(level, area));
                errors[level as usize] = Some(error);
                if error < best_error {
                    best_error = error;
                    best = level;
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
