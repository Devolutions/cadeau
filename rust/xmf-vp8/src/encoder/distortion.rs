//! Differences between blocks of samples.

use bytemuck::cast;
use wide::{i16x8, i32x4, u8x16};

use crate::common::modes::Mv;
use crate::common::rows::{load_row, widen, Row};
#[cfg(target_feature = "simd128")]
use crate::common::simd128;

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
    // One check of the position is then enough for all predictions.
    let predictions = predictions.map(|prediction| &prediction[..15 * stride + 16]);
    let mut sums = [i32x4::ZERO; N];
    for y in 0..16 {
        let src = load_row::<16>(src, y * 16);
        for (sums, prediction) in sums.iter_mut().zip(predictions) {
            *sums += row_sad(src, load_row::<16>(prediction, y * stride));
        }
    }
    sums.map(|sums| sums.reduce_add() as u32)
}

/// Sums of absolute differences of the 8x4 blocks of a macroblock: two for each group of four rows.
#[inline]
pub(crate) fn half_block_sads(src: &[u8; 256], prediction: &[u8], stride: usize) -> [[i32; 2]; 4] {
    [0, 4, 8, 12].map(|first_row| {
        let mut sums = i32x4::ZERO;
        for y in first_row..first_row + 4 {
            sums += row_sad(load_row::<16>(src, y * 16), load_row::<16>(prediction, y * stride));
        }
        let [a, b, c, d] = sums.to_array();
        [a + b, c + d]
    })
}

/// Sum of the absolute differences of an 8x8 block.
#[inline]
pub(crate) fn chroma_sad(src: &[u8; 64], prediction: &[u8], stride: usize) -> i32 {
    let mut sums = i32x4::ZERO;
    for y in 0..8 {
        sums += row_sad(load_row::<8>(src, y * 8), load_row::<8>(prediction, y * stride));
    }
    sums.reduce_add()
}

/// Absolute differences, whose sum is the sum of the lanes. The first two lanes are for the first 8 samples.
#[inline]
fn row_sad(a: u8x16, b: u8x16) -> i32x4 {
    // The compiler does not find this instruction in most loops.
    #[cfg(target_feature = "sse2")]
    let sad = cast(safe_arch::sum_of_u8_abs_diff_m128i(cast(a), cast(b)));
    #[cfg(target_feature = "simd128")]
    let sad = simd128::absolute_differences(a, b);
    #[cfg(not(any(target_feature = "sse2", target_feature = "simd128")))]
    let sad = portable_row_sad(a, b);
    sad
}

