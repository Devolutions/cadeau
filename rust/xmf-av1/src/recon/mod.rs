//! Reconstruction of the samples of a tile, from the description of its blocks.
//!
//! The decoder and the encoder use it, so that they get the same samples.

mod dequant;
mod inter;
mod intra;

use std::ops::Range;

pub use dequant::Dequantizer;
pub use inter::SCALE_BITS;

use crate::block::{Block, BlockInfo, BlockMap, FrameInfo};
use crate::header::{MotionType, REFS_PER_FRAME};
use crate::memory::{filled, OutOfMemory};
use crate::picture::{resize_planes, Plane};
use crate::predict::inter::{FilterMemory, Half, ReferencePlane, SourceBuffer};
use crate::predict::intra::Edges;
use crate::predict::warp::{Shear, WarpParams};
use crate::predict::MAX_BLOCK;
use crate::sample::Sample;
use crate::types::TxSize;

/// A frame that the blocks come from.
#[derive(Debug, Clone, Copy)]
pub struct Reference<'a, S> {
    pub planes: [ReferencePlane<'a, S>; 3],
    /// `xScale` and `yScale`, or `None` when both frames have the same size.
    pub scale: Option<(i32, i32)>,
}

/// The references of a frame, from `LAST_FRAME`.
pub type ReferenceList<'a, S> = [Option<Reference<'a, S>>; REFS_PER_FRAME];

/// What is around a block. The second values are for the chroma planes, whose block can start before.
#[derive(Debug, Clone, Copy, Default)]
pub struct Surroundings {
    has_above: [bool; 2],
    has_left: [bool; 2],
    /// Whether a block around has a smooth mode.
    is_smooth: [bool; 2],
}

/// Samples of a tile that are done, and what is needed to make the next ones.
///
/// The positions are those in the tile.
#[derive(Debug, Clone)]
pub struct Reconstruction<'a, S> {
    frame: &'a FrameInfo<'a>,
    references: &'a ReferenceList<'a, S>,
    global_warps: [Option<(WarpParams, Shear)>; REFS_PER_FRAME],
    pub planes: [Plane<S>; 3],
    /// Samples of the tile before those of each plane. It is negative when a plane starts with other rows.
    first_samples: [usize; 3],
    /// First row and column of the tile, in units of 4 samples.
    origin: (usize, usize),
    /// Subsampling of the columns and of the rows of the chroma planes.
    shifts: (u32, u32),
    /// Parts of the superblock that are done.
    done: [DoneMask; 3],
    scratch: Scratch<S>,
}

/// Memory for the predictions, which does not have to be the one of the same tile.
#[derive(Debug, Clone)]
pub struct Scratch<S> {
    edges: Edges<S>,
    source: SourceBuffer<S>,
    filter: FilterMemory,
    halves: [Vec<Half>; 2],
    other: Vec<S>,
    mask: Vec<u8>,
}

impl<S: Sample> Scratch<S> {
    pub fn new() -> Result<Self, OutOfMemory> {
        const LEN: usize = MAX_BLOCK * MAX_BLOCK;
        Ok(Self {
            edges: Edges::default(),
            source: SourceBuffer::new()?,
            filter: FilterMemory::new()?,
            halves: [filled(Half::default(), LEN)?, filled(Half::default(), LEN)?],
            other: filled(S::default(), LEN)?,
            mask: filled(0, LEN)?,
        })
    }
}

impl<'a, S: Sample> Reconstruction<'a, S> {
    /// Starts a tile. The positions are in units of 4 samples, and `planes` give their memory.
    pub fn new(
        frame: &'a FrameInfo<'a>,
        references: &'a ReferenceList<'a, S>,
        rows: &Range<usize>,
        columns: &Range<usize>,
        mut planes: [Plane<S>; 3],
    ) -> Result<Self, OutOfMemory> {
        let (colour, side) = (&frame.sequence.colour, frame.superblock4());
        resize_planes(&mut planes, colour, side, (rows.len(), columns.len()), 0)?;
        let mut recon = Self::with_scratch(frame, references, (rows.start, columns.start), Scratch::new()?);
        recon.planes = planes;
        Ok(recon)
    }

    /// Starts a tile at a row and a column, with the memory of another one. It needs [`Self::set_planes`] before the
    /// first block.
    pub fn with_scratch(
        frame: &'a FrameInfo<'a>,
        references: &'a ReferenceList<'a, S>,
        origin: (usize, usize),
        scratch: Scratch<S>,
    ) -> Self {
        let colour = &frame.sequence.colour;
        let shifts = (u32::from(colour.subsampling_x), u32::from(colour.subsampling_y));
        let global_warps = frame.header.global_motion.map(|motion| {
            let is_warp = motion.kind > MotionType::Translation;
            let shear = is_warp.then(|| Shear::new(&motion.params)).flatten();
            shear.map(|shear| (motion.params, shear))
        });
        Self {
            frame,
            references,
            global_warps,
            planes: Default::default(),
            first_samples: [0; 3],
            origin,
            shifts,
            done: [DoneMask::default(); 3],
            scratch,
        }
    }

