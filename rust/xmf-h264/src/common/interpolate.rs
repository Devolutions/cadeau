//! Samples between those of a reference picture, and averages of two predictions.
//!
//! The blocks are up to 16 samples wide. The filters of the encoder also work on one more column, for its planes of half
//! samples.

use wide::i16x8;

use super::lanes::{average_up, load, narrow, store, widen_first, widen_last};
use wide::u8x16;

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
/// more samples before it and three after it, in both directions.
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
    match width {
        16 => predict_between::<16>(src, at, stride, dst, dst_stride, fraction, height),
        8 => predict_between::<8>(src, at, stride, dst, dst_stride, fraction, height),
        _ => predict_between::<4>(src, at, stride, dst, dst_stride, fraction, height),
    }
}

fn predict_between<const W: usize>(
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
    let full = |row: usize, start: usize| load::<W>(&src[start + row * stride..]);
    let across = |row: usize, start: usize| across_row::<W>(src, start + row * stride, stride);
    let down = |row: usize, start: usize| down_row::<W>(src, start + row * stride, stride);
    let center = |row: usize| center_row::<W>(src, at + row * stride, stride);
    macro_rules! rows {
        (|$row:ident| $samples:expr) => {
            for ($row, out) in (0..height).zip(dst.chunks_mut(dst_stride)) {
                store::<W>($samples, out);
            }
        };
    }
    match (x, y) {
        (2, 0) => rows!(|row| across(row, at)),
        (0, 2) => rows!(|row| down(row, at)),
        (2, 2) => rows!(|row| center(row)),
        (_, 0) => rows!(|row| average_up(full(row, next_column), across(row, at))),
        (0, _) => rows!(|row| average_up(full(row, next_row), down(row, at))),
        (2, _) => rows!(|row| average_up(across(row, next_row), center(row))),
        (_, 2) => rows!(|row| average_up(down(row, next_column), center(row))),
        _ => rows!(|row| average_up(across(row, next_row), down(row, next_column))),
    }
}

/// `a - 5 b + 20 c + 20 d - 5 e + f`
#[inline(always)]
fn six_taps([a, b, c, d, e, f]: [i16x8; 6]) -> i16x8 {
    let five_times = ((c + d) << 2) - (b + e);
    a + f + five_times + (five_times << 2)
}

/// Filters two halves of vectors, then removes the scale of 32.
#[inline(always)]
fn filter<const W: usize>(samples: [u8x16; 6]) -> u8x16 {
    let round = i16x8::splat(16);
    let first = (six_taps(samples.map(widen_first)) + round) >> 5;
    let last = if W > 8 {
        (six_taps(samples.map(widen_last)) + round) >> 5
    } else {
        first
    };
    narrow(first, last)
}

/// Half samples between those of a row.
#[inline(always)]
fn across_row<const W: usize>(src: &[u8], at: usize, _stride: usize) -> u8x16 {
    let row = &src[at - 2..][..W + 5];
    filter::<W>([
        load::<W>(row),
        load::<W>(&row[1..]),
        load::<W>(&row[2..]),
        load::<W>(&row[3..]),
        load::<W>(&row[4..]),
        load::<W>(&row[5..]),
    ])
}

/// The rows around those of half samples between two rows, each with `N` samples.
#[inline(always)]
fn rows_around<const N: usize>(src: &[u8], at: usize, stride: usize) -> [&[u8]; 6] {
    let src = &src[at - 2 * stride..][..5 * stride + N];
    [
        &src[..N],
        &src[stride..][..N],
        &src[2 * stride..][..N],
        &src[3 * stride..][..N],
        &src[4 * stride..][..N],
        &src[5 * stride..][..N],
    ]
}

/// Half samples between a row and the next one.
#[inline(always)]
fn down_row<const W: usize>(src: &[u8], at: usize, stride: usize) -> u8x16 {
    let [a, b, c, d, e, f] = if W == 16 {
        rows_around::<16>(src, at, stride)
    } else if W == 8 {
        rows_around::<8>(src, at, stride)
    } else {
        rows_around::<4>(src, at, stride)
    };
    filter::<W>([
        load::<W>(a),
        load::<W>(b),
        load::<W>(c),
        load::<W>(d),
        load::<W>(e),
        load::<W>(f),
    ])
}

/// Half samples in both directions.
#[inline(always)]
fn center_row<const W: usize>(src: &[u8], at: usize, stride: usize) -> u8x16 {
    let mut sums = [0; 24];
    if W == 16 {
        sum_down::<21>(src, at - 2, stride, &mut sums);
    } else if W == 8 {
        sum_down::<13>(src, at - 2, stride, &mut sums);
    } else {
        sum_down::<9>(src, at - 2, stride, &mut sums);
    }
    let first = filter_sums(&sums, 0);
    let last = if W > 8 { filter_sums(&sums, 8) } else { first };
    narrow(first, last)
}

