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

/// A block, for the filter.
pub struct Block {
    pub size: u8,
    /// Of the kind of plane that is filtered.
    pub tx_size: u8,
    pub has_residual: bool,
    pub level: u8,
}

/// The blocks of a picture, and how to filter them.
pub trait Blocks {
    /// Number of rows and columns of MIs.
    fn size(&self) -> [usize; 2];

    /// Subsampling of the rows and of the columns of the chroma planes.
    fn subsampling(&self) -> [usize; 2];

    fn bit_depth(&self) -> u8;

    /// The limits of each level.
    fn limits(&self) -> &[Limits; 64];

    /// The block at a row and a column of MIs.
    fn at(&self, row: usize, column: usize, is_chroma: bool) -> Block;
}

/// The blocks of a decoded frame.
pub struct Decoded<'a>(pub &'a MiGrid, pub &'a LfFrame);

impl Blocks for Decoded<'_> {
    #[inline]
    fn size(&self) -> [usize; 2] {
        [self.1.mi_rows, self.1.mi_cols]
    }

    #[inline]
    fn subsampling(&self) -> [usize; 2] {
        [self.1.ss_y, self.1.ss_x]
    }

    #[inline]
    fn bit_depth(&self) -> u8 {
        self.1.bit_depth
    }

    #[inline]
    fn limits(&self) -> &[Limits; 64] {
        &self.1.limits
    }

    #[inline]
    fn at(&self, row: usize, column: usize, is_chroma: bool) -> Block {
        let mode = self.0.at(row, column);
        Block {
            size: mode.sb_size,
            tx_size: if is_chroma {
                uv_tx_size(mode, self.1)
            } else {
                mode.tx_size
            },
            has_residual: mode.ref_frame[0] <= INTRA_FRAME || !mode.skip,
            level: self.1.level(mode),
        }
    }
}

/// A mutable view of one plane: sample (x, y) of the plane is `data[(y - oy) * stride + x]`.
pub struct PlaneView<'a, S> {
    pub data: &'a mut [S],
    pub stride: usize,
    pub oy: usize,
}

/// Loop filter one superblock (all planes, both passes) at (`row`, `col`) in MI units (8.8.2).
pub fn filter_superblock<S: Sample>(views: &mut [PlaneView<'_, S>; 3], blocks: &impl Blocks, row: usize, col: usize) {
    let (luma, chroma) = views.split_at_mut(1);
    for (views, sub) in [(luma, [0, 0]), (chroma, blocks.subsampling())] {
        let units = Units::new(blocks, sub, [row, col], views.len() > 1);
        for view in views {
            let origin = (((row * 8) >> sub[0]) - view.oy) * view.stride + ((col * 8) >> sub[1]);
            filter_vertical_edges(view, origin, &units, blocks);
            filter_horizontal_edges(view, origin, &units, blocks);
        }
    }
}

/// Axis of the positions, in arrays of a row and a column.
const ROWS: usize = 0;
const COLUMNS: usize = 1;

/// The units at the rows, and at the columns, that are multiples of 1, 2, 4 and 8.
const MULTIPLES: [[u64; 4]; 2] = [
    [u64::MAX, 0x00FF_00FF_00FF_00FF, 0x0000_00FF_0000_00FF, 0xFF],
    [
        u64::MAX,
        0x5555_5555_5555_5555,
        0x1111_1111_1111_1111,
        0x0101_0101_0101_0101,
    ],
];

/// The edges to filter in one direction, by how many samples can change. There is a bit for each unit.
#[derive(Clone, Copy, Default)]
struct Edges {
    /// At the start of the unit, for each of the transform sizes that set the filter.
    size_16: u64,
    size_8: u64,
    size_4: u64,
    /// In the middle of the unit, between transforms of 4x4 samples.
    middle: u64,
}

impl Edges {
    /// The edges of the rows from `row`, in the order of the filters: the transform size, the distance to the start of
    /// the units in samples, and which units have such an edge.
    #[inline(always)]
    fn of_rows(&self, row: usize) -> [(u8, usize, u64); 4] {
        [
            (TX_16X16, 0, self.size_16 >> (8 * row)),
            (TX_8X8, 0, self.size_8 >> (8 * row)),
            (TX_4X4, 0, self.size_4 >> (8 * row)),
            (TX_4X4, 4, self.middle >> (8 * row)),
        ]
    }
}

/// What to filter in a superblock of a plane, by units of 8x8 samples.
///
/// The unit at a row and a column has the bit `8 * row + column` of the masks.
struct Units {
    /// The edges between rows, and those between columns.
    edges: [Edges; 2],
    /// A byte for each unit, by row.
    levels: [u64; 8],
}

impl Units {
    /// Finds the edges of the superblock at `first`, with the subsampling `sub` of the plane.
    ///
    /// A unit has the modes of its first MI. This goes from one block to the next, so that large blocks take little time.
    fn new(blocks: &impl Blocks, sub: [usize; 2], first: [usize; 2], is_chroma: bool) -> Self {
        let mut units = Units {
            edges: [Edges::default(); 2],
            levels: [0; 8],
        };
        // Rows and columns of MIs in the picture.
        let size = blocks.size();
        let inside = [ROWS, COLUMNS].map(|axis| (size[axis] - first[axis]).min(8));
        let mut left = rectangle([ROWS, COLUMNS].map(|axis| inside[axis].div_ceil(1 << sub[axis])));
        // The units that are half outside the picture.
        let is_half = [ROWS, COLUMNS].map(|axis| {
            if sub[axis] == 1 && inside[axis] % 2 == 1 {
                MULTIPLES[axis][3] << (inside[axis] / 2 * [8, 1][axis])
            } else {
                0
            }
        });
        let all = left;
        while left != 0 {
            let unit = left.trailing_zeros() as usize;
            let (row, column) = (unit / 8, unit % 8);
            let block = blocks.at(first[0] + (row << sub[0]), first[1] + (column << sub[1]), is_chroma);
            let size = usize::from(block.size);
            let [height, width] = [NUM_8X8_HIGH[size] >> sub[0], NUM_8X8_WIDE[size] >> sub[1]].map(|n| n.max(1));
            let bits = (rectangle([height.into(), width.into()]) << unit) & all;
            left &= !bits;
            if block.level == 0 {
                continue;
            }
            for levels in &mut units.levels[row..(row + usize::from(height)).min(8)] {
                let lanes = u64::MAX >> (64 - 8 * width);
                *levels |= ((u64::from(block.level) * 0x0101_0101_0101_0101) & lanes) << (8 * column);
            }
            for (axis, length) in [(ROWS, height), (COLUMNS, width)] {
                // Distance between edges. The sizes are powers of two, and the blocks are aligned to them.
                let step = if block.has_residual {
                    (1 << block.tx_size >> 1).max(1).min(length)
                } else {
                    length
                };
                let mut starts = bits & MULTIPLES[axis][step.trailing_zeros() as usize & 3];
                if first[axis] == 0 {
                    starts &= !MULTIPLES[axis][3];
                }
                let edges = &mut units.edges[axis];
                match block.tx_size {
                    TX_4X4 => {
                        edges.size_8 |= starts & MULTIPLES[axis][2];
                        edges.size_4 |= starts & !MULTIPLES[axis][2];
                        if block.has_residual {
                            let is_half = is_half[axis] | if axis == ROWS { is_half[COLUMNS] } else { 0 };
                            edges.middle |= bits & !is_half;
                        }
                    }
                    TX_8X8 => edges.size_8 |= starts,
                    _ => {
                        edges.size_16 |= starts & !is_half[axis];
                        edges.size_8 |= starts & is_half[axis];
                    }
                }
            }
        }
        units
    }

    #[inline(always)]
    fn limits<'a>(&self, blocks: &'a impl Blocks, row: usize, column: usize) -> &'a Limits {
        &blocks.limits()[(self.levels[row & 7] >> (8 * column)) as usize & 63]
    }
}

