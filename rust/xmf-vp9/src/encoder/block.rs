//! What the encoder remembers of each block, and the contexts that depend on the blocks around it.

use std::collections::TryReserveError;
use std::ops::Range;

use super::picture::try_filled;
use crate::codec::frame::Mv;
use crate::codec::probs::FrameContext;
use crate::codec::spec_tables::KF_Y_MODE_PROBS;
use crate::codec::tables::{
    BLOCK_8X8, B_HEIGHT_LOG2, B_WIDTH_LOG2, DCT_DCT, DC_PRED, GOLDEN_FRAME, INTRA_FRAME, LAST_FRAME, MAX_TXSIZE,
    MI_WIDTH_LOG2, MODE2TXFM, NUM_8X8_HIGH, NUM_8X8_WIDE, SS_SIZE_LOOKUP, TX_4X4,
};

/// Values of the partition symbol.
pub const PARTITION_NONE: usize = 0;
pub const PARTITION_HORIZONTAL: usize = 1;
pub const PARTITION_VERTICAL: usize = 2;
pub const PARTITION_SPLIT: usize = 3;

/// The interpolation filters, as they are coded.
pub const EIGHTTAP: u8 = 0;
pub const EIGHTTAP_SMOOTH: u8 = 1;
pub use crate::codec::interpolate::BILINEAR;
/// Number of filters that a block can choose from. An intra block has this value instead of a filter.
pub const SWITCHABLE_FILTERS: u8 = 3;

/// The mode of a block. The grid of the frame has a copy for each 8x8 samples.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ModeInfo {
    pub size: u8,
    pub mode: u8,
    pub uv_mode: u8,
    pub tx_size: u8,
    pub skip: bool,
    pub filter: u8,
    pub reference: i8,
    /// Modes of the four quarters of a block that is smaller than 8x8.
    pub sub_modes: [u8; 4],
    pub mv: Mv,
}

impl ModeInfo {
    #[inline]
    pub fn is_inter(&self) -> bool {
        self.reference > INTRA_FRAME
    }

    /// Mode of one of the quarters, for the contexts of key frames.
    #[inline]
    pub fn intra_mode(&self, quarter: usize) -> u8 {
        if self.is_inter() {
            DC_PRED
        } else {
            self.luma_mode(quarter)
        }
    }

    #[inline]
    pub fn luma_mode(&self, quarter: usize) -> u8 {
        if self.size < BLOCK_8X8 {
            self.sub_modes[quarter]
        } else {
            self.mode
        }
    }

    /// Transform size of the chroma planes.
    #[inline]
    pub fn uv_tx_size(&self, chroma_shift: usize) -> u8 {
        if self.size < BLOCK_8X8 {
            TX_4X4
        } else {
            self.tx_size
                .min(MAX_TXSIZE[usize::from(plane_block_size(self.size, chroma_shift))])
        }
    }

    /// Transform type of the luma blocks of a lossy frame.
    #[inline]
    pub fn tx_type(&self, tx_size: u8, quarter: usize) -> u8 {
        match tx_size {
            0 if self.is_inter() => DCT_DCT,
            0 => MODE2TXFM[usize::from(self.luma_mode(quarter))],
            1 | 2 => MODE2TXFM[usize::from(self.mode)],
            _ => DCT_DCT,
        }
    }
}

/// Size of a block in a plane whose width and height are divided by `1 << shift`. Blocks smaller than 8x8 count as 8x8.
#[inline]
pub fn plane_block_size(size: u8, shift: usize) -> u8 {
    SS_SIZE_LOOKUP[usize::from(size.max(BLOCK_8X8))][shift][shift]
}

/// The partition of a square block of size `size` whose first part has size `part`.
#[inline]
pub fn partition_of(size: u8, part: u8) -> usize {
    let same_width = B_WIDTH_LOG2[usize::from(part)] == B_WIDTH_LOG2[usize::from(size)];
    let same_height = B_HEIGHT_LOG2[usize::from(part)] == B_HEIGHT_LOG2[usize::from(size)];
    match (same_width, same_height) {
        (true, true) => PARTITION_NONE,
        (true, false) => PARTITION_HORIZONTAL,
        (false, true) => PARTITION_VERTICAL,
        (false, false) => PARTITION_SPLIT,
    }
}

