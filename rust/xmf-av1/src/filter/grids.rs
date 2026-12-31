//! What the filters after the prediction need to know about the blocks, by position.

use wide::u8x16;

use crate::block::{BlockInfo, FrameInfo};
use crate::memory::OutOfMemory;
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

    /// Calls `work` with the position of each cell whose left edge is filtered, in at least one of two rows.
    #[inline(always)]
    pub fn for_each_left(rows: [&[Self]; 2], mut work: impl FnMut(usize)) {
        for start in (0..rows[0].len()).step_by(16) {
            let cells = Self::load(&rows[0][start..]) | Self::load(&rows[1][start..]);
            // This moves the bit to the top of the bytes.
            let mut marks = (cells + cells).move_mask();
            while marks != 0 {
                work(start + marks.trailing_zeros() as usize);
                marks &= marks - 1;
            }
        }
    }

    /// Calls `work` with the position of each pair of cells where at least one of the edges above is filtered.
    #[inline(always)]
    pub fn for_each_above(row: &[Self], mut work: impl FnMut(usize)) {
        for start in (0..row.len()).step_by(16) {
            let marks = Self::load(&row[start..]).move_mask();
            let mut marks = (marks | marks >> 1) & 0x5555;
            while marks != 0 {
                work(start + marks.trailing_zeros() as usize);
                marks &= marks - 1;
            }
        }
    }

    /// The first 16 cells. When there are fewer, the last lanes are zeros.
    #[inline(always)]
    fn load(cells: &[Self]) -> u8x16 {
        // Each case makes its own vector. With one array for both, the compiler builds it byte by byte.
        match cells.first_chunk::<16>() {
            Some(cells) => u8x16::new(cells.map(|cell| cell.0)),
            None => Self::load_last(cells),
        }
    }

    #[cold]
    #[inline(never)]
    fn load_last(cells: &[Self]) -> u8x16 {
        u8x16::new(std::array::from_fn(|index| cells.get(index).map_or(0, |cell| cell.0)))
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
    /// Subsampling of the columns and of the rows of the chroma planes.
    shifts: (usize, usize),
}

impl BlockGrids {
    /// The size is in units of 4 samples.
    pub fn new(frame: &FrameInfo<'_>, rows: usize, columns: usize) -> Result<Self, OutOfMemory> {
        let mut grids = Self::default();
        grids.reset(frame, rows, columns)?;
        Ok(grids)
    }

    /// Removes all values, and takes another size.
    pub fn reset(&mut self, frame: &FrameInfo<'_>, rows: usize, columns: usize) -> Result<(), OutOfMemory> {
        let colour = &frame.sequence.colour;
        let header = frame.header;
        self.shifts = (usize::from(colour.subsampling_x), usize::from(colour.subsampling_y));
        let size_if = |is_used: bool, (y, x): (usize, usize)| if is_used { (rows >> y, columns >> x) } else { (0, 0) };

        let has_loop_filter = Self::uses_loop_filter(frame);
        let luma = size_if(has_loop_filter, (0, 0));
        let chroma = size_if(has_loop_filter && !colour.is_monochrome, (self.shifts.1, self.shifts.0));
        self.edges[0].reset(luma.0, luma.1, EdgeCell::default())?;
        self.edges[1].reset(chroma.0, chroma.1, EdgeCell::default())?;
        self.levels.reset(luma.0, luma.1, [0; 4])?;

        let coded = size_if(header.cdef.is_some(), (1, 1));
        self.is_coded.reset(coded.0, coded.1, false)?;
        let (rows, columns) = size_if(header.cdef.is_some(), (0, 0));
        self.cdef.reset(rows.div_ceil(16), columns.div_ceil(16), NO_CDEF)
    }

    pub fn uses_loop_filter(frame: &FrameInfo<'_>) -> bool {
        let levels = frame.header.loop_filter.levels;
        levels[0] > 0 || levels[1] > 0
    }

    pub fn has_loop_filter(&self) -> bool {
        self.levels.rows() > 0
    }

    /// Stores a block. The positions are those in the grids.
    pub fn set_block(&mut self, (row, column): (usize, usize), block: &BlockInfo, levels: [u8; 4]) {
        let size = (block.size.height4(), block.size.width4());
        self.levels.fill((row, column), size, levels);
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
        // Only the first cells are at the edges of the transform.
        let (above, left) = (EdgeCell(cell.0 & !EdgeCell::LEFT), EdgeCell(cell.0 & !EdgeCell::ABOVE));
        let inside = EdgeCell(cell.0 & !(EdgeCell::LEFT | EdgeCell::ABOVE));
        grid.fill_lines((row, column), (size.height4(), size.width4()), |line, index| {
            let (first, others) = if index == 0 { (cell, above) } else { (left, inside) };
            line.fill(others);
            line[0] = first;
        });
    }

    /// Stores what a superblock says about CDEF.
    pub fn set_cdef(&mut self, (row, column): (usize, usize), superblock: BlockSize, indices: [Option<u8>; 4]) {
        let side = superblock.width4() / 16;
        for (place, index) in indices.into_iter().enumerate().take(side * side) {
            let place = (row / 16 + place / side, column / 16 + place % side);
            self.cdef.fill(place, (1, 1), index.unwrap_or(NO_CDEF));
        }
    }

    /// Copies rows of a whole frame to this, which has the size of these rows. `row` is in units of 4 samples.
    pub fn load(&mut self, frame: &Self, row: usize) {
        let y = self.shifts.1;
        self.edges[0].load(&frame.edges[0], row);
        self.edges[1].load(&frame.edges[1], row >> y);
        self.levels.load(&frame.levels, row);
        self.is_coded.load(&frame.is_coded, row / 2);
        self.cdef.load(&frame.cdef, row / 16);
    }

    /// Copies the values of a tile to its position, in units of 4 samples.
    pub fn paste(&mut self, (row, column): (usize, usize), tile: &Self) {
        let (x, y) = self.shifts;
        self.edges[0].paste(row, column, &tile.edges[0]);
        self.edges[1].paste(row >> y, column >> x, &tile.edges[1]);
        self.levels.paste(row, column, &tile.levels);
        self.is_coded.paste(row / 2, column / 2, &tile.is_coded);
        self.cdef.paste(row / 16, column / 16, &tile.cdef);
    }
}
