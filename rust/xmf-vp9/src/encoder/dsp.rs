//! Measures of the differences between blocks of samples (`vpx_dsp`).

use bytemuck::cast;
use wide::{i16x8, i32x4, u64x2, u8x16};

use super::picture::Plane;
use crate::lanes::{absolute_differences, average_down, average_up, load, load_narrow, load_samples};
pub(super) use crate::view::by_width;
use crate::view::start_of;
pub use crate::view::View;

impl<'a> View<'a> {
    #[inline]
    pub fn of(plane: &'a Plane, x: usize, y: usize) -> Self {
        View::new(&plane.data[plane.at(x, y)..], plane.stride)
    }

    /// Like [`of`](Self::of), but the position can be in the border.
    #[inline]
    pub fn around(plane: &'a Plane, x: isize, y: isize) -> Self {
        View::new(&plane.data[plane.at_signed(x, y)..], plane.stride)
    }
}

/// Does something with each row of two blocks. This is the fastest way to go through them, because the compiler sees that
/// all the rows have enough samples. A function would not always be inlined.
macro_rules! for_each_row {
    ($width:ident, $height:expr, ($a:ident, $b:ident) => $action:expr) => {{
        let (stride_a, stride_b) = ($a.stride, $b.stride);
        assert!(stride_a >= $width && stride_b >= $width, "rows of {} samples", $width);
        // There can be less than a stride after the last row.
        let before_last = $height - 1;
        let (first_a, last_a) = $a.samples.split_at(before_last * stride_a);
        let (first_b, last_b) = $b.samples.split_at(before_last * stride_b);
        for (a, b) in first_a.chunks_exact(stride_a).zip(first_b.chunks_exact(stride_b)) {
            let ($a, $b) = (start_of::<$width, _>(a), start_of::<$width, _>(b));
            $action;
        }
        let ($a, $b) = (start_of::<$width, _>(last_a), start_of::<$width, _>(last_b));
        $action;
    }};
}

/// Sum of the squared differences, and sum of the differences.
#[inline]
pub fn differences(a: View<'_>, b: View<'_>, width: usize, height: usize) -> (u32, i32) {
    by_width!(width, differences_of(a, b, height))
}

fn differences_of<const W: usize>(a: View<'_>, b: View<'_>, height: usize) -> (u32, i32) {
    let mut differences = Differences::new();
    for_each_row!(W, height, (a, b) => differences.add_row(line_of(a), line_of(b), W));
    differences.total()
}

/// A row of at most 64 samples.
type Line = [u8x16; 4];

/// Number of vectors of a row.
#[inline(always)]
const fn vectors(width: usize) -> usize {
    width.div_ceil(16)
}

/// Reads a row of `W` samples. The others are zeros.
#[inline(always)]
fn line_of<const W: usize>(samples: &[u8; W]) -> Line {
    let mut line = [u8x16::ZERO; 4];
    if W < 16 {
        let mut lanes = [0; 16];
        lanes[..W].copy_from_slice(samples);
        line[0] = u8x16::new(lanes);
    } else {
        for (lanes, samples) in line.iter_mut().zip(samples.chunks_exact(16)) {
            *lanes = u8x16::new(samples.try_into().expect("the chunks have this length"));
        }
    }
    line
}

/// Adds up the differences of the rows of a block.
struct Differences {
    squares: i32x4,
    sum: i32x4,
}

impl Differences {
    #[inline(always)]
    fn new() -> Self {
        Differences {
            squares: i32x4::ZERO,
            sum: i32x4::ZERO,
        }
    }

    #[inline(always)]
    fn add_row(&mut self, a: Line, b: Line, width: usize) {
        // 16 bits are enough for the sums of a row.
        let mut row_sum = i16x8::ZERO;
        let mut add = |difference: i16x8| {
            self.squares += difference.dot(difference);
            row_sum += difference;
        };
        for i in 0..vectors(width) {
            add(i16x8::from_u8x16_low(a[i]) - i16x8::from_u8x16_low(b[i]));
            if width > 8 {
                add(i16x8::from_u8x16_high(a[i]) - i16x8::from_u8x16_high(b[i]));
            }
        }
        self.sum += row_sum.dot(i16x8::ONE);
    }

