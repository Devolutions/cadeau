//! Measures of the differences between blocks of samples (`vpx_dsp`).

use bytemuck::cast;
use wide::{i16x8, i32x4, u64x2, u8x16};
use xmf_vp9_avx2::Avx2;

use super::dsp_avx2;
use super::picture::Plane;
use crate::lanes::{
    absolute_differences, add_pairs, average_down, average_up, load, load_narrow, load_samples, store, total, totals,
    widen_first, widen_last, AbsoluteSums,
};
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
        let (mut rest_a, mut rest_b) = ($a.samples, $b.samples);
        // There can be less than a stride after the last row.
        for _ in 1..$height {
            let (a, b);
            (a, rest_a) = rest_a.split_at(stride_a);
            (b, rest_b) = rest_b.split_at(stride_b);
            let ($a, $b) = (start_of::<$width, _>(a), start_of::<$width, _>(b));
            $action;
        }
        let ($a, $b) = (start_of::<$width, _>(rest_a), start_of::<$width, _>(rest_b));
        $action;
    }};
}

/// Sum of the squared differences, and sum of the differences.
#[inline]
pub fn differences(a: View<'_>, b: View<'_>, width: usize, height: usize) -> (u32, i32) {
    by_width!(width, differences_of(a, b, height))
}

fn differences_of<const W: usize>(a: View<'_>, b: View<'_>, height: usize) -> (u32, i32) {
    if W >= 32 {
        if let Some(avx2) = Avx2::detect() {
            return avx2.run(dsp_avx2::Differences::<W> { a, b, height });
        }
    }
    let mut differences = Differences::new();
    for y in (0..height).step_by(ROWS_OF_SUMS) {
        let (a, b) = (a.at(0, y), b.at(0, y));
        for_each_row!(W, ROWS_OF_SUMS.min(height - y), (a, b) => differences.add_row(line_of(a), line_of(b), W));
        differences.widen_sums();
    }
    differences.total()
}

/// The [`differences`] of each square of 8x8 samples of a block, whose width is 16 or more.
pub fn square_differences(a: View<'_>, b: View<'_>, width: usize, out: &mut [(u32, i32)]) {
    by_width!(width, square_differences_of(a, b, out));
}

fn square_differences_of<const W: usize>(a: View<'_>, b: View<'_>, out: &mut [(u32, i32)]) {
    for (y, out) in out.chunks_exact_mut(W / 8).enumerate() {
        let (a, b) = (a.at(0, 8 * y), b.at(0, 8 * y));
        let mut sums = [(i32x4::ZERO, i16x8::ZERO); 8];
        for_each_row!(W, 8, (a, b) => {
            let (a, b) = (line_of(a), line_of(b));
            for (i, sums) in sums.chunks_exact_mut(2).take(vectors(W)).enumerate() {
                let low = widen_first(a[i]) - widen_first(b[i]);
                let high = widen_last(a[i]) - widen_last(b[i]);
                for ((squares, sum), difference) in sums.iter_mut().zip([low, high]) {
                    *squares += difference.dot(difference);
                    *sum += difference;
                }
            }
        });
        for (out, (squares, sum)) in out.iter_mut().zip(sums) {
            *out = (squares.reduce_add() as u32, sum.dot(i16x8::ONE).reduce_add());
        }
    }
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
        line[0] = vector_of(samples);
    } else {
        for (lanes, samples) in line.iter_mut().zip(samples.chunks_exact(16)) {
            *lanes = u8x16::new(samples.try_into().expect("the chunks have this length"));
        }
    }
    line
}

/// Number of rows of 64 differences whose sums have 16 bits.
const ROWS_OF_SUMS: usize = 16;

/// Adds up the differences of the rows of a block.
struct Differences {
    squares: i32x4,
    /// Sums that are not in `sum` yet.
    sums: i16x8,
    sum: i32x4,
}

impl Differences {
    #[inline(always)]
    fn new() -> Self {
        Differences {
            squares: i32x4::ZERO,
            sums: i16x8::ZERO,
            sum: i32x4::ZERO,
        }
    }

    /// Adds a row. [`widen_sums`](Self::widen_sums) is needed after [`ROWS_OF_SUMS`].
    #[inline(always)]
    fn add_row(&mut self, a: Line, b: Line, width: usize) {
        let mut add = |difference: i16x8| {
            self.squares += difference.dot(difference);
            self.sums += difference;
        };
        for i in 0..vectors(width) {
            add(widen_first(a[i]) - widen_first(b[i]));
            if width > 8 {
                add(widen_last(a[i]) - widen_last(b[i]));
            }
        }
    }

