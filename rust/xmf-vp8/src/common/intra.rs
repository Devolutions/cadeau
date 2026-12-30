//! Prediction from the neighbors in the same frame.

use crate::common::modes::{BlockMode, MbMode};
use crate::common::rows::read_row;

/// Samples around a square block of `N` samples.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Neighborhood<const N: usize> {
    pub(crate) above: [u8; N],
    pub(crate) left: [u8; N],
    pub(crate) above_left: u8,
    /// Whether the block is not in the first row of the frame. Only matters for [`MbMode::Dc`].
    pub(crate) has_above: bool,
    /// Whether the block is not in the first column of the frame. Only matters for [`MbMode::Dc`].
    pub(crate) has_left: bool,
}

impl<const N: usize> Neighborhood<N> {
    /// Reads the samples around the block at `position` of a plane.
    pub(crate) fn read(plane: &[u8], position: usize, stride: usize, has_above: bool, has_left: bool) -> Self {
        let mut above = [0; N];
        above.copy_from_slice(&plane[position - stride..][..N]);
        let mut left = [0; N];
        for (i, samples) in left.chunks_exact_mut(8).enumerate() {
            // Reading 8 samples just after they were written one by one makes the processor wait.
            let first = position + 8 * i * stride - 1;
            let sample = |y: usize| u64::from(plane[first + y * stride]);
            let column = (0..8).fold(0, |column, y| column | sample(y) << (8 * y));
            samples.copy_from_slice(&column.to_le_bytes());
        }
        Self {
            above,
            left,
            above_left: plane[position - stride - 1],
            has_above,
            has_left,
        }
    }

    /// Predicts the block at the start of `dst`. `mode` is one of the first four modes.
    pub(crate) fn predict(&self, mode: MbMode, dst: &mut [u8], stride: usize) {
        let rows = dst.chunks_mut(stride).take(N);
        match mode {
            MbMode::Vertical => rows.for_each(|row| row[..N].copy_from_slice(&self.above)),
            MbMode::Horizontal => rows.zip(self.left).for_each(|(row, left)| row[..N].fill(left)),
            MbMode::TrueMotion => {
                for (row, left) in rows.zip(self.left) {
                    let base = i16::from(left) - i16::from(self.above_left);
                    for (sample, above) in row[..N].iter_mut().zip(self.above) {
                        *sample = (base + i16::from(above)).clamp(0, 255) as u8;
                    }
                }
            }
            _ => {
                let value = self.average();
                rows.for_each(|row| row[..N].fill(value));
            }
        }
    }

    /// Average of the samples that are in the frame, which is the prediction for [`MbMode::Dc`].
    pub(crate) fn average(&self) -> u8 {
        let n = N as u32;
        let average = match (self.has_above, self.has_left) {
            (true, true) => (sum(&self.above) + sum(&self.left) + n) / (2 * n),
            (true, false) => (sum(&self.above) + n / 2) / n,
            (false, true) => (sum(&self.left) + n / 2) / n,
            (false, false) => 128,
        };
        average as u8
    }
}

/// Sum of samples, whose number is a multiple of 8.
#[inline]
fn sum<const N: usize>(samples: &[u8; N]) -> u32 {
    const EVEN: u64 = 0x00ff_00ff_00ff_00ff;

    let sum_of_8 = |samples: &[u8]| {
        let samples = u64::from_ne_bytes(read_row(samples, 0));
        let pairs = (samples & EVEN) + (samples >> 8 & EVEN);
        // The highest 16 bits of the product are the sum of the four pairs.
        (pairs.wrapping_mul(0x0001_0001_0001_0001) >> 48) as u32
    };
    samples.chunks_exact(8).map(sum_of_8).sum()
}

/// Samples around a 4x4 block.
#[derive(Debug, Clone, Copy)]
pub(crate) struct BlockNeighborhood {
    /// The 4 samples above, then the 4 above on the right.
    pub(crate) above: [u8; 8],
    pub(crate) left: [u8; 4],
    pub(crate) above_left: u8,
}