/// Filters `N` columns down, and keeps the scale of 32.
#[inline(always)]
fn sum_down<const N: usize>(src: &[u8], at: usize, stride: usize, sums: &mut [i16; 24]) {
    let rows = rows_around::<N>(src, at, stride);
    let mut filter = |start: usize| {
        let [a, b, c, d, e, f] = rows.map(|row| widen_first(load::<8>(&row[start..])));
        sums[start..start + 8].copy_from_slice(six_taps([a, b, c, d, e, f]).as_array_ref());
    };
    filter(0);
    if N > 16 {
        filter(8);
    }
    filter(N - 8);
}

/// Filters across sums that have a scale of 32, and removes the total scale of 1024.
#[inline(always)]
fn filter_sums(sums: &[i16; 24], start: usize) -> i16x8 {
    let at = |i: usize| -> i16x8 {
        let lanes: [i16; 8] = sums[start + i..][..8].try_into().expect("the slice has this length");
        i16x8::new(lanes)
    };
    let (a, b, c) = (at(0) + at(5), at(1) + at(4), at(2) + at(3));
    // This is `(a - 5 b + 20 c + 512) >> 10`: each shift drops the bits that the next ones would drop. The addition only
    // saturates when the result is far below or above that of samples.
    let quarter: i16x8 = (a - b) >> 2;
    let sum: i16x8 = (quarter - b).saturating_add(c) >> 2;
    (sum + c + i16x8::splat(32)) >> 6
}

/// Calls a function for blocks of vectors and for the columns that are left.
macro_rules! filter_any_width {
    ($name:ident, $documentation:literal, $row:ident, $sample:ident) => {
        #[doc = $documentation]
        ///
        /// The block has 4, 8 or 16 columns, or one more. See [`predict_luma`] for the samples that must be around it.
        pub fn $name(
            src: &[u8],
            at: usize,
            stride: usize,
            dst: &mut [u8],
            dst_stride: usize,
            [width, height]: [usize; 2],
        ) {
            for (row, out) in (0..height).zip(dst.chunks_mut(dst_stride)) {
                let at = at + row * stride;
                match width & !1 {
                    16 => store::<16>($row::<16>(src, at, stride), out),
                    8 => store::<8>($row::<8>(src, at, stride), out),
                    _ => store::<4>($row::<4>(src, at, stride), out),
                }
                if width % 2 != 0 {
                    out[width - 1] = $sample(src, at + width - 1, stride);
                }
            }
        }
    };
}

filter_any_width!(
    filter_across,
    "Half samples between the columns: each is at the right of the sample at the same place.",
    across_row,
    sample_across
);
filter_any_width!(
    filter_down,
    "Half samples between the rows: each is below the sample at the same place.",
    down_row,
    sample_down
);
filter_any_width!(
    filter_center,
    "Half samples between both the columns and the rows.",
    center_row,
    sample_center
);

fn six_taps_of(sample: impl Fn(usize) -> i32) -> i32 {
    sample(0) - 5 * sample(1) + 20 * sample(2) + 20 * sample(3) - 5 * sample(4) + sample(5)
}

fn round_sum(sum: i32, shift: u32) -> u8 {
    ((sum + (1 << (shift - 1))) >> shift).clamp(0, 255) as u8
}

fn sample_across(src: &[u8], at: usize, _stride: usize) -> u8 {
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

/// Predicts a chroma block of 2, 4 or 8 columns.
///
/// The block is at `at` in `src`, plus `fraction` (horizontal, then vertical) eighths of a sample. `src` must have one
/// more row and column after it.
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
    let across = |row: usize| {
        let row = &src[row * stride..][..=W];
        widen_first(load::<W>(row)) * left + widen_first(load::<W>(&row[1..])) * right
    };
    let mut last = across(0);
    for (row, out) in (0..height).zip(dst.chunks_mut(dst_stride)) {
        let next = across(row + 1);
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
    for (row, out) in (0..height).zip(dst.chunks_mut(dst_stride)) {
        out[..W].copy_from_slice(&src[row * stride..][..W]);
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

    /// The sample at a position in quarters, by the definition of clause 8.4.2.2.1.
    fn simple_luma(src: &[u8], at: usize, [x, y]: [u8; 2]) -> u8 {
        let average = |a: u8, b: u8| ((u16::from(a) + u16::from(b) + 1) / 2) as u8;
        let across = |at| sample_across(src, at, STRIDE);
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
            for (width, height) in [(17, 16), (16, 17), (9, 8), (8, 9), (5, 4), (4, 5), (17, 17)] {
                let filters = [
                    (filter_across as Filter, [2, 0]),
                    (filter_down, [0, 2]),
                    (filter_center, [2, 2]),
                ];
                for (filter, fraction) in filters {
                    let mut out = vec![7; 20 * 18];
                    filter(&samples, AT, STRIDE, &mut out, 20, [width, height]);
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
            let expected = |at: usize| ((u16::from(samples[at]) + u16::from(samples[at + 100]) + 1) / 2) as u8;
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
