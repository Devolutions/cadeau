//! Deblocking filters, applied to a frame before it is shown and used as a reference.

use core::ops::Range;
use std::sync::Mutex;

use crate::common::edge_filter::{EdgeFilter, Limits};
use crate::common::frame::{FrameBuffer, Part, PlaneBuffer, RowSamples};
use crate::common::modes::{MbMode, ModeInfo, RefFrame};
use crate::common::predict::MbPosition;
use crate::common::wavefront::lock;

/// Strongest filter level.
pub(crate) const MAX_LEVEL: i32 = 63;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum FilterKind {
    #[default]
    Normal,
    /// Luma only, and changes one sample on each side of an edge.
    Simple,
}

/// Offsets that the reference frame and the mode of a macroblock add to its filter level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct LevelDeltas {
    pub(crate) by_ref_frame: [i8; 4],
    /// For [`MbMode::Blocks`], [`MbMode::ZeroMv`], other whole vectors, and [`MbMode::SplitMv`].
    pub(crate) by_mode: [i8; 4],
}

/// Which edges of a macroblock to filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Edges {
    /// Those between columns, which are the first ones.
    Vertical,
    Horizontal,
}

/// Filter of a whole frame.
#[derive(Debug, Clone)]
pub(crate) struct LoopFilter {
    kind: FilterKind,
    /// Level by segment, reference frame and class of mode.
    levels: [[[u8; 4]; 4]; 4],
    /// By level.
    limits: [Limits; 64],
}

impl LoopFilter {
    /// `segment_levels` is the level of each segment, before the deltas.
    pub(crate) fn new(
        kind: FilterKind,
        segment_levels: [u8; 4],
        sharpness: u8,
        deltas: Option<&LevelDeltas>,
        is_key_frame: bool,
    ) -> Self {
        let clamp = |level: i32| level.clamp(0, MAX_LEVEL) as u8;
        let levels = segment_levels.map(|segment_level| {
            let Some(deltas) = deltas else {
                return [[segment_level; 4]; 4];
            };
            core::array::from_fn(|ref_frame| {
                let level = i32::from(segment_level) + i32::from(deltas.by_ref_frame[ref_frame]);
                core::array::from_fn(|mode_class| {
                    // Only 4x4 modes have a delta in intra macroblocks.
                    if ref_frame == RefFrame::Intra as usize && mode_class != 0 {
                        clamp(level)
                    } else {
                        clamp(level + i32::from(deltas.by_mode[mode_class]))
                    }
                })
            })
        });
        Self {
            kind,
            levels,
            limits: core::array::from_fn(|level| Limits::new(level as u8, sharpness, is_key_frame)),
        }
    }

    /// Level of a macroblock.
    #[inline]
    pub(crate) fn level(&self, info: &ModeInfo) -> u8 {
        let mode_class = match info.mode {
            MbMode::Blocks => 0,
            MbMode::Dc | MbMode::Vertical | MbMode::Horizontal | MbMode::TrueMotion | MbMode::ZeroMv => 1,
            MbMode::NearestMv | MbMode::NearMv | MbMode::NewMv => 2,
            MbMode::SplitMv => 3,
        };
        self.levels[usize::from(info.segment_id)][info.ref_frame as usize][mode_class]
    }

    /// Filters rows of macroblocks, from `first_mb_row`. The rows above must be filtered before.
    ///
    /// Each edge depends on the one before, so the processor waits a lot. It does more at once when edges that do not
    /// depend on each other alternate: those of luma and chroma, and those of different rows.
    pub(crate) fn filter_rows<const ROWS: usize>(
        &self,
        frame: &mut FrameBuffer,
        first_mb_row: usize,
        infos: [&[ModeInfo]; ROWS],
    ) {
        let first_mb = MbPosition {
            row: first_mb_row,
            col: 0,
        };
        self.filter_part(frame, first_mb, infos);
    }

    /// Same as [`filter_rows`](Self::filter_rows), for some macroblocks of each row. `infos` only has these ones.
    fn filter_part<const ROWS: usize>(
        &self,
        frame: &mut FrameBuffer,
        first_mb: MbPosition,
        infos: [&[ModeInfo]; ROWS],
    ) {
        /// How many macroblocks each row is behind the row above. The next macroblock above changes what is needed.
        const DELAY: usize = 2;

        let mb_cols = infos.iter().map(|infos| infos.len()).max().unwrap_or(0);
        for step in 0..mb_cols + DELAY * ROWS.saturating_sub(1) {
            for edges in [Edges::Vertical, Edges::Horizontal] {
                let mbs = || {
                    infos.iter().enumerate().filter_map(|(i, infos)| {
                        let col = step.checked_sub(DELAY * i)?;
                        let position = MbPosition {
                            row: first_mb.row + i,
                            col: first_mb.col + col,
                        };
                        Some((position, infos.get(col)?))
                    })
                };
                for (position, info) in mbs() {
                    self.filter_luma(&mut frame.planes[0], position, position.row > 0, info, edges);
                }
                for (position, info) in mbs() {
                    self.filter_chroma(frame, position, info, edges);
                }
            }
        }
    }

