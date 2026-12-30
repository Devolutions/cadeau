//! Choice of the level of the loop filter.

use crate::common::edge_filter::{min_level_of_horizontal_edge, min_level_of_vertical_edge};
use crate::common::frame::{FrameBuffer, PlaneBuffer};
use crate::common::loop_filter::{has_inner_edges, Edges, FilterKind, LevelDeltas, LoopFilter, MAX_LEVEL};
use crate::common::memory::filled;
use crate::common::modes::{ModeGrid, ModeInfo};
use crate::common::predict::MbPosition;
use crate::encoder::distortion::{row_sse, sse_of_rows};
use crate::encoder::image::Image;

/// What the choice of the level depends on.
pub(crate) struct FilterSearch<'a> {
    pub(crate) image: &'a Image<'a>,
    /// The frame to filter.
    pub(crate) frame: &'a FrameBuffer,
    pub(crate) buffers: &'a mut SearchBuffers,
    pub(crate) modes: &'a ModeGrid,
    pub(crate) kind: FilterKind,
    pub(crate) deltas: &'a LevelDeltas,
    pub(crate) is_key_frame: bool,
    pub(crate) q_index: i32,
}

/// Largest number of levels to compare at once.
const MAX_LEVELS: usize = 3;

/// Number of rows that the filter of an edge reads on each side.
const OVERLAP: usize = 4;

/// Memory for a [`FilterSearch`]. Its content does not matter between two searches.
#[derive(Debug)]
pub(crate) struct SearchBuffers {
    /// Luma of a row of macroblocks, filtered with each level that is compared at once.
    ///
    /// This is the second row of macroblocks of each buffer. The last samples of the first row are those above.
    filtered: [PlaneBuffer; MAX_LEVELS],
    /// What the filters changed in each macroblock of the row.
    changes: Vec<Changes>,
    /// For all macroblocks of the frame.
    unfiltered: Vec<UnfilteredMb>,
}

impl SearchBuffers {
    /// Returns `None` if there is not enough memory.
    pub(crate) fn new(mb_cols: usize, mb_rows: usize) -> Option<Self> {
        let row = || PlaneBuffer::new_luma(mb_cols, 2);
        Some(Self {
            filtered: [row()?, row()?, row()?],
            changes: filled(Changes::default(), mb_cols)?,
            unfiltered: filled(UnfilteredMb::UNKNOWN, mb_cols * mb_rows)?,
        })
    }
}

/// A bit for each level that is compared at once, from the lowest bit.
type LevelMask = u8;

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
struct Changes {
    /// In the rows whose error is computed with this row of macroblocks. They start [`OVERLAP`] rows above it.
    compared_rows: LevelMask,
    /// In the last rows, which the edge below reads.
    bottom: LevelMask,
}

/// What is the same for all levels, so that it is computed once per frame.
#[derive(Debug, Clone, Copy)]
struct UnfilteredMb {
    /// Below these levels, the filter does not change the left edge and the top edge, if their samples did not change
    /// before.
    min_levels: [u8; 2],
    /// Error without the filter, once it is known.
    error: Option<u32>,
}

impl UnfilteredMb {
    /// Nothing is known, so that all levels are filtered.
    const UNKNOWN: Self = Self {
        min_levels: [0; 2],
        error: None,
    };