#[cfg(any(test, not(any(target_feature = "sse2", target_feature = "simd128"))))]
#[inline]
fn portable_row_sad(a: u8x16, b: u8x16) -> i32x4 {
    let (a, b) = (a.to_array(), b.to_array());
    let sum = |first: usize| -> i32 { (first..first + 8).map(|i| i32::from(a[i].abs_diff(b[i]))).sum() };
    i32x4::new([sum(0), 0, sum(8), 0])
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

/// Number of halves of a [`Row`] that `size` samples use.
#[inline]
const fn half_count(size: usize) -> usize {
    if size > 8 {
        2
    } else {
        1
    }
}

/// Samples of a macroblock with 16 bits, to compare them with many predictions.
pub(crate) struct WideMb([Row; 16]);

impl WideMb {
    #[cfg(test)]
    pub(crate) fn new(src: &[u8; 256]) -> Self {
        let mut samples = Self([Row::default(); 16]);
        samples.fill(src);
        samples
    }

    #[inline]
    fn fill(&mut self, src: &[u8; 256]) {
        for (y, row) in self.0.iter_mut().enumerate() {
            *row = widen(load_row::<16>(src, y * 16));
        }
    }
}

/// A [`WideMb`] that is only computed when it is needed.
pub(crate) struct LazyWideMb {
    samples: WideMb,
    is_ready: bool,
}

impl LazyWideMb {
    pub(crate) fn new() -> Self {
        Self {
            samples: WideMb([Row::default(); 16]),
            is_ready: false,
        }
    }

    /// Prepares for another macroblock.
    #[inline]
    pub(crate) fn clear(&mut self) {
        self.is_ready = false;
    }

    /// `src` must be the same at each call until [`clear`](Self::clear).
    #[inline]
    pub(crate) fn get(&mut self, src: &[u8; 256]) -> &WideMb {
        if !self.is_ready {
            self.samples.fill(src);
            self.is_ready = true;
        }
        &self.samples
    }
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

/// Same as [`distortion`] for a prediction whose samples all have the same value.
#[inline]
pub(crate) fn flat_distortion(src: &[u8; 256], prediction: u8) -> Distortion {
    let prediction = [i16x8::splat(prediction.into()); 2];
    let mut differences = Accumulator::new();
    for y in 0..16 {
        differences.add_row::<16>(widen(load_row::<16>(src, y * 16)), prediction);
    }
    differences.distortion()
}

/// Sum of the squared differences between a row of the source and a row of a frame, of at most 16384 samples.
///
/// The length of the row of the frame is a multiple of 16. The last sample of the source is repeated up to it.
pub(crate) fn row_sse(src: &[u8], row: &[u8]) -> u32 {
    let mut differences = Accumulator::new();
    let (src_chunks, chunks) = (src.chunks_exact(16), row.chunks_exact(16));
    if let (&[.., last], Some(end)) = (src_chunks.remainder(), chunks.clone().last()) {
        let mut src_end = [last; 16];
        src_end[..src.len() % 16].copy_from_slice(src_chunks.remainder());
        differences.add_row::<16>(widen(u8x16::new(src_end)), widen(load_row::<16>(end, 0)));
    }
    for (src, samples) in src_chunks.zip(chunks) {
        differences.add_row::<16>(widen(load_row::<16>(src, 0)), widen(load_row::<16>(samples, 0)));
    }
    differences.sse.reduce_add() as u32
}

/// Sum of the squared differences between two blocks of 16 columns, with at most 32 rows.
#[inline]
pub(crate) fn sse_of_rows(src: &[u8], src_stride: usize, other: &[u8], stride: usize, rows: usize) -> u32 {
    let mut differences = Accumulator::new();
    for y in 0..rows {
        differences.add_row::<16>(
            widen(load_row::<16>(src, y * src_stride)),
            widen(load_row::<16>(other, y * stride)),
        );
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

/// Largest size of the blocks that are compared.
const MAX_SIZE: usize = 16;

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
    ///
    /// `src` returns the rows of the block.
    #[inline]
    fn compare_interpolated<const SIZE: usize>(&self, src: impl Fn(usize) -> Row, row: i32, col: i32) -> Accumulator {
        match row & 7 {
            0 => self.compare_rows::<SIZE, 0>(src, row, col),
            2 => self.compare_rows::<SIZE, 2>(src, row, col),
            4 => self.compare_rows::<SIZE, 4>(src, row, col),
            6 => self.compare_rows::<SIZE, 6>(src, row, col),
            _ => self.compare_rows::<SIZE, ANY>(src, row, col),
        }
    }

    /// Same as [`compare_interpolated`](Self::compare_interpolated), with a function for each vertical fraction.
    fn compare_rows<const SIZE: usize, const Y: u8>(
        &self,
        src: impl Fn(usize) -> Row,
        row: i32,
        col: i32,
    ) -> Accumulator {
        match col & 7 {
            0 => self.compare_samples::<SIZE, 0, Y>(src, row, col),
            2 => self.compare_samples::<SIZE, 2, Y>(src, row, col),
            4 => self.compare_samples::<SIZE, 4, Y>(src, row, col),
            6 => self.compare_samples::<SIZE, 6, Y>(src, row, col),
            _ => self.compare_samples::<SIZE, ANY, Y>(src, row, col),
        }
    }

    /// Same as [`compare_interpolated`](Self::compare_interpolated), with a loop for each pair of fractions.
    #[inline]
    fn compare_samples<const SIZE: usize, const X: u8, const Y: u8>(
        &self,
        src: impl Fn(usize) -> Row,
        row: i32,
        col: i32,
    ) -> Accumulator {
        let reference = self.at(row >> 3, col >> 3);
        let (x_fraction, y_fraction) = (i16x8::splat((col & 7) as i16), i16x8::splat((row & 7) as i16));
        let read_row = |y: usize| {
            let samples = &reference[y * self.stride..][..=SIZE];
            blend::<X>(load_row::<SIZE>(samples, 0), load_row::<SIZE>(samples, 1), x_fraction)
        };
        let mut differences = Accumulator::new();
        if Y == 0 {
            for y in 0..SIZE {
                differences.add_row::<SIZE>(widen(read_row(y)), src(y));
            }
            return differences;
        }
        // All averages go through the memory. With only the last one in a register, the compiler uses 16-bit values.
        let mut rows = [u8x16::ZERO; MAX_SIZE + 1];
        if X != 0 {
            for (y, row) in rows[..=SIZE].iter_mut().enumerate() {
                *row = read_row(y);
            }
        }
        let row = |y: usize| if X == 0 { read_row(y) } else { rows[y] };
        for y in 0..SIZE {
            let blended = blend::<Y>(row(y), row(y + 1), y_fraction);
            differences.add_row::<SIZE>(widen(blended), src(y));
        }
        differences
    }

    /// Differences between a macroblock and its prediction with a vector.
    #[inline]
    pub(crate) fn distortion(&self, src: &WideMb, mv: Mv) -> Distortion {
        let (row, col) = (i32::from(mv.row), i32::from(mv.col));
        if (row | col) & 7 == 0 {
            let prediction = self.at(row >> 3, col >> 3);
            let mut differences = Accumulator::new();
            for (y, &src) in src.0.iter().enumerate() {
                differences.add_row::<16>(widen(load_row::<16>(prediction, y * self.stride)), src);
            }
            differences.distortion()
        } else {
            self.compare_interpolated::<16>(|y| src.0[y], row, col).distortion()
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
            self.compare_interpolated::<8>(|y| widen(load_row::<8>(src, y * 8)), row, col)
                .sse
                .reduce_add() as u32
        }
    }
}

/// Any fraction, for [`blend`].
const ANY: u8 = 8;

/// Average of two samples, by the fraction `f` of a vector in eighths: `((8 - f) * a + f * b + 4) >> 3`.
///
/// `FRACTION` is the fraction when it is even, which is faster, or [`ANY`]. Only chroma has odd ones.
#[inline]
fn blend<const FRACTION: u8>(a: u8x16, b: u8x16, fraction: i16x8) -> u8x16 {
    // The average of the closest sample and of the average rounded down is exactly `(3 * a + b + 2) >> 2`.
    let quarter = |a, b| average(a, average(a, b) - ((a ^ b) & u8x16::splat(1)));
    match FRACTION {
        0 => a,
        2 => quarter(a, b),
        4 => average(a, b),
        6 => quarter(b, a),
        _ => {
            let ([a0, a1], [b0, b1]) = (widen(a), widen(b));
            let blend = |a: i16x8, b: i16x8| a + (((b - a) * fraction + i16x8::splat(4)) >> 3);
            u8x16::narrow_i16x8(blend(a0, b0), blend(a1, b1))
        }
    }
}

/// `(a + b + 1) >> 1`.
#[inline]
fn average(a: u8x16, b: u8x16) -> u8x16 {
    #[cfg(target_feature = "sse2")]
    let average = cast(safe_arch::average_u8_m128i(cast(a), cast(b)));
    #[cfg(target_feature = "simd128")]
    let average = simd128::average(a, b);
    #[cfg(not(any(target_feature = "sse2", target_feature = "simd128")))]
    let average = portable_average(a, b);
    average
}

#[cfg(any(test, not(any(target_feature = "sse2", target_feature = "simd128"))))]
#[inline]
fn portable_average(a: u8x16, b: u8x16) -> u8x16 {
    let halves: wide::u16x8 = cast((a ^ b) & u8x16::splat(0xfe));
    (a | b) - cast::<_, u8x16>(halves >> 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn averages_are_exact() {
        for a in 0..=255u8 {
            for first in (0..=255u8).step_by(16) {
                let b: [u8; 16] = core::array::from_fn(|i| first + i as u8);
                let (all_a, all_b) = (u8x16::splat(a), u8x16::new(b));
                assert_eq!(average(all_a, all_b), portable_average(all_a, all_b));
                for f in 0..8 {
                    let expected = b.map(|b| (((8 - f) * u32::from(a) + f * u32::from(b) + 4) >> 3) as u8);
                    let fraction = i16x8::splat(f as i16);
                    let blended = blend::<ANY>(all_a, all_b, fraction);
                    assert_eq!(blended.to_array(), expected, "{a} {b:?} {f}");
                    let blended = match f {
                        0 => blend::<0>(all_a, all_b, fraction),
                        2 => blend::<2>(all_a, all_b, fraction),
                        4 => blend::<4>(all_a, all_b, fraction),
                        6 => blend::<6>(all_a, all_b, fraction),
                        _ => blended,
                    };
                    assert_eq!(blended.to_array(), expected, "{a} {b:?} {f}");
                }
            }
        }
    }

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
            let flat = random(0xff);
            assert_eq!(flat_distortion(&src, flat), distortion(&src, &[flat; 256], 16));
            let [a, b] = [&src[..], &plane].map(|samples| load_row::<16>(samples, case));
            assert_eq!(row_sad(a, b), portable_row_sad(a, b));
        }
    }
}