    /// Filters some macroblocks of a row of a frame that several threads share.
    ///
    /// `window` has the row, not filtered. The frame has the row above, filtered up to the macroblock after `cols`. This
    /// gives it the samples that do not change any more.
    pub(crate) fn filter_shared_row(
        &self,
        rows: &[Mutex<RowSamples<'_>>],
        row: usize,
        cols: Range<usize>,
        infos: &[ModeInfo],
        window: &mut FrameBuffer,
    ) {
        /// The filter of an edge changes less than this on each side.
        const SIDE: usize = 8;

        if cols.is_empty() {
            return;
        }
        let all_lines = Part::of_mbs(&cols);
        let last_lines = Part {
            lines: 16 - SIDE..16,
            ..all_lines.clone()
        };
        if row > 0 {
            window.copy_from_row(row - 1, &last_lines, &lock(&rows[row - 1]));
        }
        let first_mb = MbPosition { row, col: cols.start };
        self.filter_part(window, first_mb, [&infos[cols.clone()]]);
        if row > 0 {
            window.copy_to_row(row - 1, &last_lines, &mut lock(&rows[row - 1]));
        }
        // The next edge still changes the last columns.
        let end = if cols.end == infos.len() { 0 } else { SIDE };
        let part = Part {
            xs: all_lines.xs.start.saturating_sub(SIDE)..all_lines.xs.end - end,
            ..all_lines
        };
        window.copy_to_row(row, &part, &mut lock(&rows[row]));
    }

    /// Filters the edges of the luma of a macroblock in a direction: first the vertical ones, then the horizontal ones.
    ///
    /// `has_top_edge` tells whether to filter the edge with the macroblock above.
    #[inline]
    pub(crate) fn filter_luma(
        &self,
        plane: &mut PlaneBuffer,
        MbPosition { row, col }: MbPosition,
        has_top_edge: bool,
        info: &ModeInfo,
        edges: Edges,
    ) {
        let (mb_edge, block_edge) = match self.kind {
            FilterKind::Normal => (EdgeFilter::Macroblock, EdgeFilter::Block),
            FilterKind::Simple => (EdgeFilter::SimpleMacroblock, EdgeFilter::SimpleBlock),
        };
        let Some(limits) = self.limits(info) else {
            return;
        };
        let (position, stride) = (plane.at(col * 16, row * 16), plane.stride);
        match edges {
            Edges::Vertical if has_inner_edges(info) => {
                block_edge.filter_macroblock_vertical((col > 0).then_some(mb_edge), plane, position, limits);
            }
            Edges::Vertical => {
                if col > 0 {
                    mb_edge.filter_vertical(plane, position, limits);
                }
            }
            Edges::Horizontal => {
                if has_top_edge {
                    mb_edge.filter_horizontal(plane, position, limits);
                }
                if has_inner_edges(info) {
                    for y in [4, 8, 12] {
                        block_edge.filter_horizontal(plane, position + y * stride, limits);
                    }
                }
            }
        }
    }

    /// Same as [`filter_luma`](Self::filter_luma) for the chroma. The simple filter does nothing.
    #[allow(clippy::inline_always)] // Several callers would make the compiler leave it out.
    #[inline(always)]
    fn filter_chroma(
        &self,
        frame: &mut FrameBuffer,
        MbPosition { row, col }: MbPosition,
        info: &ModeInfo,
        edges: Edges,
    ) {
        if self.kind == FilterKind::Simple {
            return;
        }
        let Some(limits) = self.limits(info) else {
            return;
        };
        // Together, a row of both planes has as many samples as a row of luma.
        let [_, planes @ ..] = &mut frame.planes;
        let (mb_edge, block_edge) = (EdgeFilter::Macroblock, EdgeFilter::Block);
        let (position, stride) = (planes[0].at(col * 8, row * 8), planes[0].stride);
        match edges {
            Edges::Vertical if has_inner_edges(info) => {
                let left_edge = (col > 0).then_some(mb_edge);
                block_edge.filter_macroblock_vertical_chroma(left_edge, planes, position, limits);
            }
            Edges::Vertical => {
                if col > 0 {
                    mb_edge.filter_vertical_chroma(planes, position, limits);
                }
            }
            Edges::Horizontal => {
                if row > 0 {
                    mb_edge.filter_horizontal_chroma(planes, position, limits);
                }
                if has_inner_edges(info) {
                    block_edge.filter_horizontal_chroma(planes, position + 4 * stride, limits);
                }
            }
        }
    }

    /// Returns `None` if the macroblock is not filtered.
    #[inline]
    fn limits(&self, info: &ModeInfo) -> Option<&Limits> {
        let level = self.level(info);
        (level > 0).then(|| &self.limits[usize::from(level)])
    }
}

/// Whether the edges between the blocks of a macroblock are filtered.
#[inline]
pub(crate) fn has_inner_edges(info: &ModeInfo) -> bool {
    info.mode.is_4x4() || !info.skip_coeff
}
