//! Samples between those of a reference picture, and averages of two predictions.
//!
//! The blocks are up to 16 samples wide. The filters of the encoder also work on one more column, for its planes of half
//! samples.

use wide::{i16x8, u8x16};
use xmf_vp9_avx2::Avx2;

use super::interpolate_avx2::{self as with_avx2, Direction, HalfSamples, Source};
use super::lanes::{
    add_pairs, average_up, even_columns, join_even_and_odd, join_halves, load, load_rows, narrow, narrow_i32,
    odd_columns, store, widen_first, MAX_STRIDE,
};

/// Strides are at least this: the widest rows are those of the filters, for 16 columns.
pub(super) const MIN_STRIDE: usize = 16 + 5;

/// Calls a function whose generic parameter is the width of a block.
macro_rules! by_width {
    ($width:expr, $function:ident($($argument:expr),* $(,)?)) => {
        match $width {
            16 => $function::<16>($($argument),*),
            8 => $function::<8>($($argument),*),
            4 => $function::<4>($($argument),*),
            _ => $function::<2>($($argument),*),
        }
    };
}

/// Predicts a luma block of 4, 8 or 16 columns.
///
/// The block is at `at` in `src`, plus `fraction` (horizontal, then vertical) quarters of a sample. `src` must have two
/// more samples before it and three after it, in both directions, and a whole stride from the start of the last row.
#[inline]
pub fn predict_luma(
    src: &[u8],
    at: usize,
    stride: usize,
    dst: &mut [u8],
    dst_stride: usize,
    fraction: [u8; 2],
    [width, height]: [usize; 2],
) {
    if fraction == [0, 0] {
        copy(&src[at..], stride, dst, dst_stride, [width, height]);
        return;
    }
    if let Some(avx2) = Avx2::detect().filter(|_| width >= 8 && height % 2 == 0 && stride >= MIN_STRIDE) {
        let source = Source {
            samples: src,
            stride,
            height,
        };
        with_avx2::predict_luma(avx2, source, at, dst, dst_stride, fraction, width);
        return;
    }
    match width {
        16 => predict_between::<Two8>(src, at, stride, dst, dst_stride, fraction, height),
        8 => predict_between::<UpTo8<8>>(src, at, stride, dst, dst_stride, fraction, height),
        _ => predict_between::<UpTo8<4>>(src, at, stride, dst, dst_stride, fraction, height),
    }
}

/// A row of values with 16 bits: samples, or their sums.
trait Row: Copy + 'static {
    fn load(samples: &[u8]) -> u8x16;

    fn store(samples: u8x16, out: &mut [u8]);

    fn widen(samples: &[u8]) -> Self;

    /// Filters a row, and keeps the scale of 32. The first column is the third one of `samples`.
    fn sums_across(samples: &[u8]) -> Self;

    /// Calls a function on each vector.
    fn map(rows: [Self; 6], each: impl Fn([i16x8; 6]) -> i16x8) -> Self;

    /// Removes the scale of 32 of a filter.
    fn round(self) -> Self;

    /// Limits the values to those of samples.
    fn narrow(self) -> u8x16;
}

/// The first `W` lanes of a vector.
#[derive(Clone, Copy)]
struct UpTo8<const W: usize>(i16x8);

impl<const W: usize> Row for UpTo8<W> {
    #[inline(always)]
    fn load(samples: &[u8]) -> u8x16 {
        load::<W>(samples)
    }

    #[inline(always)]
    fn store(samples: u8x16, out: &mut [u8]) {
        store::<W>(samples, out);
    }

    #[inline(always)]
    fn widen(samples: &[u8]) -> Self {
        Self(widen_first(load::<W>(samples)))
    }

    #[inline(always)]
    fn sums_across(samples: &[u8]) -> Self {
        let samples = &samples[..W + 5];
        let at = |i: usize| widen_first(load::<W>(&samples[i..]));
        // The compiler does not inline `map` here.
        Self(six_taps([at(0), at(1), at(2), at(3), at(4), at(5)]))
    }

