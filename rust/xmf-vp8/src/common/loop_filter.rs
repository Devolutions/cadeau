//! Deblocking filters, applied to a frame before it is shown and used as a reference.

use crate::common::edge_filter::{EdgeFilter, Limits};
use crate::common::frame::{FrameBuffer, PlaneBuffer};
use crate::common::modes::{MbMode, ModeInfo, RefFrame};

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

    fn level(&self, info: &ModeInfo) -> u8 {
        let mode_class = match info.mode {
            MbMode::Blocks => 0,
            MbMode::Dc | MbMode::Vertical | MbMode::Horizontal | MbMode::TrueMotion | MbMode::ZeroMv => 1,
            MbMode::NearestMv | MbMode::NearMv | MbMode::NewMv => 2,
            MbMode::SplitMv => 3,
        };
        self.levels[usize::from(info.segment_id)][info.ref_frame as usize][mode_class]
    }

    /// Filters a row of macroblocks. The rows above must be filtered before.
    pub(crate) fn filter_row(&self, frame: &mut FrameBuffer, mb_row: usize, infos: &[ModeInfo]) {
        self.filter_luma_row(&mut frame.planes[0], mb_row, mb_row > 0, infos);
        self.filter_chroma_row(frame, mb_row, infos);
    }

    /// Filters the luma of a row of macroblocks.
    ///
    /// `has_top_edge` tells whether to filter the edge with the row above.
    pub(crate) fn filter_luma_row(
        &self,
        plane: &mut PlaneBuffer,
        mb_row: usize,
        has_top_edge: bool,
        infos: &[ModeInfo],
    ) {
        let (mb_edge, block_edge) = match self.kind {
            FilterKind::Normal => (EdgeFilter::Macroblock, EdgeFilter::Block),
            FilterKind::Simple => (EdgeFilter::SimpleMacroblock, EdgeFilter::SimpleBlock),
        };
        let stride = plane.stride;
        for (mb_col, info) in infos.iter().enumerate() {
            let Some(limits) = self.limits(info) else {
                continue;
            };
            let position = plane.at(mb_col * 16, mb_row * 16);
            if mb_col > 0 {
                mb_edge.filter_vertical(plane, position, limits);
            }
            if has_inner_edges(info) {
                for x in [4, 8, 12] {
                    block_edge.filter_vertical(plane, position + x, limits);
                }
            }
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

    /// Filters the chroma of a row of macroblocks. The simple filter does nothing.
    pub(crate) fn filter_chroma_row(&self, frame: &mut FrameBuffer, mb_row: usize, infos: &[ModeInfo]) {
        if self.kind == FilterKind::Simple {
            return;
        }
        // Together, a row of both planes has as many samples as a row of luma.
        let [_, planes @ ..] = &mut frame.planes;
        let (mb_edge, block_edge) = (EdgeFilter::Macroblock, EdgeFilter::Block);
        let stride = planes[0].stride;
        for (mb_col, info) in infos.iter().enumerate() {
            let Some(limits) = self.limits(info) else {
                continue;
            };
            let position = planes[0].at(mb_col * 8, mb_row * 8);
            if mb_col > 0 {
                mb_edge.filter_vertical_chroma(planes, position, limits);
            }
            if has_inner_edges(info) {
                block_edge.filter_vertical_chroma(planes, position + 4, limits);
            }
            if mb_row > 0 {
                mb_edge.filter_horizontal_chroma(planes, position, limits);
            }
            if has_inner_edges(info) {
                block_edge.filter_horizontal_chroma(planes, position + 4 * stride, limits);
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
fn has_inner_edges(info: &ModeInfo) -> bool {
    info.mode.is_4x4() || !info.skip_coeff
}
