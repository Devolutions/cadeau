//! How superblocks are cut into blocks: `decode_partition()` in section 5.11.4 of the specification.

use super::{Coder, TileCoder};
use crate::entropy::Cdf;
use crate::error::{DecodeError, Result};
use crate::types::{BlockSize, Partition};

impl Partition {
    /// Returns the size of the blocks and their positions in the square, in quarters of its side.
    ///
    /// The ones that start outside of the frame are not coded.
    pub fn blocks(self, square: BlockSize) -> Option<impl Iterator<Item = (usize, usize, BlockSize)>> {
        // The large size is `block_size()`, and the small one is a quarter of the square.
        const LARGE: bool = false;
        const SMALL: bool = true;
        let blocks: &[(usize, usize, bool)] = match self {
            Self::None => &[(0, 0, LARGE)],
            Self::Horizontal => &[(0, 0, LARGE), (2, 0, LARGE)],
            Self::Vertical => &[(0, 0, LARGE), (0, 2, LARGE)],
            Self::Split => &[(0, 0, LARGE), (0, 2, LARGE), (2, 0, LARGE), (2, 2, LARGE)],
            Self::HorizontalA => &[(0, 0, SMALL), (0, 2, SMALL), (2, 0, LARGE)],
            Self::HorizontalB => &[(0, 0, LARGE), (2, 0, SMALL), (2, 2, SMALL)],
            Self::VerticalA => &[(0, 0, SMALL), (2, 0, SMALL), (0, 2, LARGE)],
            Self::VerticalB => &[(0, 0, LARGE), (0, 2, SMALL), (2, 2, SMALL)],
            Self::Horizontal4 => &[(0, 0, LARGE), (1, 0, LARGE), (2, 0, LARGE), (3, 0, LARGE)],
            Self::Vertical4 => &[(0, 0, LARGE), (0, 1, LARGE), (0, 2, LARGE), (0, 3, LARGE)],
        };
        let large = self.block_size(square)?;
        let small = Self::Split.block_size(square).unwrap_or(large);
        let place = move |&(row, column, is_small): &(usize, usize, bool)| {
            let side4 = square.width4();
            (
                row * side4 / 4,
                column * side4 / 4,
                if is_small { small } else { large },
            )
        };
        Some(blocks.iter().map(place))
    }
}

impl<C: Coder> TileCoder<'_, C> {
    /// Codes how a square is cut. When a part of it is outside of the frame, only some partitions can be written.
    ///
    /// # Errors
    ///
    /// Fails when there is no such partition for this size, with 4:2:0 subsampling.
    pub fn code_partition(
        &mut self,
        row: usize,
        column: usize,
        square: BlockSize,
        partition: Partition,
    ) -> Result<Partition> {
        let half = square.width4() / 2;
        let has_rows = row + half < self.frame.rows;
        let has_columns = column + half < self.frame.columns;
        if square == BlockSize::B4x4 {
            return Ok(Partition::None);
        }
        if !has_rows && !has_columns {
            return Ok(Partition::Split);
        }

        let log2 = square.width4_log2();
        let above = self.map.get(row.wrapping_sub(1), column);
        let left = self.map.get(row, column.wrapping_sub(1));
        let context = usize::from(above.is_some_and(|block| block.size.width4_log2() < log2))
            + 2 * usize::from(left.is_some_and(|block| block.size.height4_log2() < log2));
        let cdfs = &mut self.cdfs.modes;
        let coder = &mut self.coder;

        let partition = if has_rows && has_columns {
            match square {
                BlockSize::B8x8 => coder.choice(&mut cdfs.partition_8[context], &Partition::ALL[..4], partition),
                BlockSize::B128x128 => coder.choice(&mut cdfs.partition_128[context], &Partition::ALL[..8], partition),
                _ => coder.choice(&mut cdfs.partition[log2 - 2][context], Partition::ALL, partition),
            }
        } else {
            use Partition::*;
            // A block that is cut along the edge of the frame, or cut in four. The first one also gets the probability
            // of the partitions that are not possible here.
            let (cut, mut splits): (_, &[_]) = if has_columns {
                (
                    Horizontal,
                    &[Vertical, Split, HorizontalA, VerticalA, VerticalB, Vertical4],
                )
            } else {
                (
                    Vertical,
                    &[Horizontal, Split, HorizontalA, HorizontalB, VerticalA, Horizontal4],
                )
            };
            if square == BlockSize::B128x128 {
                splits = &splits[..5];
            }
            let probability: u16 = match square {
                BlockSize::B8x8 => sum(&cdfs.partition_8[context], &splits[..2]),
                BlockSize::B128x128 => sum(&cdfs.partition_128[context], splits),
                _ => sum(&cdfs.partition[log2 - 2][context], splits),
            };
            let is_split = coder.flag(&mut Cdf::from_probability(probability), partition == Split);
            if is_split {
                Split
            } else {
                cut
            }
        };
        // Other sizes do not exist when they are cut like this.
        if partition.block_size(square).is_none() {
            return Err(DecodeError::Corrupt("a block has a wrong partition"));
        }
        Ok(partition)
    }
}

/// Returns the probability of one of these partitions.
fn sum<const LEN: usize>(cdf: &Cdf<LEN>, partitions: &[Partition]) -> u16 {
    partitions
        .iter()
        .map(|partition| cdf.probability(partition.index()))
        .sum()
}