    #[inline(always)]
    fn map([a, b, c, d, e, f]: [Self; 6], each: impl Fn([i16x8; 6]) -> i16x8) -> Self {
        Self(each([a.0, b.0, c.0, d.0, e.0, f.0]))
    }

    #[inline(always)]
    fn round(self) -> Self {
        Self(round(self.0))
    }

    #[inline(always)]
    fn narrow(self) -> u8x16 {
        narrow(self.0, self.0)
    }
}

/// 16 columns: the even ones, then the odd ones. Separating them is faster than widening each half of the row.
#[derive(Clone, Copy)]
struct Two8(i16x8, i16x8);

impl Row for Two8 {
    #[inline(always)]
    fn load(samples: &[u8]) -> u8x16 {
        load::<16>(samples)
    }

    #[inline(always)]
    fn store(samples: u8x16, out: &mut [u8]) {
        store::<16>(samples, out);
    }

    #[inline(always)]
    fn widen(samples: &[u8]) -> Self {
        let samples = load::<16>(samples);
        Self(even_columns(samples), odd_columns(samples))
    }

    #[inline(always)]
    fn sums_across(samples: &[u8]) -> Self {
        let samples = &samples[..16 + 5];
        let at = |i: usize| load::<16>(&samples[i..]);
        // Columns that are at the same distance from each other are in several of the sums.
        let [start, middle, end] = [at(0), at(2), at(4)];
        let [a, b, c] = [even_columns(start), odd_columns(start), even_columns(middle)];
        let [d, e, f] = [odd_columns(middle), even_columns(end), odd_columns(end)];
        let g = odd_columns(at(5));
        Self(six_taps([a, b, c, d, e, f]), six_taps([b, c, d, e, f, g]))
    }

    #[inline(always)]
    fn map([a, b, c, d, e, f]: [Self; 6], each: impl Fn([i16x8; 6]) -> i16x8) -> Self {
        Self(
            each([a.0, b.0, c.0, d.0, e.0, f.0]),
            each([a.1, b.1, c.1, d.1, e.1, f.1]),
        )
    }

    #[inline(always)]
    fn round(self) -> Self {
        Self(round(self.0), round(self.1))
    }

    #[inline(always)]
    fn narrow(self) -> u8x16 {
        join_even_and_odd(narrow(self.0, self.1))
    }
}

#[inline(always)]
fn predict_between<R: Row>(
    src: &[u8],
    at: usize,
    stride: usize,
    dst: &mut [u8],
    dst_stride: usize,
    [x, y]: [u8; 2],
    height: usize,
) {
    // A position next to an even one is the average of two samples. The nearest one after 3/4 is the next sample.
    let next_column = at + usize::from(x / 2);
    let next_row = at + usize::from(y / 2) * stride;
    let full = |start: usize| rows(src, start, stride, height).map(R::load);
    let across = |start: usize| across_rows::<R>(src, start, stride, height);
    let down = |start: usize| down_rows::<R>(src, start, stride, height);
    let center = || center_rows::<R>(src, at, stride, height);
    match (x, y) {
        (2, 0) => put::<R>(across(at), dst, dst_stride),
        (_, 0) => put::<R>(averages(full(next_column), across(at)), dst, dst_stride),
        (0, 2) => put::<R>(down(at), dst, dst_stride),
        (0, _) => put::<R>(averages(full(next_row), down(at)), dst, dst_stride),
        (2, 2) => put::<R>(center(), dst, dst_stride),
        (2, _) => put::<R>(averages(across(next_row), center()), dst, dst_stride),
        (_, 2) => {
            // Both filters at once would need too many registers.
            let mut half = [u8x16::ZERO; 16];
            for (half, down) in half.iter_mut().zip(down(next_column)) {
                *half = down;
            }
            put::<R>(averages(half.into_iter(), center()), dst, dst_stride);
        }
        _ => put::<R>(averages(across(next_row), down(next_column)), dst, dst_stride),
    }
}