impl BlockNeighborhood {
    /// Predicts a 4x4 block, and returns its rows.
    pub(crate) fn predict(&self, mode: BlockMode) -> [[u8; 4]; 4] {
        // The samples around the block, from the bottom left to the top right. `edge[4]` is the corner.
        let mut edge = [0u32; 13];
        for i in 0..4 {
            edge[3 - i] = self.left[i].into();
        }
        edge[4] = self.above_left.into();
        for i in 0..8 {
            edge[5 + i] = self.above[i].into();
        }
        let average2 = |i: usize| ((edge[i] + edge[i + 1] + 1) >> 1) as u8;
        // Centered on `edge[i]`.
        let average3 = |i: usize| ((edge[i - 1] + 2 * edge[i] + edge[i + 1] + 2) >> 2) as u8;
        // The first and last samples are repeated.
        let first3 = ((3 * edge[0] + edge[1] + 2) >> 2) as u8;
        let last3 = ((edge[11] + 3 * edge[12] + 2) >> 2) as u8;

        match mode {
            BlockMode::Dc => {
                let sum: u32 = edge[..4].iter().sum::<u32>() + edge[5..9].iter().sum::<u32>();
                [[((sum + 4) >> 3) as u8; 4]; 4]
            }
            BlockMode::TrueMotion => core::array::from_fn(|y| {
                core::array::from_fn(|x| {
                    let sample = edge[3 - y] as i32 + edge[5 + x] as i32 - edge[4] as i32;
                    sample.clamp(0, 255) as u8
                })
            }),
            BlockMode::Vertical => [core::array::from_fn(|x| average3(5 + x)); 4],
            BlockMode::Horizontal => [[average3(3); 4], [average3(2); 4], [average3(1); 4], [first3; 4]],
            BlockMode::LeftDown => {
                core::array::from_fn(|y| core::array::from_fn(|x| if x + y == 6 { last3 } else { average3(6 + x + y) }))
            }
            BlockMode::RightDown => core::array::from_fn(|y| core::array::from_fn(|x| average3(4 + x - y))),
            BlockMode::VerticalRight => {
                let (row0, row1) = (
                    [average2(4), average2(5), average2(6), average2(7)],
                    [average3(4), average3(5), average3(6), average3(7)],
                );
                [
                    row0,
                    row1,
                    [average3(3), row0[0], row0[1], row0[2]],
                    [average3(2), row1[0], row1[1], row1[2]],
                ]
            }
            BlockMode::VerticalLeft => [
                [average2(5), average2(6), average2(7), average2(8)],
                [average3(6), average3(7), average3(8), average3(9)],
                [average2(6), average2(7), average2(8), average3(10)],
                [average3(7), average3(8), average3(9), average3(11)],
            ],
            BlockMode::HorizontalDown => {
                let pairs = |i: usize| [average2(i), average3(i + 1)];
                let [row0, row1, row2, row3] = [pairs(3), pairs(2), pairs(1), pairs(0)];
                [
                    [row0[0], row0[1], average3(5), average3(6)],
                    [row1[0], row1[1], row0[0], row0[1]],
                    [row2[0], row2[1], row1[0], row1[1]],
                    [row3[0], row3[1], row2[0], row2[1]],
                ]
            }
            BlockMode::HorizontalUp => {
                let last = self.left[3];
                [
                    [average2(2), average3(2), average2(1), average3(1)],
                    [average2(1), average3(1), average2(0), first3],
                    [average2(0), first3, last, last],
                    [last; 4],
                ]
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_are_added() {
        assert_eq!(sum(&[255; 16]), 16 * 255);
        for i in 0..8 {
            let mut samples = [1; 8];
            samples[i] = 200;
            assert_eq!(sum(&samples), 207);
        }
    }
}
