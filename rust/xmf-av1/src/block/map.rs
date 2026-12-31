//! The blocks of a tile, by position.

use std::ops::Range;

use super::BlockInfo;
use crate::memory::{reserve, resize, OutOfMemory};

/// The blocks that are already coded.
#[derive(Debug, Clone, Default)]
pub struct BlockMap {
    /// Position of the tile in units of 4 samples.
    rows: Range<usize>,
    columns: Range<usize>,
    /// Number of the block at each position, from 1. It is 0 where there is none yet.
    numbers: Vec<u32>,
    blocks: Vec<BlockInfo>,
}

impl BlockMap {
    /// Removes all blocks, and takes the size of another tile.
    pub fn reset(&mut self, rows: Range<usize>, columns: Range<usize>) -> Result<(), OutOfMemory> {
        self.numbers.clear();
        resize(&mut self.numbers, rows.len() * columns.len(), 0)?;
        self.blocks.clear();
        self.rows = rows;
        self.columns = columns;
        Ok(())
    }

    /// Makes place for the blocks of the next superblock, so that [`Self::insert`] does not have to.
    pub fn start_superblock(&mut self) -> Result<(), OutOfMemory> {
        /// Blocks of 4x4 in 128x128 samples.
        const MOST: usize = 32 * 32;

        reserve(&mut self.blocks, MOST)
    }

    pub fn rows(&self) -> &Range<usize> {
        &self.rows
    }

    pub fn columns(&self) -> &Range<usize> {
        &self.columns
    }

    /// `is_inside()`: whether a position is in the tile.
    #[inline(always)]
    pub fn contains(&self, row: usize, column: usize) -> bool {
        self.rows.contains(&row) && self.columns.contains(&column)
    }

    /// Returns the block at a position. There is none outside of the tile, and where nothing is coded yet.
    ///
    /// Positions before 0 can wrap.
    #[inline(always)]
    pub fn get(&self, row: usize, column: usize) -> Option<&BlockInfo> {
        if !self.contains(row, column) {
            return None;
        }
        let index = (row - self.rows.start) * self.columns.len() + column - self.columns.start;
        self.blocks.get((self.numbers[index] as usize).wrapping_sub(1))
    }

    /// All blocks, in the order of the stream.
    pub fn blocks(&self) -> &[BlockInfo] {
        &self.blocks
    }

    /// Numbers of the blocks in a row of the tile: 0 where there is none, or else one more than the index in
    /// [`blocks`](Self::blocks).
    pub fn numbers(&self, row: usize) -> &[u32] {
        let columns = self.columns.len();
        &self.numbers[(row - self.rows.start) * columns..][..columns]
    }

    /// Adds a block. Its part outside of the tile is ignored.
    pub fn insert(&mut self, row: usize, column: usize, block: BlockInfo) {
        self.blocks.push(block);
        let number = self.blocks.len() as u32;
        let width = block.size.width4().min(self.columns.end - column);
        let height = block.size.height4().min(self.rows.end - row);
        let start = (row - self.rows.start) * self.columns.len() + column - self.columns.start;
        let lines = self.numbers[start..].chunks_mut(self.columns.len()).take(height);
        match width {
            1 => lines.for_each(|line| line[0] = number),
            2 => lines.for_each(|line| line[..2].fill(number)),
            4 => lines.for_each(|line| line[..4].fill(number)),
            _ => lines.for_each(|line| line[..width].fill(number)),
        }
    }
}