/// Rows of samples. This only checks the bounds once: `src` must have a whole stride from the start of the last row.
#[inline(always)]
fn rows(src: &[u8], start: usize, stride: usize, height: usize) -> impl Iterator<Item = &[u8]> {
    // The compiler then sees that the size does not overflow, and that the rows are long enough.
    assert!(height <= 32 && (MIN_STRIDE..=MAX_STRIDE).contains(&stride));
    let mut rest = &src[start..][..height * stride];
    // `chunks_exact` begins with a slow division.
    std::iter::from_fn(
        #[inline(always)]
        move || {
            if rest.len() < stride {
                return None;
            }
            let (row, next) = rest.split_at(stride);
            rest = next;
            Some(row)
        },
    )
}

#[inline(always)]
fn averages(a: impl Iterator<Item = u8x16>, b: impl Iterator<Item = u8x16>) -> impl Iterator<Item = u8x16> {
    a.zip(b).map(
        #[inline(always)]
        |(a, b)| average_up(a, b),
    )
}

/// Stores rows, up to the end of `out`.
#[inline(always)]
fn put<R: Row>(rows: impl Iterator<Item = u8x16>, out: &mut [u8], stride: usize) {
    for (row, out) in rows.zip(out.chunks_mut(stride)) {
        R::store(row, out);
    }
}

/// `a - 5 b + 20 c + 20 d - 5 e + f`
#[inline(always)]
fn six_taps([a, b, c, d, e, f]: [i16x8; 6]) -> i16x8 {
    let five_times = ((c + d) << 2) - (b + e);
    a + f + five_times + (five_times << 2)
}

/// Removes the scale of 32 of a filter.
#[inline(always)]
fn round(sums: i16x8) -> i16x8 {
    (sums + i16x8::splat(16)) >> 5
}

/// Half samples between those of each row.
#[inline(always)]
fn across_rows<R: Row>(src: &[u8], at: usize, stride: usize, height: usize) -> impl Iterator<Item = u8x16> + '_ {
    rows(src, at - 2, stride, height).map(
        #[inline(always)]
        |row| R::sums_across(row).round().narrow(),
    )
}

/// Half samples between each row and the next one.
#[inline(always)]
fn down_rows<R: Row>(src: &[u8], at: usize, stride: usize, height: usize) -> impl Iterator<Item = u8x16> + '_ {
    let row = |i: usize| &src[at + i * stride - 2 * stride..];
    let mut last = [
        R::widen(row(0)),
        R::widen(row(1)),
        R::widen(row(2)),
        R::widen(row(3)),
        R::widen(row(4)),
    ];
    rows(src, at + 3 * stride, stride, height).map(
        #[inline(always)]
        move |row| {
            let [a, b, c, d, e] = last;
            let f = R::widen(row);
            last = [b, c, d, e, f];
            R::map([a, b, c, d, e, f], six_taps).round().narrow()
        },
    )
}

/// Half samples in both directions.
#[inline(always)]
fn center_rows<R: Row>(src: &[u8], at: usize, stride: usize, height: usize) -> impl Iterator<Item = u8x16> + '_ {
    let row = |i: usize| &src[at + i * stride - 2 * stride - 2..];
    let mut last = [
        R::sums_across(row(0)),
        R::sums_across(row(1)),
        R::sums_across(row(2)),
        R::sums_across(row(3)),
        R::sums_across(row(4)),
    ];
    rows(src, at + 3 * stride - 2, stride, height).map(
        #[inline(always)]
        move |row| {
            let [a, b, c, d, e] = last;
            let f = R::sums_across(row);
            last = [b, c, d, e, f];
            R::map([a, b, c, d, e, f], filter_sums).narrow()
        },
    )
}

/// The sums of [`Row::sums_across`] for one column of eight rows.
#[inline(always)]
fn sums_of_column(src: &[u8], at: usize, stride: usize) -> i16x8 {
    let samples = load_rows::<8, 8>(&src[at - 2..], stride);
    let sums_of_two = |i: usize| {
        let pair = join_halves(samples[i], samples[i + 1]);
        let even = even_columns(pair).dot(i16x8::new([1, 20, -5, 0, 1, 20, -5, 0]));
        even + odd_columns(pair).dot(i16x8::new([-5, 20, 1, 0, -5, 20, 1, 0]))
    };
    let sums_of_four = |i: usize| add_pairs(sums_of_two(i), sums_of_two(i + 2));
    narrow_i32(sums_of_four(0), sums_of_four(4))
}

