//! Forward transforms, for the encoder.
//!
//! The specification only has the inverse ones. These steps change nothing but the scale when they are applied in the
//! other direction: a rotation by the opposite angle, and the same sums and differences. So a forward transform is the
//! inverse one from its last step to its first. All values fit in 16 bits when the samples have 8 bits.

use wide::i16x8;

use super::lanes::{Lanes, Range};
use super::one_dimension::{cos128, pairs, reverse_bits, sin128};
use super::{LANES, MAX_CODED_SIDE, MAX_SIDE};
use crate::types::{Tx1d, TxSize, TxType};

/// Coefficients of the largest transform. The others are always zeros.
pub const MAX_COEFS: usize = MAX_CODED_SIDE * MAX_CODED_SIDE;

/// Vectors of 16 bits limit the values by themselves.
fn no_range() -> Range {
    Range::new(16)
}

/// Shift to the left of the residual, then to the right after the columns.
const fn shifts(size: TxSize) -> (u32, u32) {
    let (width, height) = (size.width_log2(), size.height_log2());
    match (width, height) {
        (6, 5 | 6) | (5, 6) => (0, 4),
        (6, _) | (_, 6) => (0, 2),
        _ => match width + height {
            4 => (2, 0),
            5 | 6 => (2, 1),
            7 | 8 => (2, 2),
            _ => (2, 4),
        },
    }
}

/// Transforms a residual of 8-bit samples into coefficients, stored as [`InverseTransform`](super::InverseTransform)
/// reads them.
///
/// `coefs` has only the coefficients that can be coded: `1 << coded_height_log2()` in each column.
pub fn forward_transform(residual: &[i16], stride: usize, size: TxSize, kind: TxType, coefs: &mut [i16]) {
    let (width, height) = (size.width(), size.height());
    let (coded_width, coded_height) = (1 << size.coded_width_log2(), 1 << size.coded_height_log2());
    let (vertical, horizontal) = kind.parts();
    let (up, down) = shifts(size);
    let is_two_to_one = size.width_log2().abs_diff(size.height_log2()) == 1;

    // Values after the first pass: eight rows together, with one vector for each of their columns.
    let mut rows = [[i16x8::ZERO; MAX_SIDE]; MAX_CODED_SIDE / LANES];
    for first_column in (0..width).step_by(LANES) {
        let mut lines = [i16x8::ZERO; MAX_SIDE];
        for (line, row) in lines[..height].iter_mut().zip(residual.chunks(stride)) {
            *line = load(&row[first_column..width]) << up;
        }
        forward(vertical, &mut lines, height);
        for (lines, rows) in lines[..coded_height].chunks(LANES).zip(&mut rows) {
            let mut block = [i16x8::ZERO; LANES];
            for (out, line) in block.iter_mut().zip(lines) {
                *out = if is_two_to_one {
                    line.round_shift(down, no_range()).scale(5793, 0, no_range())
                } else {
                    line.round_shift(down, no_range())
                };
            }
            rows[first_column..first_column + LANES].copy_from_slice(&i16x8::transpose(block));
        }
    }

    for (first_row, lines) in (0..coded_height).step_by(LANES).zip(&mut rows) {
        forward(horizontal, lines, width);
        let count = LANES.min(coded_height);
        for (coefs, line) in coefs.chunks_exact_mut(coded_height).zip(&lines[..coded_width]) {
            coefs[first_row..first_row + count].copy_from_slice(&line.to_array()[..count]);
        }
    }
}

/// Reads up to 8 values.
#[inline(always)]
fn load(values: &[i16]) -> i16x8 {
    if let Some(values) = values.first_chunk() {
        i16x8::new(*values)
    } else {
        let mut lanes = [0; LANES];
        lanes[..values.len()].copy_from_slice(values);
        i16x8::new(lanes)
    }
}

/// Transforms the first `length` vectors.
#[inline(always)]
fn forward(kind: Tx1d, lines: &mut [i16x8; MAX_SIDE], length: usize) {
    #[inline(always)]
    fn apply<const N: usize>(lines: &mut [i16x8; MAX_SIDE], transform: impl Fn(&[i16x8; N]) -> [i16x8; N]) {
        let lines: &mut [i16x8; N] = (&mut lines[..N]).try_into().expect("there are enough lines");
        *lines = transform(lines);
    }

    if kind == Tx1d::FlipAdst {
        lines[..length].reverse();
    }
    match (kind, length) {
        (Tx1d::Identity, _) => {
            // The square root of 2, once for each time that the length doubles.
            for line in &mut lines[..length] {
                *line = match length {
                    4 => line.scale(5793, 0, no_range()),
                    8 => *line << 1,
                    16 => line.scale(11586, 0, no_range()),
                    _ => *line << 2,
                };
            }
        }
        (Tx1d::Dct, 4) => apply::<4>(lines, dct),
        (Tx1d::Dct, 8) => apply::<8>(lines, dct),
        (Tx1d::Dct, 16) => apply::<16>(lines, dct),
        (Tx1d::Dct, 32) => apply::<32>(lines, dct),
        (Tx1d::Dct, _) => apply::<64>(lines, dct),
        (_, 4) => apply::<4>(lines, adst4),
        (_, 8) => apply::<8>(lines, adst8),
        (_, _) => apply::<16>(lines, adst16),
    }
}

