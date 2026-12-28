//! Measures of the differences between blocks of samples (`vpx_dsp`).

use bytemuck::cast;
use wide::{i16x8, i32x4, u64x2, u8x16};

use super::picture::Plane;
use crate::lanes::{load, load_narrow, load_samples};

/// A position in a plane. The samples after it are at `stride` from one row to the next.
#[derive(Clone, Copy)]
pub struct View<'a> {
    pub samples: &'a [u8],
    pub stride: usize,
}

impl<'a> View<'a> {
    #[inline]
    pub fn new(samples: &'a [u8], stride: usize) -> Self {
        View { samples, stride }
    }

    #[inline]
    pub fn of(plane: &'a Plane, x: usize, y: usize) -> Self {
        View::new(&plane.data[plane.at(x, y)..], plane.stride)
    }

    /// Like [`of`](Self::of), but the position can be in the border.
    #[inline]
    pub fn around(plane: &'a Plane, x: isize, y: isize) -> Self {
        View::new(&plane.data[plane.at_signed(x, y)..], plane.stride)
    }

    #[inline]
    pub fn at(self, x: usize, y: usize) -> Self {
        View::new(&self.samples[y * self.stride + x..], self.stride)
    }

    /// The first `W` samples of the first `height` rows.
    #[inline(always)]
    pub fn rows<const W: usize>(self, height: usize) -> Rows<'a, W> {
        // With this, there is only one length to check for each row.
        assert!(self.stride >= W, "rows of {W} samples in {}", self.stride);
        Rows {
            samples: self.samples,
            stride: self.stride,
            height,
        }
    }
}

/// Rows of `W` samples. Unlike `chunks`, it needs no division.
pub struct Rows<'a, const W: usize> {
    samples: &'a [u8],
    stride: usize,
    height: usize,
}

impl<'a, const W: usize> Iterator for Rows<'a, W> {
    type Item = &'a [u8; W];

    #[inline(always)]
    fn next(&mut self) -> Option<Self::Item> {
        self.height = self.height.checked_sub(1)?;
        let row = if self.height == 0 {
            self.samples
        } else {
            let (row, rest) = self.samples.split_at(self.stride);
            self.samples = rest;
            row
        };
        Some(start_of(row))
    }
}

#[inline(always)]
fn start_of<const W: usize>(row: &[u8]) -> &[u8; W] {
    row[..W].try_into().expect("the slice has this length")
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
            let ($a, $b) = (start_of::<$width>(a), start_of::<$width>(b));
            $action;
        }
        let ($a, $b) = (start_of::<$width>(last_a), start_of::<$width>(last_b));
        $action;
    }};
}

/// Calls a function that is generic over the width of a block.
macro_rules! by_width {
    ($width:expr, $function:ident($($argument:expr),*)) => {
        match $width {
            4 => $function::<4>($($argument),*),
            8 => $function::<8>($($argument),*),
            16 => $function::<16>($($argument),*),
            32 => $function::<32>($($argument),*),
            _ => $function::<64>($($argument),*),
        }
    };
}
pub(super) use by_width;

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
type Line = [i16x8; 8];

/// Reads a row of `W` samples.
#[inline(always)]
fn line_of<const W: usize>(samples: &[u8; W]) -> Line {
    let mut line = [i16x8::ZERO; 8];
    if W < 8 {
        line[0] = load_samples::<4>(samples);
    } else {
        for (lanes, samples) in line.iter_mut().zip(samples.chunks_exact(8)) {
            *lanes = load_samples::<8>(samples);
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
        for i in 0..width.div_ceil(8) {
            let difference = a[i] - b[i];
            self.squares += difference.dot(difference);
            row_sum += difference;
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
        sums.add_row(line_of(row), [i16x8::ZERO; 8], W);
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
    let mut squares = i32x4::ZERO;
    for row in differences.chunks(stride).take(size) {
        for values in row[..size].chunks(8) {
            let mut lanes = [0; 8];
            lanes[..values.len()].copy_from_slice(values);
            let lanes = i16x8::new(lanes);
            squares += lanes.dot(lanes);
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

/// Error of the dequantized coefficients, and energy of the coefficients. The values are limited to 16 bits.
pub fn block_error(coefs: &[i32], dequantized: &[i32]) -> (i64, i64) {
    let (mut error, mut energy) = (u64x2::ZERO, u64x2::ZERO);
    for (coefs, dequantized) in coefs.chunks_exact(8).zip(dequantized.chunks_exact(8)) {
        let coefs = load_narrow(coefs);
        let difference = coefs - load_narrow(dequantized);
        error += squares(difference);
        energy += squares(coefs);
    }
    (sum_of(error), sum_of(energy))
}

/// Sum of the absolute differences of two rows.
#[inline(always)]
fn row_sad<const W: usize>(a: &[u8; W], b: &[u8; W]) -> u32 {
    // The compiler knows an instruction for this, when the values have 32 bits and there are at most 16 of them.
    let part = |a: &[u8], b: &[u8]| -> u32 {
        let pairs = a.iter().zip(b);
        pairs.map(|(&a, &b)| (i32::from(a) - i32::from(b)).unsigned_abs()).sum()
    };
    if W < 16 {
        part(a, b)
    } else {
        a.chunks_exact(16)
            .zip(b.chunks_exact(16))
            .map(|(a, b)| part(a, b))
            .sum()
    }
}

/// Sum of a row.
#[inline(always)]
fn row_sum<const W: usize>(row: &[u8; W]) -> u32 {
    row_sad(row, &[0; W])
}

/// Sum of the absolute differences.
#[inline]
pub fn sad<const W: usize>(a: View<'_>, b: View<'_>, height: usize) -> u32 {
    let mut sum = 0;
    for_each_row!(W, height, (a, b) => sum += row_sad(a, b));
    sum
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
    let read = |row: &[u8]| {
        let line = |samples: &[u8]| line_of::<W>(samples[..W].try_into().expect("the slice has this length"));
        if horizontal == 0 {
            line(row)
        } else {
            blend(line(row), line(&row[1..]), horizontal, W)
        }
    };
    let mut rows = reference.samples.chunks(reference.stride);
    let mut above = rows.next().map_or([i16x8::ZERO; 8], read);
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

/// Samples between those of two rows, at a distance in eighths.
#[inline(always)]
fn blend(mut a: Line, b: Line, eighths: usize, width: usize) -> Line {
    let lanes = a.iter_mut().zip(b).take(width.div_ceil(8));
    if eighths == 4 {
        for (a, b) in lanes {
            *a = (*a + b + i16x8::ONE) >> 1;
        }
    } else {
        let weight = i16x8::splat(eighths as i16);
        for (a, b) in lanes {
            *a += ((b - *a) * weight + i16x8::splat(4)) >> 3;
        }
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
pub fn difference_range(a: View<'_>, b: View<'_>) -> i32 {
    let (mut smallest, mut largest) = (255, 0);
    for (a, b) in a.rows::<8>(8).zip(b.rows::<8>(8)) {
        for (&a, &b) in a.iter().zip(b) {
            let difference = a.abs_diff(b);
            smallest = smallest.min(difference);
            largest = largest.max(difference);
        }
    }
    i32::from(largest) - i32::from(smallest)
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
}