    /// Sum of the squared differences, and sum of the differences.
    #[inline(always)]
    fn total(&self) -> (u32, i32) {
        (self.squares.reduce_add() as u32, self.sum.reduce_add())
    }
}

/// Variance of the differences, times the number of samples, and sum of the squared differences.
#[inline]
pub fn variance(a: View<'_>, b: View<'_>, width: usize, height: usize) -> (u32, u32) {
    let (squares, sum) = differences(a, b, width, height);
    (remove_mean(squares, sum, width * height), squares)
}

#[inline]
fn remove_mean(squares: u32, sum: i32, samples: usize) -> u32 {
    squares - (i64::from(sum) * i64::from(sum) / samples as i64) as u32
}

/// Variance of the samples, times their number.
pub fn spread(samples: View<'_>, width: usize, height: usize) -> u32 {
    let (squares, sum) = by_width!(width, spread_of(samples, height));
    remove_mean(squares, sum, width * height)
}

fn spread_of<const W: usize>(samples: View<'_>, height: usize) -> (u32, i32) {
    let mut sums = Differences::new();
    for row in samples.rows::<W>(height) {
        sums.add_row(line_of(row), [u8x16::ZERO; 4], W);
    }
    sums.total()
}

/// Values in a row of a residual.
const RESIDUAL_STRIDE: usize = 64;

/// Stores `source - prediction`. There are 64 values in a row of the output.
pub fn subtract(out: &mut [i16], source: View<'_>, prediction: View<'_>, width: usize, height: usize) {
    by_width!(width, subtract_of(out, source, prediction, height));
}

fn subtract_of<const W: usize>(out: &mut [i16], source: View<'_>, prediction: View<'_>, height: usize) {
    let mut rows = out.chunks_mut(RESIDUAL_STRIDE);
    for_each_row!(W, height, (source, prediction) => {
        let out = &mut rows.next().expect("the residual has as many rows")[..W];
        if W < 8 {
            let difference = load_samples::<4>(source) - load_samples::<4>(prediction);
            out.copy_from_slice(&difference.as_array_ref()[..W]);
        } else {
            let samples = source.chunks_exact(8).zip(prediction.chunks_exact(8));
            for (out, (source, prediction)) in out.chunks_exact_mut(8).zip(samples) {
                let difference = load_samples::<8>(source) - load_samples::<8>(prediction);
                out.copy_from_slice(difference.as_array_ref());
            }
        }
    });
}

/// Sum of the squares of a square of differences, whose side is `size`.
pub fn energy(differences: &[i16], stride: usize, size: usize) -> u32 {
    by_width!(size, energy_of(View::new(differences, stride)))
}

fn energy_of<const W: usize>(differences: View<'_, i16>) -> u32 {
    let mut squares = i32x4::ZERO;
    for row in differences.rows::<W>(W) {
        if W < 8 {
            let mut lanes = [0; 8];
            lanes[..W].copy_from_slice(row);
            let lanes = i16x8::new(lanes);
            squares += lanes.dot(lanes);
        } else {
            for values in row.chunks_exact(8) {
                let lanes = load(values);
                squares += lanes.dot(lanes);
            }
        }
    }
    squares.reduce_add() as u32
}

/// Sums of the squares of eight values.
#[inline(always)]
pub fn squares(values: i16x8) -> u64x2 {
    // A sum of two squares needs all the bits of its lane.
    let sums: u64x2 = cast(values.dot(values));
    (sums & u64x2::splat(0xFFFF_FFFF)) + (sums >> 32)
}

#[inline(always)]
pub fn sum_of(sums: u64x2) -> i64 {
    let [a, b] = sums.to_array();
    (a + b) as i64
}

