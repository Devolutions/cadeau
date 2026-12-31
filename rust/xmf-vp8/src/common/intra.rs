//! Prediction from the neighbors in the same frame.

use bytemuck::cast;
use wide::{i16x8, u8x16};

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
    let parts = samples.chunks_exact(8);
    parts.map(|part| sum_of_8(u64::from_ne_bytes(read_row(part, 0)))).sum()
}

/// Sum of the bytes.
#[inline]
fn sum_of_8(samples: u64) -> u32 {
    const EVEN: u64 = 0x00ff_00ff_00ff_00ff;

    let pairs = (samples & EVEN) + (samples >> 8 & EVEN);
    // The highest 16 bits of the product are the sum of the four pairs.
    (pairs.wrapping_mul(0x0001_0001_0001_0001) >> 48) as u32
}

/// Samples around a 4x4 block.
///
/// There is one in each byte, from the bottom left to the top right: 4 on the left, the corner, 4 above, and 4 above on the
/// right. The last one is repeated. This is not an array, because writing samples one by one, then reading them together,
/// makes the processor wait.
#[derive(Debug, Clone, Copy)]
pub(crate) struct BlockNeighborhood(u128);

impl BlockNeighborhood {
    /// `left` has the samples from the bottom to the top. `above` is in two halves, with the samples from the left to the
    /// right. Their first samples are in the lowest bits.
    #[inline]
    pub(crate) fn new(left: u32, above_left: u8, [above, above_right]: [u32; 2]) -> Self {
        let last = above_right >> 24;
        let start = u64::from(left) | u64::from(above_left) << 32 | u64::from(above) << 40;
        let end = above >> 24 | above_right << 8;
        Self(u128::from(start) | u128::from(u64::from(end) | u64::from(last) << 32 | u64::from(last) << 40) << 64)
    }

    /// Predicts a 4x4 block, and returns its rows.
    #[allow(clippy::inline_always)] // The next block waits for the result, which can then stay in registers.
    #[inline(always)]
    pub(crate) fn predict(self, mode: BlockMode) -> [[u8; 4]; 4] {
        let edge = self.0;
        // Each sample with the next one, and with both neighbors. The first sample is repeated too.
        let average2 = || average_up(edge, edge >> 8);
        let average3 = || average_up(average_down(edge << 8 | edge & 0xff, edge >> 8), edge);
        let row = |samples: u128, first: usize| ((samples >> (8 * first)) as u32).to_le_bytes();

        match mode {
            BlockMode::Dc => {
                let sum = sum_of_8(u64::from(edge as u32) | (edge >> 8) as u64 & 0xffff_ffff_0000_0000);
                [[((sum + 4) >> 3) as u8; 4]; 4]
            }
            BlockMode::TrueMotion => {
                // In vector registers, because the compiler may call `map` as a function, through the memory.
                let above = i16x8::from_u8x16_low(cast([(edge >> 40) as u32; 4]));
                // The left sample of a row minus the corner, four times.
                let difference = |row: u32| {
                    let left = (edge as u32 >> (24 - 8 * row)) as u8;
                    let corner = (edge >> 32) as u8;
                    u64::from((i16::from(left) - i16::from(corner)) as u16) * 0x0001_0001_0001_0001
                };
                let rows = |first: u32| above + cast::<_, i16x8>([difference(first), difference(first + 1)]);
                cast(u8x16::narrow_i16x8(rows(0), rows(2)))
            }
            BlockMode::Vertical => [row(average3(), 5); 4],
            BlockMode::Horizontal => [3, 2, 1, 0].map(|i| [row(average3(), i)[0]; 4]),
            BlockMode::LeftDown => [6, 7, 8, 9].map(|first| row(average3(), first)),
            BlockMode::RightDown => [4, 3, 2, 1].map(|first| row(average3(), first)),
            BlockMode::VerticalRight => {
                let (row0, row1) = (average2() >> 32, average3() >> 32);
                [
                    row(row0, 0),
                    row(row1, 0),
                    row(row0 << 8 | average3() >> 24 & 0xff, 0),
                    row(row1 << 8 | average3() >> 16 & 0xff, 0),
                ]
            }
            BlockMode::VerticalLeft => {
                let [mut row2, mut row3] = [row(average2(), 6), row(average3(), 7)];
                [row2[3], row3[3]] = [row(average3(), 10)[0], row(average3(), 11)[0]];
                [row(average2(), 5), row(average3(), 6), row2, row3]
            }
            BlockMode::HorizontalDown => {
                let pairs = interleave(average2() as u32, (average3() >> 8) as u32);
                let samples = u128::from(pairs) | (average3() >> 40 & 0xffff) << 64;
                [6, 4, 2, 0].map(|first| row(samples, first))
            }
            BlockMode::HorizontalUp => {
                // From the top to the bottom.
                let [pairs2, pairs3] = [average2(), average3()].map(|averages| (averages as u32).swap_bytes() >> 8);
                let samples = u128::from(interleave(pairs2, pairs3) & 0xffff_ffff_ffff)
                    | u128::from((edge as u64 & 0xff) * ONES) << 48;
                [0, 2, 4, 6].map(|first| row(samples, first))
            }
        }
    }
}