    /// Goes on in other planes, which start with `margin` rows of luma samples and then have the tile from `row`, in
    /// units of 4 samples. The last of the rows before must have the samples above.
    pub fn set_planes(&mut self, planes: [Plane<S>; 3], row: usize, margin: usize) {
        self.planes = planes;
        for plane in 0..3 {
            let y = self.shifts(plane).1;
            let stride = self.planes[plane].stride;
            self.first_samples[plane] = (((row * 4) >> y) * stride).wrapping_sub((margin >> y) * stride);
        }
    }

    pub fn into_scratch(self) -> Scratch<S> {
        self.scratch
    }

    /// Where a sample of the tile is in the memory of a plane.
    #[inline(always)]
    fn position(&self, plane: usize, row: usize, column: usize) -> usize {
        (row * self.planes[plane].stride + column).wrapping_sub(self.first_samples[plane])
    }

    fn bit_depth(&self) -> u8 {
        self.frame.sequence.colour.bit_depth
    }

    /// Subsampling of the columns and of the rows of a plane.
    #[inline(always)]
    fn shifts(&self, plane: usize) -> (u32, u32) {
        if plane == 0 {
            (0, 0)
        } else {
            self.shifts
        }
    }

    /// Row and column of a block in a plane, in units of 4 samples.
    #[inline(always)]
    pub fn place(&self, block: &Block, plane: usize) -> (usize, usize) {
        let (x, y) = self.shifts(plane);
        ((block.row - self.origin.0) >> y, (block.column - self.origin.1) >> x)
    }

    /// Prepares a superblock: `clear_block_decoded_flags()`. The position is in units of 4 samples of the frame.
    pub fn start_superblock(&mut self, map: &BlockMap, row: usize, column: usize) {
        let side = self.frame.superblock4();
        for plane in 0..self.frame.sequence.colour.plane_count() {
            let (x, y) = self.shifts(plane);
            let columns_left = (map.columns().end - column) >> x;
            let rows_left = (map.rows().end - row) >> y;
            self.done[plane].start(side >> y, rows_left, columns_left);
        }
    }

    /// Looks at the blocks around one.
    pub fn surroundings(&self, map: &BlockMap, block: &Block) -> Surroundings {
        let (row, column) = (block.row, block.column);
        let is_smooth_luma = |block: &BlockInfo| block.y_mode.is_smooth();
        let above = map.get(row.wrapping_sub(1), column);
        let left = map.get(row, column.wrapping_sub(1));
        let mut around = Surroundings {
            has_above: [above.is_some(); 2],
            has_left: [left.is_some(); 2],
            is_smooth: [
                above.is_some_and(is_smooth_luma) || left.is_some_and(is_smooth_luma),
                false,
            ],
        };
        if block.has_chroma {
            let is_smooth = |block: &BlockInfo| block.refs[0] <= 0 && block.uv_mode.is_smooth();
            // The first block of the chroma samples, and then the one in its corner, which has the chroma mode.
            let (x, y) = (self.shifts.0 as usize, self.shifts.1 as usize);
            let (first_row, first_column) = (row & !y, column & !x);
            let above = map.get(first_row.wrapping_sub(1), column | x);
            let left = map.get(row | y, first_column.wrapping_sub(1));
            around.has_above[1] = above.is_some();
            around.has_left[1] = left.is_some();
            around.is_smooth[1] = above.is_some_and(is_smooth) || left.is_some_and(is_smooth);
        }
        around
    }

    /// Says that a transform is done. The position is in units of 4 samples of the plane.
    #[inline(always)]
    pub fn finish_transform(&mut self, plane: usize, (row, column): (usize, usize), size: TxSize) {
        let side = self.frame.superblock4();
        let (x, y) = self.shifts(plane);
        let (row, column) = (row & ((side >> y) - 1), column & ((side >> x) - 1));
        self.done[plane].add(row, column, size);
    }
}

/// `BlockDecoded`: which parts of a superblock are done, in units of 4 samples.
///
/// There is a row before the first one, and a bit before the first one of each row.
#[derive(Debug, Clone, Copy)]
struct DoneMask([u64; 34]);

impl Default for DoneMask {
    fn default() -> Self {
        Self([0; 34])
    }
}

impl DoneMask {
    /// What is above and on the left is done, until the end of the tile.
    fn start(&mut self, rows: usize, rows_left: usize, columns_left: usize) {
        self.0 = [0; 34];
        self.0[0] = (1 << (columns_left.min(33) + 1)) - 1;
        self.0[1..=rows.min(rows_left)].fill(1);
    }

    #[inline(always)]
    fn add(&mut self, row: usize, column: usize, size: TxSize) {
        let bits = ((1u64 << size.width4()) - 1) << (column + 1);
        let end = (row + 1 + size.height4()).min(self.0.len());
        self.0[row + 1..end].iter_mut().for_each(|line| *line |= bits);
    }

    #[inline(always)]
    fn has_above_right(&self, row: usize, column: usize, size: TxSize) -> bool {
        self.0[row] >> (column + size.width4() + 1) & 1 == 1
    }

    #[inline(always)]
    fn has_below_left(&self, row: usize, column: usize, size: TxSize) -> bool {
        self.0[row + size.height4() + 1] >> column & 1 == 1
    }
}