/// Error of the dequantized coefficients, and energy of the coefficients. The dequantized ones are limited to 16 bits.
pub fn block_error(coefs: &[i16], dequantized: &[i32]) -> (i64, i64) {
    let (mut error, mut energy) = (u64x2::ZERO, u64x2::ZERO);
    for (coefs, dequantized) in coefs.chunks_exact(8).zip(dequantized.chunks_exact(8)) {
        let coefs = load(coefs);
        let difference = coefs - load_narrow(dequantized);
        error += squares(difference);
        energy += squares(coefs);
    }
    (sum_of(error), sum_of(energy))
}

/// Absolute differences of two rows, whose sum is the sum of the lanes.
#[inline(always)]
fn row_sad<const W: usize>(a: &[u8; W], b: &[u8; W]) -> u64x2 {
    let (a, b) = (line_of(a), line_of(b));
    let mut sums = u64x2::ZERO;
    for i in 0..vectors(W) {
        sums += absolute_differences(a[i], b[i]);
    }
    sums
}

/// Sum of a row.
#[inline(always)]
fn row_sum<const W: usize>(row: &[u8; W]) -> u32 {
    sum_of(row_sad(row, &[0; W])) as u32
}

/// Sum of the absolute differences.
#[inline]
pub fn sad<const W: usize>(a: View<'_>, b: View<'_>, height: usize) -> u32 {
    let mut sums = u64x2::ZERO;
    for_each_row!(W, height, (a, b) => sums += row_sad(a, b));
    sum_of(sums) as u32
}

/// Sum of the absolute differences if it is below `limit`. Large blocks give up as soon as it is not.
#[inline]
pub fn sad_below<const W: usize>(a: View<'_>, b: View<'_>, height: usize, limit: u32) -> Option<u32> {
    let mut sum = 0;
    let part = height.clamp(1, 16);
    for y in (0..height).step_by(part) {
        sum += sad::<W>(a.at(0, y), b.at(0, y), part);
        if sum >= limit {
            return None;
        }
    }
    Some(sum)
}

/// Variance and sum of the squared errors of a source against samples between those of a reference. `offset` is the
/// horizontal and vertical distance from the samples of the reference, in eighths.
pub fn interpolated_variance(
    source: View<'_>,
    reference: View<'_>,
    offset: [usize; 2],
    width: usize,
    height: usize,
) -> (u32, u32) {
    let (squares, sum) = by_width!(width, interpolated_differences(source, reference, offset, height));
    (remove_mean(squares, sum, width * height), squares)
}

fn interpolated_differences<const W: usize>(
    source: View<'_>,
    reference: View<'_>,
    offset: [usize; 2],
    height: usize,
) -> (u32, i32) {
    let [horizontal, vertical] = offset;
    let line = |samples: &[u8]| line_of::<W>(start_of(samples));
    let read = |row: &[u8]| {
        if horizontal == 0 {
            line(row)
        } else {
            blend(line(row), line(&row[1..]), horizontal, W)
        }
    };
    let mut rows = reference.samples.chunks(reference.stride);
    let mut above = rows.next().map_or([u8x16::ZERO; 4], read);
    let mut differences = Differences::new();
    if vertical == 0 {
        for source in source.rows::<W>(height) {
            differences.add_row(above, line_of(source), W);
            above = rows.next().map_or(above, read);
        }
    } else {
        for (source, row) in source.rows::<W>(height).zip(rows) {
            let below = read(row);
            differences.add_row(blend(above, below, vertical, W), line_of(source), W);
            above = below;
        }
    }
    differences.total()
}

/// Samples between those of two rows, at a distance in eighths: `(a * (8 - eighths) + b * eighths + 4) >> 3`.
///
/// This takes one average for each bit of the distance, because processors have an instruction for 16 of them. Only the
/// last one rounds up, which gives the same samples.
#[inline(always)]
fn blend(a: Line, b: Line, eighths: usize, width: usize) -> Line {
    let (up, down) = (average_up, average_down);
    match eighths {
        1 => merge(a, b, width, |a, b| up(a, down(a, down(a, b)))),
        2 => merge(a, b, width, |a, b| up(a, down(a, b))),
        3 => merge(a, b, width, |a, b| up(a, down(b, down(a, b)))),
        4 => merge(a, b, width, up),
        5 => merge(a, b, width, |a, b| up(b, down(a, down(a, b)))),
        6 => merge(a, b, width, |a, b| up(b, down(a, b))),
        _ => merge(a, b, width, |a, b| up(b, down(b, down(a, b)))),
    }
}