/// The modes of a tile.
#[derive(Clone, Debug, Default)]
pub struct ModeGrid {
    /// Size of the frame, in units of 8x8 samples.
    pub rows: usize,
    pub columns: usize,
    /// First column of the tile, and number of its columns.
    first: usize,
    width: usize,
    pub modes: Vec<ModeInfo>,
}

impl ModeGrid {
    /// The grid of a tile, in a frame with these numbers of rows and columns of 8x8 samples.
    pub fn new(rows: usize, columns: usize, tile: &Range<usize>) -> Result<Self, TryReserveError> {
        Ok(ModeGrid {
            rows,
            columns,
            first: tile.start,
            width: tile.len(),
            modes: try_filled(ModeInfo::default(), rows * tile.len())?,
        })
    }

    /// Number of a position in the tile.
    #[inline]
    pub fn index(&self, row: usize, column: usize) -> usize {
        row * self.width + column - self.first
    }

    #[inline]
    pub fn at(&self, row: usize, column: usize) -> &ModeInfo {
        &self.modes[self.index(row, column)]
    }

    /// Stores the mode of a block in all the positions that it covers.
    #[inline]
    pub fn fill(&mut self, row: usize, column: usize, mode: &ModeInfo) {
        let height = usize::from(NUM_8X8_HIGH[usize::from(mode.size)]).min(self.rows - row);
        let width = usize::from(NUM_8X8_WIDE[usize::from(mode.size)]).min(self.columns - column);
        let start = self.index(row, column);
        for line in self.modes[start..].chunks_mut(self.width).take(height) {
            line[..width].fill(*mode);
        }
    }

    pub fn neighbors(&self, row: usize, column: usize, first_column: usize) -> Neighbors {
        Neighbors {
            above: (row > 0).then(|| *self.at(row - 1, column)),
            left: (column > first_column).then(|| *self.at(row, column - 1)),
        }
    }
}

/// The blocks above and on the left of the current one.
#[derive(Clone, Copy, Debug, Default)]
pub struct Neighbors {
    pub above: Option<ModeInfo>,
    pub left: Option<ModeInfo>,
}

impl Neighbors {
    #[inline]
    pub fn skip_context(&self) -> usize {
        let skipped = |block: Option<ModeInfo>| usize::from(block.is_some_and(|block| block.skip));
        skipped(self.above) + skipped(self.left)
    }

    #[inline]
    pub fn inter_context(&self) -> usize {
        match (self.above, self.left) {
            (Some(above), Some(left)) => match (above.is_inter(), left.is_inter()) {
                (false, false) => 3,
                (true, true) => 0,
                _ => 1,
            },
            (Some(edge), None) | (None, Some(edge)) => 2 * usize::from(!edge.is_inter()),
            (None, None) => 0,
        }
    }

    #[inline]
    pub fn filter_context(&self) -> usize {
        const NONE: u8 = SWITCHABLE_FILTERS;
        let filter = |block: Option<ModeInfo>| block.map_or(NONE, |block| block.filter);
        let context = match (filter(self.left), filter(self.above)) {
            (left, above) if left == above => left,
            (NONE, above) => above,
            (left, NONE) => left,
            _ => NONE,
        };
        usize::from(context)
    }

    /// Context of the symbol that tells the last frame from the two other references.
    pub fn last_context(&self) -> usize {
        let is_last = |block: ModeInfo| usize::from(block.reference == LAST_FRAME);
        match (self.above, self.left) {
            (Some(above), Some(left)) => match (above.is_inter(), left.is_inter()) {
                (false, false) => 2,
                (true, false) => 4 * is_last(above),
                (false, true) => 4 * is_last(left),
                (true, true) => 2 * is_last(above) + 2 * is_last(left),
            },
            (Some(edge), None) | (None, Some(edge)) if edge.is_inter() => 4 * is_last(edge),
            _ => 2,
        }
    }