    #[inline(always)]
    fn widen_sums(&mut self) {
        self.sum += self.sums.dot(i16x8::ONE);
        self.sums = i16x8::ZERO;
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
    // The number of samples is a power of two.
    squares - ((i64::from(sum) * i64::from(sum)) >> samples.ilog2()) as u32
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
        sums.widen_sums();
    }
    sums.total()
}

/// From a row of a residual to the next one.
pub const RESIDUAL_STRIDE: usize = 64;

/// Stores `source - prediction`. The output has rows of [`RESIDUAL_STRIDE`] values.
pub fn subtract(out: &mut [i16], source: View<'_>, prediction: View<'_>, width: usize, height: usize) {
    by_width!(width, subtract_of(out, source, prediction, height));
}

fn subtract_of<const W: usize>(out: &mut [i16], source: View<'_>, prediction: View<'_>, height: usize) {
    let mut rows = out.chunks_mut(RESIDUAL_STRIDE);
    for_each_row!(W, height, (source, prediction) => {
        let out = &mut rows.next().expect("the residual has as many rows")[..W];
        if W <= 8 {
            let difference = load_samples::<W>(source) - load_samples::<W>(prediction);
            out.copy_from_slice(&difference.as_array_ref()[..W]);
        } else {
            let (source, prediction) = (line_of(source), line_of(prediction));
            for (i, out) in out.chunks_exact_mut(16).enumerate() {
                let low = widen_first(source[i]) - widen_first(prediction[i]);
                let high = widen_last(source[i]) - widen_last(prediction[i]);
                store(low, out);
                store(high, &mut out[8..]);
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
    sums_of_pairs(values.dot(values))
}

/// Sums of the first two lanes, and of the last two. They have no sign.
#[inline(always)]
pub fn sums_of_pairs(values: i32x4) -> u64x2 {
    let values: u64x2 = cast(values);
    (values & u64x2::splat(0xFFFF_FFFF)) + (values >> 32)
}

#[inline(always)]
pub fn sum_of(sums: u64x2) -> i64 {
    let [a, b] = sums.to_array();
    (a + b) as i64
}

/// Error of the dequantized coefficients, and energy of the coefficients. The dequantized ones are limited to 16 bits.
pub fn block_error(coefs: &[i16], dequantized: &[i32]) -> (i64, i64) {
    if coefs.len() >= 8 * 8 {
        if let Some(avx2) = Avx2::detect() {
            return avx2.run(dsp_avx2::BlockError { coefs, dequantized });
        }
    }
    block_error_narrow(coefs, dequantized)
}

/// With vectors of 16 bytes.
#[inline(always)]
fn block_error_narrow(coefs: &[i16], dequantized: &[i32]) -> (i64, i64) {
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
fn row_sad<const W: usize>(a: &[u8; W], b: &[u8; W]) -> AbsoluteSums {
    let (a, b) = (line_of(a), line_of(b));
    let mut sums = AbsoluteSums::ZERO;
    for i in 0..vectors(W) {
        sums += absolute_differences(a[i], b[i]);
    }
    sums
}

/// Sum of a row.
#[inline(always)]
fn row_sum<const W: usize>(row: &[u8; W]) -> u32 {
    total(row_sad(row, &[0; W]))
}

/// Sum of the absolute differences.
#[inline]
pub fn sad<const W: usize>(a: View<'_>, b: View<'_>, height: usize) -> u32 {
    let mut sums = AbsoluteSums::ZERO;
    for_each_row!(W, height, (a, b) => sums += row_sad(a, b));
    total(sums)
}

/// Sum of the absolute differences if it is below `limit`. This gives up as soon as it is not.
#[inline]
pub fn sad_below<const W: usize>(a: View<'_>, b: View<'_>, height: usize, limit: u32) -> Option<u32> {
    let mut sum = 0;
    for part in 0..height.div_ceil(8) {
        let y = 8 * part;
        sum += sad::<W>(a.at(0, y), b.at(0, y), (height - y).min(8));
        if sum >= limit {
            return None;
        }
    }
    Some(sum)
}

/// A block to compare with many parts of a reference.
///
/// The rows of a narrow block are next to each other, so there is less to read and to check for each comparison.
pub struct Packed<'a> {
    source: View<'a>,
    /// One row of 16 samples, or two rows of 8, in each vector.
    vectors: [u8x16; 32],
}

impl<'a> Packed<'a> {
    pub fn new<const W: usize>(source: View<'a>, height: usize) -> Self {
        let mut vectors = [u8x16::ZERO; 32];
        if W == 16 {
            for (vector, row) in vectors.iter_mut().zip(source.rows::<W>(height)) {
                *vector = vector_of(row);
            }
        } else if W == 8 {
            for (y, vector) in vectors[..height / 2].iter_mut().enumerate() {
                *vector = two_rows(source.samples, source.stride, 2 * y);
            }
        }
        Packed { source, vectors }
    }
}

/// The first eight samples of a row and of the next one.
#[inline(always)]
fn two_rows(samples: &[u8], stride: usize, y: usize) -> u8x16 {
    let row = |y: usize| *start_of::<8, _>(&samples[y * stride..]);
    cast([row(y), row(y + 1)])
}

/// Sums of the absolute differences with four blocks of a plane, which start at `starts`.
///
/// This is faster than one block after the other: the blocks have the same length, so one check for each row is enough
/// for all of them, and the processor reads them at the same time.
#[inline(always)]
pub fn four_sads<const W: usize>(source: &Packed<'_>, plane: &Plane, starts: [usize; 4], height: usize) -> i32x4 {
    if W >= 32 {
        if let Some(avx2) = Avx2::detect() {
            return i32x4::new(avx2.run(dsp_avx2::FourSads::<W> {
                source: source.source,
                plane: View::new(&plane.data, plane.stride),
                starts,
                height,
            }));
        }
    }
    let stride = plane.stride;
    let len = (height - 1) * stride + W;
    let [a, b, c, d] = starts;
    let block = |start: usize| &plane.data[start..][..len];
    let (a, b, c, d) = (block(a), block(b), block(c), block(d));
    let [mut sum_a, mut sum_b, mut sum_c, mut sum_d] = [AbsoluteSums::ZERO; 4];
    if W == 16 {
        for (y, &row) in source.vectors[..height].iter().enumerate() {
            let start = y * stride;
            let sad = |block: &[u8]| absolute_differences(row, vector_of::<16>(start_of(&block[start..])));
            sum_a += sad(a);
            sum_b += sad(b);
            sum_c += sad(c);
            sum_d += sad(d);
        }
    } else if W == 8 {
        for (y, &rows) in source.vectors[..height / 2].iter().enumerate() {
            let sad = |block: &[u8]| absolute_differences(rows, two_rows(block, stride, 2 * y));
            sum_a += sad(a);
            sum_b += sad(b);
            sum_c += sad(c);
            sum_d += sad(d);
        }
    } else {
        for y in 0..height {
            let row = start_of::<W, _>(&source.source.samples[y * source.source.stride..]);
            let start = y * stride;
            sum_a += row_sad(row, start_of(&a[start..]));
            sum_b += row_sad(row, start_of(&b[start..]));
            sum_c += row_sad(row, start_of(&c[start..]));
            sum_d += row_sad(row, start_of(&d[start..]));
        }
    }
    totals([sum_a, sum_b, sum_c, sum_d])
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
    /// Calls the function for blocks of up to this height. The buffer of the smaller ones takes less time to clear.
    macro_rules! up_to {
        ($height:literal) => {
            match width {
                4 => interpolated_differences::<4, { $height + 1 }>(source, reference, offset, height),
                8 => interpolated_differences::<8, { $height + 1 }>(source, reference, offset, height),
                16 => interpolated_differences::<16, { $height + 1 }>(source, reference, offset, height),
                32 => interpolated_differences::<32, { $height + 1 }>(source, reference, offset, height),
                _ => interpolated_differences::<64, { $height + 1 }>(source, reference, offset, height),
            }
        };
    }
    let (squares, sum) = if height <= 16 { up_to!(16) } else { up_to!(64) };
    (remove_mean(squares, sum, width * height), squares)
}

/// Calls a function whose first generic parameter is a distance in eighths. With a constant, the compiler makes a loop
/// for each distance.
macro_rules! by_eighths {
    ($eighths:expr, $function:ident$(::<_, $width:literal>)?($($argument:expr),*)) => {
        match $eighths {
            0 => $function::<0 $(, $width)?>($($argument),*),
            1 => $function::<1 $(, $width)?>($($argument),*),
            2 => $function::<2 $(, $width)?>($($argument),*),
            3 => $function::<3 $(, $width)?>($($argument),*),
            4 => $function::<4 $(, $width)?>($($argument),*),
            5 => $function::<5 $(, $width)?>($($argument),*),
            6 => $function::<6 $(, $width)?>($($argument),*),
            _ => $function::<7 $(, $width)?>($($argument),*),
        }
    };
}
pub(super) use by_eighths;

fn interpolated_differences<const W: usize, const ROWS: usize>(
    source: View<'_>,
    reference: View<'_>,
    [horizontal, vertical]: [usize; 2],
    height: usize,
) -> (u32, i32) {
    if W >= 32 {
        if let Some(avx2) = Avx2::detect() {
            return avx2.run(dsp_avx2::InterpolatedDifferences::<W, ROWS> {
                source,
                reference,
                offset: [horizontal, vertical],
                height,
            });
        }
    }
    let mut differences = Differences::new();
    let mut rows = [u8x16::ZERO; ROWS];
    let rows = &mut rows[..height + usize::from(vertical != 0)];
    // One column of vectors after the other, because the processor has enough registers for one.
    for x in (0..W).step_by(16) {
        let (source, reference) = (source.at(x, 0), reference.at(x, 0));
        let differences = &mut differences;
        match W {
            4 => {
                by_eighths!(horizontal, blend_columns::<_, 4>(reference, rows));
                by_eighths!(vertical, add_blended_rows::<_, 4>(differences, source, rows));
            }
            8 => {
                by_eighths!(horizontal, blend_columns::<_, 8>(reference, rows));
                by_eighths!(vertical, add_blended_rows::<_, 8>(differences, source, rows));
            }
            _ => {
                by_eighths!(horizontal, blend_columns::<_, 16>(reference, rows));
                by_eighths!(vertical, add_blended_rows::<_, 16>(differences, source, rows));
            }
        }
    }
    differences.total()
}

/// Samples between those of two columns.
fn blend_columns<const EIGHTHS: usize, const W: usize>(samples: View<'_>, out: &mut [u8x16]) {
    let mut start = 0;
    for out in out {
        *out = if EIGHTHS == 0 {
            vector_of::<W>(start_of(&samples.samples[start..]))
        } else {
            let row = &samples.samples[start..][..=W];
            blend::<EIGHTHS>(vector_of::<W>(start_of(row)), vector_of::<W>(start_of(&row[1..])))
        };
        start += samples.stride;
    }
}

/// Adds the differences between a source and the samples between those of two rows.
fn add_blended_rows<const EIGHTHS: usize, const W: usize>(
    differences: &mut Differences,
    source: View<'_>,
    rows: &[u8x16],
) {
    let Some((&first, below)) = rows.split_first() else {
        return;
    };
    let rows = if EIGHTHS == 0 { rows } else { below };
    let mut above = first;
    let mut squares = differences.squares;
    // 16 bits are enough for the sums of 128 differences.
    let mut sum = i16x8::ZERO;
    let mut start = 0;
    for &below in rows {
        let samples = if EIGHTHS == 0 {
            below
        } else {
            blend::<EIGHTHS>(above, below)
        };
        above = below;
        let source_row = vector_of::<W>(start_of(&source.samples[start..]));
        start += source.stride;
        let mut add = |difference: i16x8| {
            squares += difference.dot(difference);
            sum += difference;
        };
        add(widen_first(samples) - widen_first(source_row));
        if W > 8 {
            add(widen_last(samples) - widen_last(source_row));
        }
    }
    differences.squares = squares;
    differences.sum += add_pairs(sum);
}

/// Reads at most 16 samples. The others are zeros.
#[inline(always)]
fn vector_of<const W: usize>(samples: &[u8; W]) -> u8x16 {
    let mut lanes = [0; 16];
    lanes[..W].copy_from_slice(samples);
    u8x16::new(lanes)
}

/// Samples between those of two rows, at a distance in eighths: `(a * (8 - eighths) + b * eighths + 4) >> 3`.
///
/// This takes one average for each bit of the distance, because processors have an instruction for 16 of them. Only the
/// last one rounds up, which gives the same samples.
#[inline(always)]
fn blend<const EIGHTHS: usize>(a: u8x16, b: u8x16) -> u8x16 {
    let (up, down) = (average_up, average_down);
    match EIGHTHS {
        0 => a,
        1 => up(a, down(a, down(a, b))),
        2 => up(a, down(a, b)),
        3 => up(a, down(b, down(a, b))),
        4 => up(a, b),
        5 => up(b, down(a, down(a, b))),
        6 => up(b, down(a, b)),
        _ => up(b, down(b, down(a, b))),
    }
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
    for (i, out) in out.chunks_mut(64).enumerate() {
        by_width!(out.len(), column_sums_of(samples.at(64 * i, 0), height, out));
    }
}

fn column_sums_of<const W: usize>(samples: View<'_>, height: usize, out: &mut [i16]) {
    let mut sums = [[i16x8::ZERO; 2]; 4];
    let sums = &mut sums[..vectors(W)];
    for row in samples.rows::<W>(height) {
        for ([first, last], samples) in sums.iter_mut().zip(line_of(row)) {
            *first += widen_first(samples);
            *last += widen_last(samples);
        }
    }
    let shift = height.ilog2() - 1;
    for (out, sums) in out.chunks_exact_mut(8).zip(sums.iter().flatten()) {
        out.copy_from_slice((*sums >> shift).as_array_ref());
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
    use crate::encoder::picture::Picture;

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
            for (width, height) in [(4, 8), (8, 4), (8, 8), (16, 32), (32, 16), (32, 64), (64, 32), (64, 64)] {
                let (squares, sum, absolute) = compare(|i| a[i], |i| b[i], width, height);
                assert_eq!(differences(first, second, width, height), (squares, sum));
                assert_eq!(by_width!(width, sad(first, second, height)), absolute);
                let (squares, sum, _) = compare(|i| a[i], |_| 0, width, height);
                assert_eq!(spread(first, width, height), remove_mean(squares, sum, width * height));
            }
        }
    }

    #[test]
    fn four_blocks_are_compared_like_one() {
        let [mut plane, ..] = Picture::new(STRIDE, 65, 1).expect("enough memory").planes;
        for [a, b] in &planes() {
            for (sample, &value) in plane.data.iter_mut().zip(b.iter().cycle()) {
                *sample = value;
            }
            let source = View::new(a, STRIDE);
            let starts = [0, 1, 90, plane.stride + 3];
            for (width, height) in [
                (8, 8),
                (8, 16),
                (16, 8),
                (16, 32),
                (32, 16),
                (32, 64),
                (64, 32),
                (64, 64),
            ] {
                let expected = starts.map(|start| {
                    let block = View::new(&plane.data[start..], plane.stride);
                    by_width!(width, sad(source, block, height)) as i32
                });
                let sums = match width {
                    8 => four_sads::<8>(&Packed::new::<8>(source, height), &plane, starts, height),
                    16 => four_sads::<16>(&Packed::new::<16>(source, height), &plane, starts, height),
                    32 => four_sads::<32>(&Packed::new::<32>(source, height), &plane, starts, height),
                    _ => four_sads::<64>(&Packed::new::<64>(source, height), &plane, starts, height),
                };
                assert_eq!(sums.to_array(), expected, "{width}x{height}");
            }
        }
    }

    #[test]
    fn samples_between_others_are_weighted_averages() {
        for [a, b] in &planes() {
            let blend = |a: u8, b: u8, eighths: usize| {
                ((usize::from(a) * (8 - eighths) + usize::from(b) * eighths + 4) / 8) as u8
            };
            for (width, height) in [(4, 4), (8, 16), (16, 8), (32, 16), (64, 64)] {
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
    fn errors_are_those_of_each_coefficient() {
        let mut state = 1u32;
        let mut noise = || {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 16) as i16
        };
        for len in [16, 64, 256, 1024] {
            let coefs: Vec<i16> = (0..len).map(|_| noise()).collect();
            // Some do not have 16 bits.
            let dequantized: Vec<i32> = (0..len).map(|i| i32::from(noise()) * (1 + i % 3)).collect();
            let (mut error, mut energy) = (0, 0);
            for (coef, dequantized) in coefs.iter().zip(&dequantized) {
                let limited = (*dequantized).clamp(i16::MIN.into(), i16::MAX.into()) as i16;
                let difference = i64::from(coef.wrapping_sub(limited));
                error += difference * difference;
                energy += i64::from(*coef) * i64::from(*coef);
            }
            assert_eq!(block_error(&coefs, &dequantized), (error, energy));
            assert_eq!(block_error_narrow(&coefs, &dequantized), (error, energy));
        }
    }

    #[test]
    fn squares_are_compared_like_blocks() {
        for [a, b] in &planes() {
            let (a, b) = (View::new(a, STRIDE), View::new(b, STRIDE));
            for width in [16, 32, 64] {
                let mut squares = [(0, 0); 64];
                let squares = &mut squares[..width / 8 * 4];
                square_differences(a, b, width, squares);
                for (i, &square) in squares.iter().enumerate() {
                    let (x, y) = (i % (width / 8) * 8, i / (width / 8) * 8);
                    assert_eq!(square, differences(a.at(x, y), b.at(x, y), 8, 8));
                }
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