/// 1 in each byte.
const ONES: u64 = 0x0101_0101_0101_0101;
/// All the bits of each byte, except the lowest one.
const NOT_LOWEST: u128 = 0xfefe_fefe_fefe_fefe_fefe_fefe_fefe_fefe;

/// Average of each byte, rounded up.
#[inline]
fn average_up(a: u128, b: u128) -> u128 {
    (a | b) - ((a ^ b) & NOT_LOWEST) / 2
}

/// Average of each byte, rounded down.
#[inline]
fn average_down(a: u128, b: u128) -> u128 {
    (a & b) + ((a ^ b) & NOT_LOWEST) / 2
}

/// Alternates the bytes of `a` and `b`.
#[inline]
fn interleave(a: u32, b: u32) -> u64 {
    let spread = |bytes: u32| {
        let bytes = u64::from(bytes);
        let bytes = (bytes | bytes << 16) & 0x0000_ffff_0000_ffff;
        (bytes | bytes << 8) & 0x00ff_00ff_00ff_00ff
    };
    spread(a) | spread(b) << 8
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

    /// Same as [`BlockNeighborhood::predict`], one sample at a time.
    fn simple_prediction(left: [u8; 4], above_left: u8, above: [u8; 8], mode: BlockMode) -> [[u8; 4]; 4] {
        // The samples around the block, from the bottom left to the top right. `edge[4]` is the corner.
        let mut edge = [0u32; 13];
        for i in 0..4 {
            edge[3 - i] = left[i].into();
        }
        edge[4] = above_left.into();
        for i in 0..8 {
            edge[5 + i] = above[i].into();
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
                let last = left[3];
                [
                    [average2(2), average3(2), average2(1), average3(1)],
                    [average2(1), average3(1), average2(0), first3],
                    [average2(0), first3, last, last],
                    [last; 4],
                ]
            }
        }
    }

    #[test]
    fn blocks_are_predicted_like_one_sample_at_a_time() {
        const MODES: [BlockMode; 10] = [
            BlockMode::Dc,
            BlockMode::TrueMotion,
            BlockMode::Vertical,
            BlockMode::Horizontal,
            BlockMode::LeftDown,
            BlockMode::RightDown,
            BlockMode::VerticalRight,
            BlockMode::VerticalLeft,
            BlockMode::HorizontalDown,
            BlockMode::HorizontalUp,
        ];
        let mut state = 3u32;
        for i in 0..4000 {
            // Some samples are the lowest or the highest ones.
            let mut random = || {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let sample = (state >> 8) as i32 % 256;
                (if i % 2 == 0 { sample } else { 4 * sample - 384 }).clamp(0, 255) as u8
            };
            let left = core::array::from_fn(|_| random());
            let above_left = random();
            let above: [[u8; 4]; 2] = core::array::from_fn(|_| core::array::from_fn(|_| random()));
            let neighbors = BlockNeighborhood::new(u32::from_be_bytes(left), above_left, above.map(u32::from_le_bytes));
            for mode in MODES {
                let expected = simple_prediction(left, above_left, cast(above), mode);
                assert_eq!(neighbors.predict(mode), expected, "{mode:?} {neighbors:x?}");
            }
        }
    }
}