/// [`across_rows`] for one column.
#[inline(always)]
pub(super) fn across_column(src: &[u8], at: usize, stride: usize) -> u8x16 {
    let sums = round(sums_of_column(src, at, stride));
    narrow(sums, sums)
}

/// [`center_rows`] for one column.
#[inline(always)]
pub(super) fn center_column(src: &[u8], at: usize, stride: usize) -> u8x16 {
    let first = sums_of_column(src, at - 2 * stride, stride);
    let last = sums_of_column(src, at + 3 * stride, stride);
    let mut sums = [0; 13];
    sums[..8].copy_from_slice(first.as_array_ref());
    sums[5..].copy_from_slice(last.as_array_ref());
    let from = |start: usize| i16x8::from(<[i16; 8]>::try_from(&sums[start..start + 8]).expect("eight values"));
    let sums = filter_sums([first, from(1), from(2), from(3), from(4), last]);
    narrow(sums, sums)
}

/// Filters sums that have a scale of 32, and removes the total scale of 1024.
#[inline(always)]
fn filter_sums([a, b, c, d, e, f]: [i16x8; 6]) -> i16x8 {
    let (a, b, c) = (a + f, b + e, c + d);
    // This is `(a - 5 b + 20 c + 512) >> 10`: each shift drops the bits that the next ones would drop. The addition only
    // saturates when the result is far below or above that of samples.
    let quarter: i16x8 = (a - b) >> 2;
    let sum: i16x8 = (quarter - b).saturating_add(c) >> 2;
    (sum + c + i16x8::splat(32)) >> 6
}