/// Undoes `one_dimension::rotate`.
#[inline(always)]
fn rotate<L: Lanes>(t: &mut [L], a: usize, b: usize, angle: usize) {
    [t[a], t[b]] = L::rotate(t[a], t[b], cos128(angle), -sin128(angle));
}

/// Undoes `one_dimension::rotate_and_swap`.
#[inline(always)]
fn swap_and_rotate<L: Lanes>(t: &mut [L], a: usize, b: usize, angle: usize) {
    [t[a], t[b]] = L::rotate(t[b], t[a], cos128(angle), -sin128(angle));
}

/// The sum in `a`, and the difference in `b`, or the other way when `is_swapped`.
#[inline(always)]
fn add<L: Lanes>(t: &mut [L], a: usize, b: usize, is_swapped: bool) {
    let (a, b) = if is_swapped { (b, a) } else { (a, b) };
    [t[a], t[b]] = t[a].sum_and_difference(t[b], no_range());
}

/// Cosine transform.
#[inline(always)]
fn dct<L: Lanes, const N: usize>(input: &[L; N]) -> [L; N] {
    let t = &mut input.clone();
    if N == 64 {
        (0..32).for_each(|i| add(t, i, 63 - i, false));
        (0..8).for_each(|i| swap_and_rotate(t, 55 - i, 40 + i, 32));
    }
    if N >= 32 {
        (0..16).for_each(|i| add(t, i, 31 - i, false));
    }
    if N == 64 {
        for i in 0..8 {
            add(t, 32 + i, 47 - i, false);
            add(t, 48 + i, 63 - i, true);
        }
    }
    if N >= 32 {
        (0..4).for_each(|i| swap_and_rotate(t, 27 - i, 20 + i, 32));
    }
    if N >= 16 {
        (0..8).for_each(|i| add(t, i, 15 - i, false));
    }
    if N == 64 {
        (0..8).for_each(|i| swap_and_rotate(t, 59 - i, 36 + i, if i < 4 { 48 } else { 112 }));
    }
    if N >= 32 {
        pairs::<2, 4>().for_each(|(i, j)| add(t, 16 + i * 8 + j, 23 + i * 8 - j, i == 1));
    }
    if N >= 16 {
        (0..2).for_each(|i| swap_and_rotate(t, 13 - i, 10 + i, 32));
    }
    if N >= 8 {
        (0..4).for_each(|i| add(t, i, 7 - i, false));
    }
    if N == 64 {
        pairs::<4, 4>().for_each(|(i, j)| add(t, 32 + 8 * i + j, 39 + 8 * i - j, i % 2 == 1));
    }
    if N >= 32 {
        (0..4).for_each(|i| swap_and_rotate(t, 29 - i, 18 + i, 48 + (i >> 1) * 64));
    }
    if N >= 16 {
        pairs::<2, 2>().for_each(|(i, j)| add(t, 8 + 4 * i + j, 11 + 4 * i - j, i == 1));
    }
    if N >= 8 {
        swap_and_rotate(t, 6, 5, 32);
    }
    (0..2).for_each(|i| add(t, i, 3 - i, false));
    if N == 64 {
        for (i, j) in pairs::<2, 4>() {
            swap_and_rotate(t, 61 - i * 8 - j, 34 + i * 8 + j, 56 - i * 32 + (j >> 1) * 64);
        }
    }
    if N >= 32 {
        pairs::<4, 2>().for_each(|(i, j)| add(t, 16 + 4 * i + j, 19 + 4 * i - j, i % 2 == 1));
    }
    if N >= 16 {
        (0..2).for_each(|i| swap_and_rotate(t, 14 - i, 9 + i, 48 + 64 * i));
    }
    if N >= 8 {
        (0..2).for_each(|i| add(t, 4 + 2 * i, 5 + 2 * i, i == 1));
    }
    rotate(t, 2, 3, 48);
    swap_and_rotate(t, 0, 1, 32);
    if N == 64 {
        pairs::<8, 2>().for_each(|(i, j)| add(t, 32 + i * 4 + j, 35 + i * 4 - j, i % 2 == 1));
    }
    if N >= 32 {
        for (i, j) in pairs::<2, 2>() {
            swap_and_rotate(t, 30 - 4 * i - j, 17 + 4 * i + j, 24 + 64 * j + 32 * (1 - i));
        }
    }
    if N >= 16 {
        (0..4).for_each(|i| add(t, 8 + 2 * i, 9 + 2 * i, i % 2 == 1));
    }
    if N >= 8 {
        (0..2).for_each(|i| rotate(t, 4 + i, 7 - i, 56 - 32 * i));
    }
    if N == 64 {
        for (i, j) in pairs::<4, 2>() {
            swap_and_rotate(t, 62 - i * 4 - j, 33 + i * 4 + j, 60 - 16 * reverse_bits(2, i) + 64 * j);
        }
    }
    if N >= 32 {
        (0..8).for_each(|i| add(t, 16 + 2 * i, 17 + 2 * i, i % 2 == 1));
    }
    if N >= 16 {
        (0..4).for_each(|i| rotate(t, 8 + i, 15 - i, 12 + 16 * reverse_bits(2, 3 - i)));
    }
    if N == 64 {
        (0..16).for_each(|i| add(t, 32 + i * 2, 33 + i * 2, i % 2 == 1));
    }
    if N >= 32 {
        (0..8).for_each(|i| rotate(t, 16 + i, 31 - i, 6 + 8 * reverse_bits(3, 7 - i)));
    }
    if N == 64 {
        (0..16).for_each(|i| rotate(t, 32 + i, 63 - i, 63 - 4 * reverse_bits(4, i)));
    }
    let mut out = *t;
    for (index, value) in t.iter().enumerate() {
        out[reverse_bits(N.ilog2(), index)] = *value;
    }
    out
}