/// The units in the first rows and columns.
#[inline(always)]
fn rectangle([rows, columns]: [usize; 2]) -> u64 {
    (MULTIPLES[COLUMNS][3] >> (64 - 8 * rows)) * (0xFF >> (8 - columns))
}

/// Filters across the edges between columns.
///
/// Two rows of units have separate samples, so they can be filtered together.
fn filter_vertical_edges<S: Sample>(view: &mut PlaneView<'_, S>, origin: usize, units: &Units, blocks: &impl Blocks) {
    for row in (0..8).step_by(2) {
        let edges = units.edges[COLUMNS].of_rows(row);
        let used = edges.iter().fold(0, |used, (_, _, units)| used | units);
        let mut columns = (used | used >> 8) & 0xFF;
        while columns != 0 {
            let column = columns.trailing_zeros() as usize;
            columns &= columns - 1;
            let limits = [row, row + 1].map(|row| units.limits(blocks, row, column));
            for (size, offset, units) in edges {
                let at = origin + 8 * row * view.stride + 8 * column + offset;
                let (at, filtered) = match (units >> column & 1 != 0, units >> (column + 8) & 1 != 0) {
                    (true, true) => (at, 0..2),
                    (true, false) => (at, 0..1),
                    (false, true) => (at + 8 * view.stride, 1..2),
                    (false, false) => continue,
                };
                S::filter_vertical(view.data, at, view.stride, size, &limits[filtered], blocks.bit_depth());
            }
        }
    }
}

/// Filters across the edges between rows. Units next to each other can be filtered together.
fn filter_horizontal_edges<S: Sample>(view: &mut PlaneView<'_, S>, origin: usize, units: &Units, blocks: &impl Blocks) {
    let all = &units.edges[ROWS];
    let used = all.size_16 | all.size_8 | all.size_4 | all.middle;
    for row in (0..8).filter(|row| (used >> (8 * row)) & 0xFF != 0) {
        for (size, offset, edges) in all.of_rows(row) {
            let mut columns = edges & 0xFF;
            while columns != 0 {
                let column = columns.trailing_zeros() as usize;
                let at = origin + (8 * row + offset) * view.stride + 8 * column;
                // 1 when the next unit is filtered too.
                let next = (columns >> column >> 1 & 1) as usize;
                let limits = [column, column + next].map(|column| units.limits(blocks, row, column));
                columns &= !((1 << column) | (1 << (column + next)));
                S::filter_horizontal(view.data, at, view.stride, size, &limits[..=next], blocks.bit_depth());
            }
        }
    }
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