/// A filter that gives a block: the arguments are those of [`filter_across`].
macro_rules! filter {
    ($(#[$documentation:meta])* $name:ident, $direction:ident, $rows:ident $(, $column:ident)?) => {
        $(#[$documentation])*
        pub fn $name(
            src: &[u8],
            at: usize,
            stride: usize,
            dst: &mut [u8],
            dst_stride: usize,
            [width, height]: [usize; 2],
        ) {
            if let Some(avx2) = Avx2::detect() {
                let work = HalfSamples {
                    direction: Direction::$direction,
                    src,
                    at,
                    stride,
                    out: dst,
                    out_stride: dst_stride,
                    size: [width, height],
                };
                if work.is_possible() {
                    avx2.run(work);
                    return;
                }
            }
            let mut start = 0;
            while start + 16 <= width {
                put::<Two8>($rows::<Two8>(src, at + start, stride, height), &mut dst[start..], dst_stride);
                start += 16;
            }
            $(if width - start == 1 && height % 8 == 0 {
                // A whole strip for the last column would be slow.
                for y in (0..height).step_by(8) {
                    let samples = $column(src, at + start + y * stride, stride).to_array();
                    for (i, &sample) in samples[..8].iter().enumerate() {
                        dst[start + (y + i) * dst_stride] = sample;
                    }
                }
                return;
            })?
            while start < width {
                // The last strip can overlap the previous one.
                let first = start.min(width - 8);
                put::<UpTo8<8>>($rows::<UpTo8<8>>(src, at + first, stride, height), &mut dst[first..], dst_stride);
                start += 8;
            }
        }
    };
}

filter! {
    /// Half samples between the columns: each is at the right of the sample at the same place.
    ///
    /// The block has at least 8 columns. This can also change the columns after it, up to the 16th one. See [`predict_luma`] for the samples that must be around it.
    filter_across, Across, across_rows, across_column
}

filter! {
    /// Half samples between the rows: each is below the sample at the same place. See [`filter_across`].
    filter_down, Down, down_rows
}

filter! {
    /// Half samples between both the columns and the rows. See [`filter_across`].
    filter_center, Center, center_rows, center_column
}

/// Predicts a chroma block of 2, 4 or 8 columns.
///
/// The block is at `at` in `src`, plus `fraction` (horizontal, then vertical) eighths of a sample. `src` must have one
/// more row and column after it, and a whole stride from the start of the last row.
#[inline]
pub fn predict_chroma(
    src: &[u8],
    at: usize,
    stride: usize,
    dst: &mut [u8],
    dst_stride: usize,
    fraction: [u8; 2],
    [width, height]: [usize; 2],
) {
    let src = &src[at..];
    if fraction == [0, 0] {
        copy(src, stride, dst, dst_stride, [width, height]);
        return;
    }
    if let Some(avx2) = Avx2::detect().filter(|_| width >= 4 && height % 2 == 0 && stride >= MIN_STRIDE) {
        let source = Source {
            samples: src,
            stride,
            height,
        };
        if width == 8 {
            with_avx2::predict_chroma::<8>(avx2, source, dst, dst_stride, fraction);
        } else {
            with_avx2::predict_chroma::<4>(avx2, source, dst, dst_stride, fraction);
        }
        return;
    }
    match width {
        8 => predict_chroma_between::<8>(src, stride, dst, dst_stride, fraction, height),
        4 => predict_chroma_between::<4>(src, stride, dst, dst_stride, fraction, height),
        _ => predict_chroma_between::<2>(src, stride, dst, dst_stride, fraction, height),
    }
}

fn predict_chroma_between<const W: usize>(
    src: &[u8],
    stride: usize,
    dst: &mut [u8],
    dst_stride: usize,
    [x, y]: [u8; 2],
    height: usize,
) {
    let weights = |fraction: u8| [i16x8::splat(8 - i16::from(fraction)), i16x8::splat(fraction.into())];
    let ([left, right], [above, below]) = (weights(x), weights(y));
    let across = |row: &[u8]| {
        let row = &row[..=W];
        widen_first(load::<W>(row)) * left + widen_first(load::<W>(&row[1..])) * right
    };
    let mut last = across(src);
    for (row, out) in rows(src, stride, stride, height).zip(dst.chunks_mut(dst_stride)) {
        let next = across(row);
        let samples = (last * above + next * below + i16x8::splat(32)) >> 6;
        store::<W>(narrow(samples, samples), out);
        last = next;
    }
}

/// Copies a block of 2, 4, 8 or 16 columns.
#[inline]
pub fn copy(src: &[u8], stride: usize, dst: &mut [u8], dst_stride: usize, [width, height]: [usize; 2]) {
    by_width!(width, copy_rows(src, stride, dst, dst_stride, height));
}

#[inline(always)]
fn copy_rows<const W: usize>(src: &[u8], stride: usize, dst: &mut [u8], dst_stride: usize, height: usize) {
    assert!(stride <= MAX_STRIDE && dst_stride <= MAX_STRIDE, "invalid stride");
    let mut row = 0;
    // Four rows at a time, whose bounds are checked once. Without a loop, the compiler sees that they are inside.
    while row + 4 <= height {
        let from = &src[row * stride..][..3 * stride + W];
        let to = &mut dst[row * dst_stride..][..3 * dst_stride + W];
        to[..W].copy_from_slice(&from[..W]);
        to[dst_stride..dst_stride + W].copy_from_slice(&from[stride..stride + W]);
        to[2 * dst_stride..2 * dst_stride + W].copy_from_slice(&from[2 * stride..2 * stride + W]);
        to[3 * dst_stride..3 * dst_stride + W].copy_from_slice(&from[3 * stride..3 * stride + W]);
        row += 4;
    }
    for row in row..height {
        dst[row * dst_stride..][..W].copy_from_slice(&src[row * stride..][..W]);
    }
}

/// Replaces a block of 2, 4, 8 or 16 columns by its average with another one, rounded up.
#[inline]
pub fn average_with(dst: &mut [u8], dst_stride: usize, other: &[u8], stride: usize, [width, height]: [usize; 2]) {
    by_width!(width, average_rows_with(dst, dst_stride, other, stride, height));
}

#[inline(always)]
fn average_rows_with<const W: usize>(dst: &mut [u8], dst_stride: usize, other: &[u8], stride: usize, height: usize) {
    for (row, out) in (0..height).zip(dst.chunks_mut(dst_stride)) {
        let average = average_up(load::<W>(out), load::<W>(&other[row * stride..]));
        store::<W>(average, out);
    }
}

/// Averages two blocks of 4, 8 or 16 columns, rounded up.
#[inline]
pub fn average(
    a: &[u8],
    a_stride: usize,
    b: &[u8],
    b_stride: usize,
    dst: &mut [u8],
    dst_stride: usize,
    [width, height]: [usize; 2],
) {
    by_width!(width, average_rows(a, a_stride, b, b_stride, dst, dst_stride, height));
}

#[inline(always)]
fn average_rows<const W: usize>(
    a: &[u8],
    a_stride: usize,
    b: &[u8],
    b_stride: usize,
    dst: &mut [u8],
    dst_stride: usize,
    height: usize,
) {
    for (row, out) in (0..height).zip(dst.chunks_mut(dst_stride)) {
        let average = average_up(load::<W>(&a[row * a_stride..]), load::<W>(&b[row * b_stride..]));
        store::<W>(average, out);
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_samples;
    use super::*;

    const STRIDE: usize = 32;
    const AT: usize = 3 * STRIDE + 5;

    fn six_taps_of(sample: impl Fn(usize) -> i32) -> i32 {
        sample(0) - 5 * sample(1) + 20 * sample(2) + 20 * sample(3) - 5 * sample(4) + sample(5)
    }

    fn round_sum(sum: i32, shift: u32) -> u8 {
        ((sum + (1 << (shift - 1))) >> shift).clamp(0, 255) as u8
    }

    fn sample_across(src: &[u8], at: usize) -> u8 {
        round_sum(six_taps_of(|i| src[at + i - 2].into()), 5)
    }

    fn sum_of_column(src: &[u8], at: usize, stride: usize) -> i32 {
        six_taps_of(|i| src[at + i * stride - 2 * stride].into())
    }

    fn sample_down(src: &[u8], at: usize, stride: usize) -> u8 {
        round_sum(sum_of_column(src, at, stride), 5)
    }

    fn sample_center(src: &[u8], at: usize, stride: usize) -> u8 {
        round_sum(six_taps_of(|i| sum_of_column(src, at + i - 2, stride)), 10)
    }

    /// The sample at a position in quarters, by the definition of clause 8.4.2.2.1.
    fn simple_luma(src: &[u8], at: usize, [x, y]: [u8; 2]) -> u8 {
        let average = |a: u8, b: u8| (u16::from(a) + u16::from(b)).div_ceil(2) as u8;
        let across = |at| sample_across(src, at);
        let down = |at| sample_down(src, at, STRIDE);
        let center = sample_center(src, at, STRIDE);
        match (x, y) {
            (0, 0) => src[at],
            (1, 0) => average(src[at], across(at)),
            (2, 0) => across(at),
            (3, 0) => average(across(at), src[at + 1]),
            (0, 1) => average(src[at], down(at)),
            (0, 2) => down(at),
            (0, 3) => average(down(at), src[at + STRIDE]),
            (1, 1) => average(across(at), down(at)),
            (3, 1) => average(across(at), down(at + 1)),
            (1, 3) => average(across(at + STRIDE), down(at)),
            (3, 3) => average(across(at + STRIDE), down(at + 1)),
            (2, 1) => average(across(at), center),
            (2, 3) => average(across(at + STRIDE), center),
            (1, 2) => average(down(at), center),
            (3, 2) => average(down(at + 1), center),
            _ => center,
        }
    }

    fn check(width: usize, height: usize, out: &[u8], out_stride: usize, expected: impl Fn(usize) -> u8, name: &str) {
        for (y, row) in out.chunks(out_stride).enumerate() {
            for (x, &sample) in row.iter().enumerate() {
                let expected = if x < width && y < height {
                    expected(AT + y * STRIDE + x)
                } else {
                    7
                };
                assert_eq!(sample, expected, "{name}, {width}x{height}, at {x}, {y}");
            }
        }
    }

    #[test]
    fn luma_matches_the_specification() {
        for samples in test_samples(STRIDE * 24) {
            for (width, height) in [(16, 16), (16, 8), (8, 16), (8, 8), (8, 4), (4, 8), (4, 4)] {
                for fraction in (0..16).map(|i| [i % 4, i / 4]) {
                    let mut out = vec![7; 20 * 17];
                    predict_luma(&samples, AT, STRIDE, &mut out, 20, fraction, [width, height]);
                    let expected = |at| simple_luma(&samples, at, fraction);
                    check(width, height, &out, 20, expected, &format!("{fraction:?}"));
                }
            }
        }
    }

    /// The sums between the two filters reach their limits when the columns and the rows alternate.
    #[test]
    fn center_does_not_overflow() {
        for pattern in 0..1u32 << 12 {
            let is_white = |i: usize| (pattern >> (i % STRIDE % 6) ^ pattern >> (6 + i / STRIDE % 6)) & 1 != 0;
            let samples: Vec<u8> = (0..STRIDE * 9).map(|i| if is_white(i) { 255 } else { 0 }).collect();
            let mut out = vec![7; 16];
            filter_center(&samples, AT, STRIDE, &mut out, 16, [16, 1]);
            check(16, 1, &out, 16, |at| sample_center(&samples, at, STRIDE), "center");
        }
    }

    #[test]
    fn half_samples_have_one_more_column() {
        type Filter = fn(&[u8], usize, usize, &mut [u8], usize, [usize; 2]);
        for samples in test_samples(STRIDE * 24) {
            for (width, height) in [(17, 16), (16, 17), (9, 8), (8, 9), (17, 17)] {
                let filters = [
                    (filter_across as Filter, [2, 0]),
                    (filter_down, [0, 2]),
                    (filter_center, [2, 2]),
                ];
                for (filter, fraction) in filters {
                    let mut out = vec![7; 20 * 18];
                    filter(&samples, AT, STRIDE, &mut out, 20, [width, height]);
                    // These columns can change.
                    out.chunks_mut(20).for_each(|row| row[width.min(16)..16].fill(7));
                    let expected = |at| simple_luma(&samples, at, fraction);
                    check(width, height, &out, 20, expected, &format!("{fraction:?}"));
                }
            }
        }
    }

    #[test]
    fn chroma_matches_the_specification() {
        for samples in test_samples(STRIDE * 24) {
            for (width, height) in [(8, 8), (8, 4), (4, 8), (4, 4), (4, 2), (2, 4), (2, 2)] {
                for [x, y] in (0..64).map(|i| [i % 8, i / 8]) {
                    let mut out = vec![7; 10 * 9];
                    predict_chroma(&samples, AT, STRIDE, &mut out, 10, [x, y], [width, height]);
                    let expected = |at: usize| {
                        let row = |at: usize| {
                            (8 - u32::from(x)) * u32::from(samples[at]) + u32::from(x) * u32::from(samples[at + 1])
                        };
                        (((8 - u32::from(y)) * row(at) + u32::from(y) * row(at + STRIDE) + 32) >> 6) as u8
                    };
                    check(width, height, &out, 10, expected, &format!("{x}, {y}"));
                }
            }
        }
    }

    #[test]
    fn averages_are_rounded_up() {
        for samples in test_samples(STRIDE * 24) {
            let other = &samples[100..];
            let expected = |at: usize| (u16::from(samples[at]) + u16::from(samples[at + 100])).div_ceil(2) as u8;
            for (width, height) in [(16, 16), (8, 8), (4, 4)] {
                let mut out = vec![7; 20 * 17];
                average(
                    &samples[AT..],
                    STRIDE,
                    &other[AT..],
                    STRIDE,
                    &mut out,
                    20,
                    [width, height],
                );
                check(width, height, &out, 20, expected, "average");

                let mut out = vec![7; 20 * 17];
                copy(&samples[AT..], STRIDE, &mut out, 20, [width, height]);
                check(width, height, &out, 20, |at| samples[at], "copy");
                average_with(&mut out, 20, &other[AT..], STRIDE, [width, height]);
                check(width, height, &out, 20, expected, "average_with");
            }
        }
    }
}