/// Sine transform with 4 values.
#[inline(always)]
fn adst4<L: Lanes>(t: &[L; 4]) -> [L; 4] {
    /// `4096 * sin(i * PI / 9) * sqrt(8) / 3`, from 1.
    const SIN: [i32; 4] = [1321, 2482, 3344, 3803];
    [
        L::combine(*t, [SIN[0], SIN[1], SIN[2], SIN[3]]),
        L::combine(*t, [SIN[2], SIN[2], 0, -SIN[2]]),
        L::combine(*t, [SIN[3], -SIN[0], -SIN[2], SIN[1]]),
        L::combine(*t, [SIN[1], -SIN[3], SIN[2], -SIN[0]]),
    ]
}

/// Sine transform with 8 values.
#[inline(always)]
fn adst8<L: Lanes>(input: &[L; 8]) -> [L; 8] {
    let t = &mut adst_input(input);
    (0..2).for_each(|i| swap_and_rotate(t, 2 + 4 * i, 3 + 4 * i, 32));
    pairs::<2, 2>().for_each(|(i, j)| add(t, 4 * j + i, 2 + 4 * j + i, false));
    (0..2).for_each(|i| swap_and_rotate(t, 4 + 3 * i, 5 + i, 48 - 32 * i));
    (0..4).for_each(|i| add(t, i, 4 + i, false));
    (0..4).for_each(|i| swap_and_rotate(t, 2 * i, 2 * i + 1, 60 - 16 * i));
    adst_output(t)
}

/// Sine transform with 16 values.
#[inline(always)]
fn adst16<L: Lanes>(input: &[L; 16]) -> [L; 16] {
    let t = &mut adst_input(input);
    (0..4).for_each(|i| swap_and_rotate(t, 2 + 4 * i, 3 + 4 * i, 32));
    pairs::<2, 4>().for_each(|(i, j)| add(t, 4 * j + i, 2 + 4 * j + i, false));
    pairs::<2, 2>().for_each(|(i, j)| swap_and_rotate(t, 4 + 8 * j + 3 * i, 5 + 8 * j + i, 48 - 32 * i));
    pairs::<4, 2>().for_each(|(i, j)| add(t, 8 * j + i, 4 + 8 * j + i, false));
    for i in 0..2 {
        swap_and_rotate(t, 8 + 2 * i, 9 + 2 * i, 56 - 32 * i);
        swap_and_rotate(t, 13 + 2 * i, 12 + 2 * i, 8 + 32 * i);
    }
    (0..8).for_each(|i| add(t, i, 8 + i, false));
    (0..8).for_each(|i| swap_and_rotate(t, 2 * i, 2 * i + 1, 62 - 8 * i));
    adst_output(t)
}