    /// Context of the symbol that tells the golden frame from the alternate one.
    pub fn golden_context(&self) -> usize {
        let is_golden = |block: ModeInfo| usize::from(block.reference == GOLDEN_FRAME);
        let edge_context = |block: ModeInfo| match block.reference {
            LAST_FRAME => 3,
            _ => 4 * is_golden(block),
        };
        match (self.above, self.left) {
            (Some(above), Some(left)) => match (above.is_inter(), left.is_inter()) {
                (false, false) => 2,
                (true, false) => edge_context(above),
                (false, true) => edge_context(left),
                (true, true) => match (above.reference, left.reference) {
                    (LAST_FRAME, LAST_FRAME) => 3,
                    (LAST_FRAME, _) => 4 * is_golden(left),
                    (_, LAST_FRAME) => 4 * is_golden(above),
                    _ => 2 * is_golden(above) + 2 * is_golden(left),
                },
            },
            (Some(edge), None) | (None, Some(edge)) if edge.is_inter() && edge.reference != LAST_FRAME => {
                4 * is_golden(edge)
            }
            _ => 2,
        }
    }

    /// Context of the transform size of a block of size `size`.
    pub fn tx_size_context(&self, size: u8) -> usize {
        let largest = MAX_TXSIZE[usize::from(size)];
        let of = |block: Option<ModeInfo>| block.map(|block| if block.skip { largest } else { block.tx_size });
        let (above, left) = (of(self.above), of(self.left));
        let above_size = above.or(left).unwrap_or(largest);
        let left_size = left.or(above).unwrap_or(largest);
        usize::from(above_size + left_size > largest)
    }

    /// Probabilities of the luma mode of a quarter of a block, in a key frame.
    #[inline]
    pub fn key_mode_probs(&self, current: &ModeInfo, quarter: usize) -> &'static [u8] {
        let (above, left) = self.edge_modes(current, quarter);
        &KF_Y_MODE_PROBS[(usize::from(above) * 10 + usize::from(left)) * 9..][..9]
    }

    /// Modes above and on the left of a quarter of a block.
    #[inline]
    pub fn edge_modes(&self, current: &ModeInfo, quarter: usize) -> (u8, u8) {
        let of = |block: Option<ModeInfo>, quarter| block.map_or(DC_PRED, |block| block.intra_mode(quarter));
        let above = if quarter < 2 {
            of(self.above, quarter + 2)
        } else {
            current.sub_modes[quarter - 2]
        };
        let left = if quarter % 2 == 0 {
            of(self.left, quarter + 1)
        } else {
            current.sub_modes[quarter - 1]
        };
        (above, left)
    }
}

/// Probabilities of the transform size of a block of size `size`.
#[inline]
pub fn tx_probs(probs: &FrameContext, size: u8, context: usize) -> &[u8; 3] {
    &probs.tx[usize::from(MAX_TXSIZE[usize::from(size)])][context]
}

/// The partition sizes above and on the left, one value for each 8 samples.
#[derive(Clone, Debug, Default)]
pub struct PartitionContext {
    pub above: Vec<u8>,
    pub left: [u8; 8],
}

impl PartitionContext {
    #[inline]
    pub fn context(&self, row: usize, column: usize, size: u8) -> usize {
        let log2 = usize::from(MI_WIDTH_LOG2[usize::from(size)]);
        let above = usize::from(self.above[column] >> log2) & 1;
        let left = usize::from(self.left[row % 8] >> log2) & 1;
        left * 2 + above + log2 * 4
    }

    /// Notes that the block of size `size` has parts of size `part`.
    #[inline]
    pub fn update(&mut self, row: usize, column: usize, part: u8, size: u8) {
        let blocks = usize::from(NUM_8X8_WIDE[usize::from(size)]);
        self.above[column..column + blocks].fill((15 << B_WIDTH_LOG2[usize::from(part)]) & 15);
        self.left[row % 8..][..blocks].fill((15 << B_HEIGHT_LOG2[usize::from(part)]) & 15);
    }
}
