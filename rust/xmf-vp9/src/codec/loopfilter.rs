//! Loop filter process (8.8).

use super::edge_filter::Limits;
use super::frame::{MiGrid, MiInfo};
use super::header::{LoopFilterParams, Segmentation};
use super::sample::Sample;
use super::tables::*;

/// Frame-level loop filter setup (8.8.1) plus the per-level limits of 8.8.4.
pub struct LfFrame {
    /// LvlLookup[segment_id][ref][modeType].
    pub lvl: [[[u8; 2]; 4]; 8],
    /// Per filter level.
    limits: [Limits; 64],
    pub mi_rows: usize,
    pub mi_cols: usize,
    pub ss_x: usize,
    pub ss_y: usize,
    pub bit_depth: u8,
}

impl LfFrame {
    pub fn new(
        lf: &LoopFilterParams,
        seg: &Segmentation,
        mi_rows: usize,
        mi_cols: usize,
        ss_x: bool,
        ss_y: bool,
        bit_depth: u8,
    ) -> LfFrame {
        let mut lvl = [[[0u8; 2]; 4]; 8];
        let n_shift = lf.level >> 5;
        for (seg_id, l) in lvl.iter_mut().enumerate() {
            let mut lvl_seg = lf.level as i32;
            if seg.feature_active(seg_id as u8, SEG_LVL_ALT_L) {
                let d = seg.feature_data[seg_id][SEG_LVL_ALT_L] as i32;
                lvl_seg = if seg.abs_or_delta_update {
                    d
                } else {
                    d + lf.level as i32
                };
                lvl_seg = lvl_seg.clamp(0, MAX_LOOP_FILTER);
            }
            if !lf.delta_enabled {
                *l = [[lvl_seg as u8; 2]; 4];
            } else {
                let intra = lvl_seg + ((lf.ref_deltas[0] as i32) << n_shift);
                l[0][0] = intra.clamp(0, MAX_LOOP_FILTER) as u8;
                l[0][1] = l[0][0];
                for rf in 1..4 {
                    for mode in 0..2 {
                        let v = lvl_seg
                            + ((lf.ref_deltas[rf] as i32) << n_shift)
                            + ((lf.mode_deltas[mode] as i32) << n_shift);
                        l[rf][mode] = v.clamp(0, MAX_LOOP_FILTER) as u8;
                    }
                }
            }
        }
        let limits = std::array::from_fn(|level| Limits::new(level as i32, i32::from(lf.sharpness)));
        LfFrame {
            lvl,
            limits,
            mi_rows,
            mi_cols,
            ss_x: ss_x as usize,
            ss_y: ss_y as usize,
            bit_depth,
        }
    }

    fn level(&self, mi: &MiInfo) -> u8 {
        let mode_type = matches!(mi.y_mode, NEARESTMV | NEARMV | NEWMV) as usize;
        let rf = mi.ref_frame[0].max(0) as usize;
        self.lvl[mi.seg_id as usize & 7][rf][mode_type]
    }
}

/// A mutable view of one plane: sample (x, y) of the plane is `data[(y - oy) * stride + x]`.
pub struct PlaneView<'a, S> {
    pub data: &'a mut [S],
    pub stride: usize,
    pub oy: usize,
}

