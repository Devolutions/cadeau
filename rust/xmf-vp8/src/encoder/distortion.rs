//! Differences between blocks of samples.

use bytemuck::cast;
use wide::{i16x8, i32x4, u8x16};

use crate::common::modes::Mv;
use crate::common::rows::load_row;

/// Sum of the squared differences, and variance of the differences.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Distortion {
    pub(crate) sse: u32,
    pub(crate) variance: u32,
}

/// Sum of the absolute differences between a macroblock and a prediction.
#[inline]
pub(crate) fn sad(src: &[u8; 256], prediction: &[u8], stride: usize) -> u32 {
    sad_below(src, prediction, stride, u32::MAX)
}

/// Same as [`sad`], but any value from `limit` can be returned if the sum is not below it. This is faster.
#[inline]
pub(crate) fn sad_below(src: &[u8; 256], prediction: &[u8], stride: usize, limit: u32) -> u32 {
    let mut sums = i32x4::ZERO;
    for y in 0..16 {
        sums += row_sad(load_row::<16>(src, y * 16), load_row::<16>(prediction, y * stride));
        if y == 7 && sums.reduce_add() as u32 >= limit {
            break;
        }
    }
    sums.reduce_add() as u32
}

/// Same as [`sad`] for several predictions, which is faster than one by one.
#[inline]
pub(crate) fn sads<const N: usize>(src: &[u8; 256], predictions: [&[u8]; N], stride: usize) -> [u32; N] {
    let mut sums = [i32x4::ZERO; N];
    for y in 0..16 {
        let src = load_row::<16>(src, y * 16);
        for (sums, prediction) in sums.iter_mut().zip(predictions) {
            *sums += row_sad(src, load_row::<16>(prediction, y * stride));
        }
    }
    sums.map(|sums| sums.reduce_add() as u32)
}

/// Absolute differences, whose sum is the sum of the lanes.
#[inline]
fn row_sad(a: u8x16, b: u8x16) -> i32x4 {
    // The compiler does not find this instruction in most loops.
    #[cfg(target_feature = "sse2")]
    let sad = cast(safe_arch::sum_of_u8_abs_diff_m128i(cast(a), cast(b)));
    #[cfg(not(target_feature = "sse2"))]
    let sad = portable_row_sad(a, b);
    sad
}

#[cfg(any(test, not(target_feature = "sse2")))]
#[inline]
fn portable_row_sad(a: u8x16, b: u8x16) -> i32x4 {
    let differences = a.as_array_ref().iter().zip(b.as_array_ref());
    let sum: u32 = differences.map(|(&a, &b)| u32::from(a.abs_diff(b))).sum();
    i32x4::new([sum as i32, 0, 0, 0])
}

/// Adds up the differences of the rows of a block.
struct Accumulator {
    sse: i32x4,
    sum: i16x8,
}

impl Accumulator {
    #[inline]
    fn new() -> Self {
        Self {
            sse: i32x4::ZERO,
            sum: i16x8::ZERO,
        }
    }

    /// Adds the first `SIZE` samples of two rows. The sum has enough bits for a macroblock.
    #[inline]
    fn add_row<const SIZE: usize>(&mut self, a: Row, b: Row) {
        for (a, b) in a.into_iter().zip(b).take(half_count(SIZE)) {
            let difference = a - b;
            self.sse += difference.dot(difference);
            self.sum += difference;
        }
    }

    /// Differences of a macroblock.
    #[inline]
    fn distortion(&self) -> Distortion {
        let sse = self.sse.reduce_add() as u32;
        // Less than 2^16.
        let sum = i64::from(self.sum.dot(i16x8::splat(1)).reduce_add());
        Distortion {
            sse,
            variance: sse - ((sum * sum) >> 8) as u32,
        }
    }
}

/// A row of samples. The second half is only used for more than 8 samples.
type Row = [i16x8; 2];

/// Number of halves of a [`Row`] that `size` samples use.
#[inline]
const fn half_count(size: usize) -> usize {
    if size > 8 {
        2
    } else {
        1
    }
}

#[inline]
fn widen(samples: u8x16) -> Row {
    [i16x8::from_u8x16_low(samples), i16x8::from_u8x16_high(samples)]
}

/// Differences between a macroblock and a prediction.
#[inline]
pub(crate) fn distortion(src: &[u8; 256], prediction: &[u8], stride: usize) -> Distortion {
    let mut differences = Accumulator::new();
    for y in 0..16 {
        differences.add_row::<16>(
            widen(load_row::<16>(src, y * 16)),
            widen(load_row::<16>(prediction, y * stride)),
        );
    }
    differences.distortion()
}

/// Sum of the squared differences between two rows, whose length is a multiple of 16 and at most 16384.
pub(crate) fn row_sse(a: &[u8], b: &[u8]) -> u32 {
    let mut differences = Accumulator::new();
    for (a, b) in a.chunks_exact(16).zip(b.chunks_exact(16)) {
        differences.add_row::<16>(widen(load_row::<16>(a, 0)), widen(load_row::<16>(b, 0)));
    }
    differences.sse.reduce_add() as u32
}

/// Sum of the squared differences between two square blocks of at most 16x16 samples.
#[inline]
pub(crate) fn sse<const SIZE: usize>(src: &[u8], src_stride: usize, other: &[u8], stride: usize) -> u32 {
    let mut differences = Accumulator::new();
    for y in 0..SIZE {
        differences.add_row::<SIZE>(
            widen(load_row::<SIZE>(src, y * src_stride)),
            widen(load_row::<SIZE>(other, y * stride)),
        );
    }
    differences.sse.reduce_add() as u32
}

