//! What the blocks leave along an edge for the contexts of the next ones.

use super::MAX_COLOURS;
use crate::memory::{resize, OutOfMemory};
use crate::types::TxSize;

/// State along the lower edge of the blocks above, or along the right edge of the blocks on the left.
///
/// The positions are in units of 4 samples from the start of the tile. The columns on the left are also those of the
/// whole tile.
#[derive(Debug, Clone, Default)]
pub struct EdgeContexts {
    /// For each plane, `LevelContext` in the 6 lower bits, and `DcContext` in the 2 higher ones.
    coefs: [Vec<u8>; 3],
    /// `get_above_tx_width()` or `get_left_tx_height()`, in samples.
    pub(super) tx_sides: Vec<u8>,
    /// `SegPredContext`
    pub(super) predicts_segment: Vec<bool>,
    /// Colours of the last block that has a palette, for luma and for U.
    pub(super) palettes: Vec<[[u16; MAX_COLOURS]; 2]>,
}

/// Units that a block can have after the end of the tile.
const MARGIN: usize = 32;

impl EdgeContexts {
    /// Goes back to the start of a tile whose edge has this length.
    pub fn reset(&mut self, len: usize) -> Result<(), OutOfMemory> {
        let len = len + MARGIN;
        for coefs in &mut self.coefs {
            coefs.clear();
            resize(coefs, len, 0)?;
        }
        self.tx_sides.clear();
        resize(&mut self.tx_sides, len, 64)?;
        self.predicts_segment.clear();
        resize(&mut self.predicts_segment, len, false)?;
        // These are only read where a block says that it has a palette.
        resize(&mut self.palettes, len, [[0; MAX_COLOURS]; 2])
    }

    /// Returns the contexts of `count` units.
    #[inline(always)]
    fn coefs(&self, plane: usize, start: usize, count: usize) -> &[u8] {
        &self.coefs[plane][start..start + count]
    }

    /// Stores the contexts of a transform. `end` is the one of the frame: what is after it does not count.
    #[inline(always)]
    pub fn set_coefs(&mut self, plane: usize, start: usize, count: usize, end: usize, level_sum: u8, dc_category: u8) {
        let value = level_sum | dc_category << 6;
        self.coefs[plane][start..(start + count).min(end.max(start))].fill(value);
    }

    pub fn clear_coefs(&mut self, plane: usize, start: usize, count: usize) {
        self.coefs[plane][start..start + count].fill(0);
    }
}

/// Contexts of the first symbols of a transform.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CoefContexts {
    /// Context of `all_zero`.
    pub all_zero: usize,
    /// Context of `dc_sign`.
    pub dc_sign: usize,
}

impl CoefContexts {
    /// Finds the contexts of a transform at a position in units of 4 samples of the plane.
    ///
    /// `is_whole_block` tells if the transform covers the block in this plane.
    #[inline]
    pub fn new(
        above: &EdgeContexts,
        left: &EdgeContexts,
        plane: usize,
        (row, column): (usize, usize),
        size: TxSize,
        is_whole_block: bool,
    ) -> Self {
        let above = above.coefs(plane, column, size.width4());
        let left = left.coefs(plane, row, size.height4());

        // Bit 6 is for negative values, and bit 7 for positive ones.
        let sign = |values: &[u8]| -> i32 {
            let signs = values
                .iter()
                .map(|value| i32::from(value >> 7) - i32::from(value >> 6 & 1));
            signs.sum()
        };
        let dc_sign = match (sign(above) + sign(left)).signum() {
            0 => 0,
            -1 => 1,
            _ => 2,
        };

        let all_zero = if plane == 0 {
            let largest = |values: &[u8]| values.iter().map(|value| value & 63).max().unwrap_or(0);
            let (top, left) = (largest(above), largest(left));
            match (top.min(left), top.max(left)) {
                _ if is_whole_block => 0,
                (0, 0) => 1,
                (0, high) => 2 + usize::from(high > 3),
                (_, 0..=3) => 4,
                (1..=3, _) => 5,
                _ => 6,
            }
        } else {
            let is_coded = |values: &[u8]| usize::from(values.iter().any(|value| *value != 0));
            7 + is_coded(above) + is_coded(left) + if is_whole_block { 0 } else { 3 }
        };
        Self { all_zero, dc_sign }
    }
}