/// Loop filter one superblock (all planes, both passes) at (`row`, `col`) in MI units (8.8.2).
pub fn filter_superblock<S: Sample>(
    views: &mut [PlaneView<'_, S>; 3],
    mi: &MiGrid,
    f: &LfFrame,
    row: usize,
    col: usize,
) {
    let (luma, chroma) = views.split_at_mut(1);
    for (views, sub) in [(luma, [0, 0]), (chroma, [f.ss_y, f.ss_x])] {
        filter_edges::<S, VERTICAL>(views, mi, f, sub, [row, col]);
        filter_edges::<S, HORIZONTAL>(views, mi, f, sub, [row, col]);
    }
}

/// Direction of the edges to filter: the axis of the positions along them, in arrays of a row and a column.
const VERTICAL: usize = 0;
const HORIZONTAL: usize = 1;

/// An edge of a unit of 8x8 samples.
#[derive(Clone, Copy)]
struct Edge {
    /// The transform size that sets how many samples can change.
    size: u8,
    level: u8,
}

/// The edges across a line of units, one for each 4 samples of a superblock.
type EdgeLine = [Option<Edge>; 16];

/// Filters the edges of a superblock that have the direction `ALONG`, in the luma plane or in both chroma planes.
///
/// `sub` is the subsampling of the planes by axis, and `first` the position of the superblock.
fn filter_edges<S: Sample, const ALONG: usize>(
    views: &mut [PlaneView<'_, S>],
    mi: &MiGrid,
    f: &LfFrame,
    sub: [usize; 2],
    first: [usize; 2],
) {
    let step = 1 << sub[ALONG];
    let end = [f.mi_rows, f.mi_cols][ALONG].min(first[ALONG] + 8);
    let is_chroma = views.len() > 1;
    // Two lines have separate samples, so their edges can be filtered together.
    for along in (first[ALONG]..end).step_by(2 * step) {
        let mut start = first;
        start[ALONG] = along;
        let line = edge_line::<ALONG>(mi, f, sub, start, is_chroma);
        start[ALONG] += step;
        let next = if start[ALONG] < end {
            edge_line::<ALONG>(mi, f, sub, start, is_chroma)
        } else {
            [None; 16]
        };
        start[ALONG] = along;
        for view in &mut *views {
            let origin = (((start[0] * 8) >> sub[0]) - view.oy) * view.stride + ((start[1] * 8) >> sub[1]);
            let (next_line, across) = if ALONG == VERTICAL {
                (8 * view.stride, 4)
            } else {
                (8, 4 * view.stride)
            };
            let mut filter = |at: usize, size: u8, limits: &[Limits]| {
                if ALONG == VERTICAL {
                    S::filter_vertical(view.data, at, view.stride, size, limits, f.bit_depth);
                } else {
                    S::filter_horizontal(view.data, at, view.stride, size, limits, f.bit_depth);
                }
            };
            for (i, edges) in line.iter().zip(&next).enumerate() {
                let at = origin + i * across;
                let limits = |edge: &Edge| f.limits[usize::from(edge.level)];
                match edges {
                    (None, None) => {}
                    (Some(a), Some(b)) if a.size == b.size => filter(at, a.size, &[limits(a), limits(b)]),
                    (a, b) => {
                        if let Some(edge) = a {
                            filter(at, edge.size, &[limits(edge)]);
                        }
                        if let Some(edge) = b {
                            filter(at + next_line, edge.size, &[limits(edge)]);
                        }
                    }
                }
            }
        }
    }
}

/// Finds the edges that cross a line of units of 8x8 samples of a superblock, from the unit at `start`. Those edges have
/// the direction `ALONG`.
///
/// A unit has the modes of its first MI. This goes across the edges, from one block or transform to the next, so that
/// large blocks take little time.
fn edge_line<const ALONG: usize>(
    mi: &MiGrid,
    f: &LfFrame,
    sub: [usize; 2],
    start: [usize; 2],
    is_chroma: bool,
) -> EdgeLine {
    let mut line = [None; 16];
    let across = 1 - ALONG;
    let last = [f.mi_rows, f.mi_cols][across];
    let end = last.min(start[across] + 8);
    // Number of MIs of the blocks across the edges, by block size.
    let block_lengths = if ALONG == VERTICAL {
        &NUM_8X8_WIDE
    } else {
        &NUM_8X8_HIGH
    };
    // Half of this unit is outside the picture.
    let is_last_column = ALONG == HORIZONTAL && sub[1] == 1 && start[1] + 1 == f.mi_cols;
    let mut position = start[across];
    while position < end {
        let mut unit = start;
        unit[across] = position;
        let mode = mi.at(unit[0], unit[1]);
        let tx_size = if is_chroma { uv_tx_size(mode, f) } else { mode.tx_size };
        let size = if sub[across] == 1 {
            mode.sb_size.max(BLOCK_16X16)
        } else {
            mode.sb_size
        };
        let block_length = usize::from(block_lengths[usize::from(size)]);
        let has_residual = mode.ref_frame[0] <= INTRA_FRAME || !mode.skip;
        // Distance between edges, in MIs. The sizes are powers of two, and the blocks are aligned to them.
        let step = if has_residual {
            ((1 << tx_size >> 1).max(1) << sub[across]).min(block_length)
        } else {
            block_length
        };
        // In units of 4 samples.
        let offset = ((position - start[across]) * 2) >> sub[across];
        let is_last = sub[across] == 1 && position + 1 == last;
        let level = f.level(mode);
        if level > 0 {
            if position > 0 {
                let size = match tx_size {
                    TX_4X4 if offset % 8 == 0 => TX_8X8,
                    TX_4X4 | TX_8X8 => tx_size,
                    _ if is_last => TX_8X8,
                    _ => TX_16X16,
                };
                line[offset & 15] = Some(Edge { size, level });
            }
            if has_residual && tx_size == TX_4X4 && !is_last && !is_last_column {
                line[(offset + 1) & 15] = Some(Edge { size: TX_4X4, level });
            }
        }
        position = (position | (step - 1)) + 1;
    }
    line
}

/// Transform size of the chroma planes of a block.
fn uv_tx_size(mode: &MiInfo, f: &LfFrame) -> u8 {
    if mode.sb_size < BLOCK_8X8 {
        TX_4X4
    } else {
        let size = SS_SIZE_LOOKUP[usize::from(mode.sb_size)][f.ss_x][f.ss_y].min(12);
        mode.tx_size.min(MAX_TXSIZE[usize::from(size)])
    }
}