#[inline(always)]
fn merge(mut a: Line, b: Line, width: usize, average: impl Fn(u8x16, u8x16) -> u8x16) -> Line {
    for (a, b) in a.iter_mut().zip(b).take(vectors(width)) {
        *a = average(*a, b);
    }
    a
}

/// Average of a small square of samples.
pub fn average<const W: usize>(samples: View<'_>) -> i32 {
    let sum: u32 = samples.rows::<W>(W).map(row_sum).sum();
    let count = (W * W) as u32;
    ((sum + count / 2) / count) as i32
}

/// Difference between the largest and the smallest absolute difference of 8x8 samples.
///
/// The vectors are explicit because Rust 1.82 gives wrong results for the smallest and largest of a loop over the samples.
pub fn difference_range(a: View<'_>, b: View<'_>) -> i32 {
    let (mut smallest, mut largest) = (u8x16::splat(255), u8x16::ZERO);
    for (a, b) in a.rows::<8>(8).zip(b.rows::<8>(8)) {
        // The row twice, for all the lanes to have a difference.
        let [a, b] = [a, b].map(|row| cast::<[[u8; 8]; 2], u8x16>([*row; 2]));
        let difference = a.saturating_sub(b) | b.saturating_sub(a);
        smallest = smallest.min(difference);
        largest = largest.max(difference);
    }
    let smallest = smallest.to_array().into_iter().map(i32::from).fold(255, i32::min);
    let largest = largest.to_array().into_iter().map(i32::from).fold(0, i32::max);
    largest - smallest
}

/// Sums of the columns of a block, scaled by its height, which is a power of two.
pub fn column_sums(samples: View<'_>, height: usize, out: &mut [i16]) {
    let shift = height.ilog2() - 1;
    for (i, out) in out.chunks_exact_mut(16).enumerate() {
        let (mut first, mut second) = (i16x8::ZERO, i16x8::ZERO);
        for row in samples.at(16 * i, 0).rows::<16>(height) {
            let row = u8x16::new(*row);
            first += i16x8::from_u8x16_low(row);
            second += i16x8::from_u8x16_high(row);
        }
        out[..8].copy_from_slice((first >> shift).as_array_ref());
        out[8..].copy_from_slice((second >> shift).as_array_ref());
    }
}

/// Sums of the rows of a block, scaled by its width. There is one for each value of `out`.
pub fn row_sums(samples: View<'_>, width: usize, out: &mut [i16]) {
    let shift = 3 + (width >> 5);
    by_width!(width, row_sums_of(samples, shift, out));
}

fn row_sums_of<const W: usize>(samples: View<'_>, shift: usize, out: &mut [i16]) {
    let rows = samples.rows::<W>(out.len());
    for (out, row) in out.iter_mut().zip(rows) {
        *out = (row_sum(row) >> shift) as i16;
    }
}

/// Variance of the difference between two series, times their length, which is a multiple of 8.
pub fn series_variance(a: &[i16], b: &[i16]) -> i32 {
    let (mut squares, mut sums) = (i32x4::ZERO, i32x4::ZERO);
    for (a, b) in a.chunks_exact(8).zip(b.chunks_exact(8)) {
        let difference = load(a) - load(b);
        squares += difference.dot(difference);
        sums += difference.dot(i16x8::ONE);
    }
    let sum = sums.reduce_add();
    squares.reduce_add() - ((sum * sum) >> b.len().ilog2())
}

#[cfg(test)]
mod tests {
    use super::*;

    const STRIDE: usize = 80;