    fn is_unknown(&self) -> bool {
        self.min_levels == [0; 2]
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

    /// Finds what is the same for all levels, which are around `level`. This must come before the first call of
    /// [`errors`](Self::errors).
    fn prepare(&mut self, level: i32, area: Area) {
        /// How many rows to leave out after a row where this is useless.
        const LEFT_OUT: usize = 3;

        let luma = &self.frame.planes[0];
        let filter = self.filter(level);
        let mut left_out: usize = 0;
        for mb_row in area.first_mb_row..area.first_mb_row + area.mb_rows {
            let infos = self.modes.row(mb_row);
            let unfiltered = &mut self.buffers.unfiltered[mb_row * infos.len()..][..infos.len()];
            unfiltered.fill(UnfilteredMb::UNKNOWN);
            if self.kind == FilterKind::Simple || left_out > 0 {
                left_out = left_out.saturating_sub(1);
                continue;
            }
            let mut unchanged_mbs = 0;
            for (col, (info, unfiltered)) in infos.iter().zip(unfiltered).enumerate() {
                // Most levels change something when there are inner edges.
                if has_inner_edges(info) {
                    continue;
                }
                let position = luma.at(col * 16, mb_row * 16);
                // There are no edges on the sides of the frame.
                let left = (col > 0).then(|| min_level_of_vertical_edge(luma, position));
                let top = (area.is_partial || mb_row > 0).then(|| min_level_of_horizontal_edge(luma, position));
                unfiltered.min_levels = [left, top].map(|level| level.unwrap_or(u8::MAX));
                let level = filter.level(info);
                unchanged_mbs += usize::from(unfiltered.min_levels.iter().all(|&min_level| level < min_level));
            }
            // With noise or many details, the levels change most macroblocks. Keeping track of the changes is slower then.
            if unchanged_mbs < infos.len() / 2 {
                left_out = LEFT_OUT;
            }
        }
    }

    /// Differences between the source and the frame filtered with each level. There are at most [`MAX_LEVELS`].
    ///
    /// This does all steps for a row of macroblocks, then for the next one, because a frame does not fit in the cache.
    /// Where a level changes nothing, there is nothing to filter, and the error is the one without the filter.
    fn errors(&mut self, levels: &[i32], area: Area) -> [i32; MAX_LEVELS] {
        let filters = [0, 1, 2].map(|i| self.filter(levels.get(i).copied().unwrap_or(0)));
        let filters = &filters[..levels.len()];
        let all_levels: LevelMask = (1 << levels.len()) - 1;
        let luma = &self.frame.planes[0];
        let SearchBuffers {
            filtered,
            changes,
            unfiltered,
        } = &mut *self.buffers;
        let filtered = &mut filtered[..levels.len()];
        changes.fill(Changes::default());

        let mut errors = [0u32; MAX_LEVELS];
        let end_mb_row = area.first_mb_row + area.mb_rows;
        for mb_row in area.first_mb_row..end_mb_row {
            let (is_first, is_last) = (mb_row == area.first_mb_row, mb_row + 1 == end_mb_row);
            let has_top_edge = area.is_partial || mb_row > 0;
            // The next row of macroblocks still changes the last rows of samples.
            let start = if is_first { 16 } else { 16 - OVERLAP };
            let end = if is_last { 32 } else { 32 - OVERLAP };
            let infos = self.modes.row(mb_row);
            let unfiltered = &mut unfiltered[mb_row * infos.len()..][..infos.len()];

            // The filter reads some rows above. They are not filtered at the start of a part of the frame.
            let copied = if is_first && has_top_edge { 16 - OVERLAP } else { 16 };
            let luma_start = luma.at(0, mb_row * 16) - (16 - copied) * luma.stride;
            for filtered in &mut *filtered {
                let rows = filtered.at(0, copied)..filtered.at(0, 32);
                let len = rows.len();
                filtered.data[rows].copy_from_slice(&luma.data[luma_start..luma_start + len]);
            }
            // The levels alternate for the same reason as the rows in `LoopFilter::filter_rows`.
            if unfiltered.iter().all(UnfilteredMb::is_unknown) {
                // The same without keeping track of the changes.
                for (col, info) in infos.iter().enumerate() {
                    for edges in [Edges::Vertical, Edges::Horizontal] {
                        for (filter, filtered) in filters.iter().zip(&mut *filtered) {
                            filter.filter_luma(filtered, MbPosition { row: 1, col }, has_top_edge, info, edges);
                        }
                    }
                }
                changes.fill(Changes {
                    compared_rows: all_levels,
                    bottom: all_levels,
                });
                for (filtered, total) in filtered.iter().zip(&mut errors) {
                    for y in start..end {
                        let samples = &filtered.data[filtered.at(0, y)..filtered.at(filtered.width, y)];
                        *total = total.wrapping_add(row_sse(self.image.row(0, mb_row * 16 + y - 16), samples));
                    }
                }
            } else {
                filter_changed_edges(filters, filtered, infos, unfiltered, changes, has_top_edge);
                // The error of a macroblock, for the rows from `start` to `end`.
                let error = |plane: &PlaneBuffer, first_row: usize, col: usize| {
                    let (x, y, rows) = (col * 16, mb_row * 16 + start - 16, end - start);
                    if let Some(src) = self.image.area(0, (x, y), 16, rows) {
                        let samples = &plane.data[plane.at(x, first_row)..];
                        return sse_of_rows(src.data, src.stride, samples, plane.stride, rows);
                    }
                    (0..rows).fold(0u32, |error, row| {
                        let src = &self.image.row(0, y + row)[x..];
                        let samples = &plane.data[plane.at(x, first_row + row)..][..16];
                        error.wrapping_add(row_sse(&src[..src.len().min(16)], samples))
                    })
                };
                for (col, (changes, unfiltered)) in changes.iter().zip(unfiltered).enumerate() {
                    for_each_level(changes.compared_rows, |i| {
                        errors[i] = errors[i].wrapping_add(error(&filtered[i], start, col));
                    });
                    let unchanged = all_levels & !changes.compared_rows;
                    if unchanged != 0 {
                        // The same rows, in the frame.
                        let error = *unfiltered
                            .error
                            .get_or_insert_with(|| error(luma, mb_row * 16 + start - 16, col));
                        for_each_level(unchanged, |i| errors[i] = errors[i].wrapping_add(error));
                    }
                }
            }
            for filtered in &mut *filtered {
                // They are above the next row of macroblocks.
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
        self.prepare(start, area);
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
        self.prepare(middle, area);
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

/// Filters a row of macroblocks with each level, except the edges that a level does not change.
///
/// `changes` has the changes of the row above, and is updated.
fn filter_changed_edges(
    filters: &[LoopFilter],
    filtered: &mut [PlaneBuffer],
    infos: &[ModeInfo],
    unfiltered: &[UnfilteredMb],
    changes: &mut [Changes],
    has_top_edge: bool,
) {
    let mut left_changes = LevelMask::default();
    for (col, (info, unfiltered)) in infos.iter().zip(unfiltered).enumerate() {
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
        if left | top | left_changes | above_changes == 0 {
            changes[col] = Changes::default();
            continue;
        }

        let position = MbPosition { row: 1, col };
        // The lowest level is another one if the samples changed.
        for_each_level(left_changes & !left, |i| {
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
        left_changes = top | left & inner_edges;
        changes[col] = Changes {
            compared_rows: above_changes | left | top,
            bottom: left | top & inner_edges,
        };
    }
}
