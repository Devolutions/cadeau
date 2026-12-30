//! What the filters after the prediction need to know about the blocks, by position.

use crate::block::{BlockInfo, FrameInfo};
use crate::picture::Grid;
use crate::types::{BlockSize, TxSize};

/// Transform that covers a block of 4x4, and whether the edges of this block are filtered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EdgeCell(u8);

impl EdgeCell {
    const LEFT: u8 = 1 << 6;
    const ABOVE: u8 = 1 << 7;

    /// `has_left` and `has_above` tell if the filter applies to the edges of the transform.
    pub fn new(size: TxSize, has_left: bool, has_above: bool) -> Self {
        let sides = (size.width_log2() - 2) | (size.height_log2() - 2) << 3;
        Self(sides as u8 | if has_left { Self::LEFT } else { 0 } | if has_above { Self::ABOVE } else { 0 })
    }

    /// Logarithm of the width of the transform, from 0 for 4 samples.
    #[inline(always)]
    pub fn width(self) -> u8 {
        self.0 & 7
    }

    #[inline(always)]
    pub fn height(self) -> u8 {
        self.0 >> 3 & 7
    }

    /// Whether the left edge of this block of 4x4 is filtered.
    #[inline(always)]
    pub fn has_left(self) -> bool {
        self.0 & Self::LEFT != 0
    }

    #[inline(always)]
    pub fn has_above(self) -> bool {
        self.0 & Self::ABOVE != 0
    }
}

/// Value of [`BlockGrids::cdef`] for blocks of 64x64 without filter.
pub const NO_CDEF: u8 = u8::MAX;

/// Values for the blocks of a tile, or of the whole frame.
#[derive(Debug, Clone, Default)]
pub struct BlockGrids {
    /// For luma and for chroma, by blocks of 4x4 samples of the plane. Empty when the loop filter is off.
    pub edges: [Grid<EdgeCell>; 2],
    /// Levels of the loop filter, by blocks of 4x4 luma samples.
    pub levels: Grid<[u8; 4]>,
    /// Whether each block of 8x8 luma samples has a residual. Empty when CDEF is off.
    pub is_coded: Grid<bool>,
    /// Index of the strengths of CDEF for each block of 64x64, or [`NO_CDEF`].
    pub cdef: Grid<u8>,
    /// Segments, by blocks of 4x4. Empty when the frame has none.
    pub segments: Grid<u8>,
    /// Subsampling of the columns and of the rows of the chroma planes.
    shifts: (usize, usize),
}

impl BlockGrids {
    /// The size is in units of 4 samples.
    pub fn new(frame: &FrameInfo<'_>, rows: usize, columns: usize) -> Self {
        let colour = &frame.sequence.colour;
        let header = frame.header;
        let shifts = (usize::from(colour.subsampling_x), usize::from(colour.subsampling_y));
        let mut grids = Self {
            shifts,
            ..Self::default()
        };
        let levels = header.loop_filter.levels;
        if levels[0] > 0 || levels[1] > 0 {
            grids.edges[0] = Grid::new(rows, columns, EdgeCell::default());
            if !colour.is_monochrome {
                grids.edges[1] = Grid::new(rows >> shifts.1, columns >> shifts.0, EdgeCell::default());
            }
            grids.levels = Grid::new(rows, columns, [0; 4]);
        }
        if header.cdef.is_some() {
            grids.is_coded = Grid::new(rows / 2, columns / 2, false);
            grids.cdef = Grid::new(rows.div_ceil(16), columns.div_ceil(16), NO_CDEF);
        }
        if header.segmentation.is_enabled {
            grids.segments = Grid::new(rows, columns, 0);
        }
        grids
    }

    pub fn has_loop_filter(&self) -> bool {
        self.levels.rows() > 0
    }

    /// Stores a block. The positions are those in the grids.
    pub fn set_block(&mut self, (row, column): (usize, usize), block: &BlockInfo, levels: [u8; 4]) {
        let size = (block.size.height4(), block.size.width4());
        self.levels.fill((row, column), size, levels);
        self.segments.fill((row, column), size, block.segment);
        if !block.skip {
            let size = (size.0.div_ceil(2), size.1.div_ceil(2));
            self.is_coded.fill((row / 2, column / 2), size, true);
        }
    }

    /// Stores a transform. The position is in units of 4 samples of the plane.
    #[inline(always)]
    pub fn set_transform(&mut self, plane: usize, (row, column): (usize, usize), size: TxSize, cell: EdgeCell) {
        let grid = &mut self.edges[usize::from(plane > 0)];
        // Both chroma planes have the same transforms.
        if plane == 2 || grid.rows() == 0 {
            return;
        }
        let (height, width) = (size.height4(), size.width4());
        grid.fill((row, column), (height, width), EdgeCell(cell.0 & 63));
        grid.fill((row, column), (1, width), EdgeCell(cell.0 & !EdgeCell::LEFT));
        grid.fill((row, column), (height, 1), EdgeCell(cell.0 & !EdgeCell::ABOVE));
        grid.fill((row, column), (1, 1), cell);
    }

    /// Stores what a superblock says about CDEF.
    pub fn set_cdef(&mut self, (row, column): (usize, usize), superblock: BlockSize, indices: [Option<u8>; 4]) {
        let side = superblock.width4() / 16;
        for (place, index) in indices.into_iter().enumerate().take(side * side) {
            let place = (row / 16 + place / side, column / 16 + place % side);
            self.cdef.fill(place, (1, 1), index.unwrap_or(NO_CDEF));
        }
    }

    /// Copies the values of a tile to its position, in units of 4 samples.
    pub fn paste(&mut self, (row, column): (usize, usize), tile: &Self) {
        let (x, y) = self.shifts;
        self.edges[0].paste(row, column, &tile.edges[0]);
        self.edges[1].paste(row >> y, column >> x, &tile.edges[1]);
        self.levels.paste(row, column, &tile.levels);
        self.is_coded.paste(row / 2, column / 2, &tile.is_coded);
        self.cdef.paste(row / 16, column / 16, &tile.cdef);
        self.segments.paste(row, column, &tile.segments);
    }
}