    /// Noise, and the largest differences.
    fn planes() -> [[Vec<u8>; 2]; 2] {
        let noise = |seed: u32| {
            let values = (0..STRIDE * 65).map(|i| (i as u32 + seed).wrapping_mul(2_654_435_769) >> 24);
            values.map(|value| value as u8).collect()
        };
        [
            [noise(0), noise(100_000)],
            [vec![255; STRIDE * 65], vec![0; STRIDE * 65]],
        ]
    }

    /// Sums of the squares, of the differences and of their absolute values.
    fn compare(a: impl Fn(usize) -> u8, b: impl Fn(usize) -> u8, width: usize, height: usize) -> (u32, i32, u32) {
        let (mut squares, mut sum, mut absolute) = (0, 0, 0);
        for i in (0..height).flat_map(|y| (0..width).map(move |x| y * STRIDE + x)) {
            let difference = i32::from(a(i)) - i32::from(b(i));
            squares += (difference * difference) as u32;
            sum += difference;
            absolute += difference.unsigned_abs();
        }
        (squares, sum, absolute)
    }

    #[test]
    fn blocks_are_compared_like_samples() {
        for [a, b] in &planes() {
            let (first, second) = (View::new(a, STRIDE), View::new(b, STRIDE));
            for (width, height) in [(4, 8), (8, 4), (8, 8), (16, 32), (32, 16), (64, 64)] {
                let (squares, sum, absolute) = compare(|i| a[i], |i| b[i], width, height);
                assert_eq!(differences(first, second, width, height), (squares, sum));
                assert_eq!(by_width!(width, sad(first, second, height)), absolute);
                let (squares, sum, _) = compare(|i| a[i], |_| 0, width, height);
                assert_eq!(spread(first, width, height), remove_mean(squares, sum, width * height));
            }
        }
    }

    #[test]
    fn samples_between_others_are_weighted_averages() {
        for [a, b] in &planes() {
            let blend = |a: u8, b: u8, eighths: usize| {
                ((usize::from(a) * (8 - eighths) + usize::from(b) * eighths + 4) / 8) as u8
            };
            for (width, height) in [(4, 4), (8, 16), (64, 64)] {
                for (x, y) in (0..64).map(|i| (i / 8, i % 8)) {
                    // The samples on the right and below only matter when they have a weight.
                    let row = |i: usize| blend(b[i], if x == 0 { 0 } else { b[i + 1] }, x);
                    let sample = |i: usize| blend(row(i), if y == 0 { 0 } else { row(i + STRIDE) }, y);
                    let (squares, sum, _) = compare(|i| a[i], sample, width, height);
                    let result =
                        interpolated_variance(View::new(a, STRIDE), View::new(b, STRIDE), [x, y], width, height);
                    assert_eq!(result, (remove_mean(squares, sum, width * height), squares), "{x} {y}");
                }
            }
        }
    }

    #[test]
    fn ranges_are_those_of_the_differences() {
        for [a, b] in &planes() {
            for start in 0..STRIDE {
                let (a, b) = (&a[start..], &b[start..]);
                let positions = (0..64).map(|i| i / 8 * STRIDE + i % 8);
                let mut differences: Vec<i32> = positions.map(|i| i32::from(a[i]) - i32::from(b[i])).collect();
                differences.sort_unstable_by_key(|difference| difference.abs());
                assert_eq!(
                    difference_range(View::new(a, STRIDE), View::new(b, STRIDE)),
                    differences[63].abs() - differences[0].abs()
                );
            }
        }
    }

    #[test]
    fn differences_are_only_added_up_to_the_limit() {
        for [a, b] in &planes() {
            for (width, height) in [(4, 8), (16, 32), (64, 64)] {
                let (a, b) = (View::new(a, STRIDE), View::new(b, STRIDE));
                let sum = by_width!(width, sad(a, b, height));
                let below = |limit| by_width!(width, sad_below(a, b, height, limit));
                assert_eq!([below(sum + 1), below(sum), below(1)], [Some(sum), None, None]);
            }
        }
    }
}