/// Undoes the order and the signs of the output of the inverse transform.
#[inline(always)]
fn adst_input<L: Lanes, const N: usize>(input: &[L; N]) -> [L; N] {
    let mut t = *input;
    for (index, value) in input.iter().enumerate() {
        let gray = index ^ (index >> 1);
        t[reverse_bits(N.ilog2(), gray)] = if index % 2 == 1 { value.negate() } else { *value };
    }
    t
}

/// Undoes the order of the input of the inverse transform.
#[inline(always)]
fn adst_output<L: Lanes, const N: usize>(t: &[L; N]) -> [L; N] {
    let mut out = *t;
    for (index, value) in t.iter().enumerate() {
        out[if index % 2 == 1 { index - 1 } else { N - 1 - index }] = *value;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::super::{add_inverse_transform, InverseTransform};
    use super::*;

    /// Whether a stream can have this type with this size.
    fn is_allowed(size: TxSize, kind: TxType) -> bool {
        match size.width().max(size.height()) {
            64 => kind == TxType::DctDct,
            32 => matches!(kind, TxType::DctDct | TxType::Identity),
            _ => true,
        }
    }

    /// Transforms a residual in both directions, and returns the largest difference and the mean of their squares.
    fn error(size: TxSize, kind: TxType, residual: &[i16]) -> (i32, f64) {
        let (width, height) = (size.width(), size.height());
        let mut coefs = [0; MAX_COEFS];
        forward_transform(residual, width, size, kind, &mut coefs);
        let coefs = coefs.map(i32::from);
        let transform = InverseTransform {
            coefs: &coefs,
            size,
            kind,
            is_lossless: false,
            rows: 32,
        };
        let mut out = vec![2000u16; width * height];
        add_inverse_transform::<i16x8, _>(&transform, 12, &mut out, width);
        let errors = out
            .iter()
            .zip(residual)
            .map(|(out, expected)| i32::from(*out) - 2000 - i32::from(*expected));
        let largest = errors.clone().map(i32::abs).max().unwrap();
        let sum: i32 = errors.map(|error| error * error).sum();
        (largest, f64::from(sum) / (width * height) as f64)
    }

    #[test]
    fn inverse_transforms_give_the_residual_back() {
        let mut number = 0x1234_5678u32;
        let mut next = || {
            number ^= number << 13;
            number ^= number >> 17;
            number ^= number << 5;
            number >> 8
        };
        for &size in TxSize::ALL {
            let (width, height) = (size.width(), size.height());
            for &kind in TxType::ALL.iter().filter(|kind| is_allowed(size, **kind)) {
                for step in 0..8 {
                    let mut residual = vec![0; width * height];
                    if width == 64 || height == 64 {
                        // High frequencies are lost, so the residual is smooth: a few products of cosines.
                        let (x, y) = (next() % 8, next() % 8);
                        for (index, value) in residual.iter_mut().enumerate() {
                            let angle = |position: usize, frequency: u32, side: usize| {
                                (position as f64 + 0.5) * f64::from(frequency) * std::f64::consts::PI / side as f64
                            };
                            let (row, column) = (index / width, index % width);
                            *value = (255.0 * angle(column, x, width).cos() * angle(row, y, height).cos()) as i16;
                        }
                    } else {
                        let limit = 1 << step;
                        for value in &mut residual {
                            *value = (next() % (2 * limit)) as i16 - limit as i16;
                        }
                    }
                    let (largest, mean) = error(size, kind, &residual);
                    assert!(largest <= 4 && mean < 1.0, "{size:?} {kind:?} {step}: {largest} {mean}");
                }
            }
        }
    }

    #[test]
    fn largest_residuals_do_not_overflow() {
        for &size in TxSize::ALL {
            for &kind in TxType::ALL.iter().filter(|kind| is_allowed(size, **kind)) {
                for value in [255, -255] {
                    let count = size.width() * size.height();
                    let flat = vec![value; count];
                    let (largest, _) = error(size, kind, &flat);
                    assert!(largest <= 4, "{size:?} {kind:?} {value}: {largest}");
                    if size.width() < 64 && size.height() < 64 {
                        let half = |index: usize| index % size.width() < size.width() / 2;
                        let edge: Vec<i16> = (0..count)
                            .map(|index| if half(index) { value } else { -value })
                            .collect();
                        let (largest, _) = error(size, kind, &edge);
                        assert!(largest <= 4, "{size:?} {kind:?} {value}: {largest}");
                    }
                }
            }
        }
    }
}