/// Sum of the squared differences between two 4x4 blocks.
#[inline]
pub(crate) fn block_sse(src: &[[u8; 4]; 4], other: &[[u8; 4]; 4]) -> u32 {
    let mut differences = Accumulator::new();
    differences.add_row::<16>(widen(cast(*src)), widen(cast(*other)));
    differences.sse.reduce_add() as u32
}

/// A plane of a reference frame, seen from a macroblock.
#[derive(Clone, Copy)]
pub(crate) struct Reference<'a> {
    pub(crate) data: &'a [u8],
    pub(crate) stride: usize,
    /// Position of the macroblock.
    pub(crate) position: usize,
}

impl<'a> Reference<'a> {
    /// Samples from a distance in pixels.
    #[inline]
    pub(crate) fn at(&self, row: i32, col: i32) -> &'a [u8] {
        let offset = row as isize * self.stride as isize + col as isize;
        &self.data[self.position.wrapping_add_signed(offset)..]
    }

    /// Compares a square block with its prediction by a bilinear filter. The vector is in eighths of a sample.
    #[inline]
    fn compare_interpolated<const SIZE: usize>(&self, src: &[u8], row: i32, col: i32) -> Accumulator {
        let reference = self.at(row >> 3, col >> 3);
        let (horizontal, vertical) = (Bilinear::new(col), Bilinear::new(row));
        let read_row = |y: usize| {
            let position = y * self.stride;
            let samples = widen(load_row::<SIZE>(reference, position));
            if horizontal.is_identity {
                samples
            } else {
                horizontal.apply::<SIZE>(samples, widen(load_row::<SIZE>(reference, position + 1)))
            }
        };
        let mut differences = Accumulator::new();
        let mut above = read_row(0);
        for y in 0..SIZE {
            let below = read_row(y + 1);
            let prediction = if vertical.is_identity {
                above
            } else {
                vertical.apply::<SIZE>(above, below)
            };
            differences.add_row::<SIZE>(widen(load_row::<SIZE>(src, y * SIZE)), prediction);
            above = below;
        }
        differences
    }

    /// Differences between a macroblock and its prediction with a vector.
    #[inline]
    pub(crate) fn distortion(&self, src: &[u8; 256], mv: Mv) -> Distortion {
        let (row, col) = (i32::from(mv.row), i32::from(mv.col));
        if (row | col) & 7 == 0 {
            distortion(src, self.at(row >> 3, col >> 3), self.stride)
        } else {
            self.compare_interpolated::<16>(src, row, col).distortion()
        }
    }

    /// Squared differences between the chroma of a macroblock and its prediction with a vector.
    pub(crate) fn chroma_sse(&self, src: &[u8; 64], mv: Mv) -> u32 {
        // Half of the vector, rounded away from zero.
        let halve = |value: i16| (i32::from(value) + if value < 0 { -1 } else { 1 }) / 2;
        let (row, col) = (halve(mv.row), halve(mv.col));
        if (row | col) & 7 == 0 {
            sse::<8>(src, 8, self.at(row >> 3, col >> 3), self.stride)
        } else {
            self.compare_interpolated::<8>(src, row, col).sse.reduce_add() as u32
        }
    }
}

/// Average of two samples, weighted by the fraction of a vector.
struct Bilinear {
    /// Weight of the second sample, in 1/128.
    weight: i16x8,
    is_identity: bool,
}

impl Bilinear {
    #[inline]
    fn new(position: i32) -> Self {
        let weight = (position & 7) as i16 * 16;
        Self {
            weight: i16x8::splat(weight),
            is_identity: weight == 0,
        }
    }

    #[inline]
    fn apply<const SIZE: usize>(&self, mut a: Row, b: Row) -> Row {
        for (a, b) in a.iter_mut().zip(b).take(half_count(SIZE)) {
            *a += ((b - *a) * self.weight + i16x8::splat(64)) >> 7;
        }
        a
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absolute_differences_are_added() {
        const STRIDE: usize = 19;
        let mut state = 1u32;
        let mut random = |mask: u8| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 16) as u8 & mask
        };
        for case in 0..200 {
            let mask = [0xff, 0x80, 0x03, 0][case % 4];
            let plane: [u8; STRIDE * 19] = core::array::from_fn(|_| random(mask));
            let src: [u8; 256] = core::array::from_fn(|_| random(0xff));
            let predictions = [0, 3, STRIDE, 3 * STRIDE + 2].map(|start| &plane[start..]);
            let expected = predictions.map(|prediction| {
                let differences = |i: usize| u32::from(src[i].abs_diff(prediction[i / 16 * STRIDE + i % 16]));
                (0..256).map(differences).sum::<u32>()
            });
            assert_eq!(sads(&src, predictions, STRIDE), expected);
            for (prediction, expected) in predictions.into_iter().zip(expected) {
                assert_eq!(sad(&src, prediction, STRIDE), expected);
                for limit in [0, 1, expected / 2, expected, expected + 1] {
                    let sad = sad_below(&src, prediction, STRIDE, limit);
                    assert!(
                        sad == expected || (limit..expected).contains(&sad),
                        "{sad} {expected} {limit}"
                    );
                }
            }
            let [a, b] = [&src[..], &plane].map(|samples| load_row::<16>(samples, case));
            assert_eq!(row_sad(a, b).reduce_add(), portable_row_sad(a, b).reduce_add());
        }
    }
}
