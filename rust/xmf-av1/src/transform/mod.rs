//! Inverse transforms: section 7.13 of the specification.

pub mod forward;
mod lanes;
mod one_dimension;
#[cfg(test)]
mod reference;

use lanes::{Lanes, Range};
use wide::i16x8;

use crate::sample::Sample;
use crate::types::{Tx1d, TxSize, TxType};

/// The longest side of the blocks of coefficients.
pub const MAX_CODED_SIDE: usize = 32;
const MAX_SIDE: usize = 64;
const LANES: usize = 8;

/// Coefficients of a block, and how to turn them into a residual.
#[derive(Debug, Clone, Copy)]
pub struct InverseTransform<'a> {
    /// `Dequant`, one column after the other. Only the first 32 rows and columns can have coefficients, so there are
    /// `1 << coded_height_log2()` coefficients in each column.
    pub coefs: &'a [i32],
    pub size: TxSize,
    pub kind: TxType,
    pub is_lossless: bool,
    /// The rows from this one only have zeros. It is at least 1.
    pub rows: usize,
}

impl InverseTransform<'_> {
    /// Whether this is a DCT with the first coefficient alone.
    fn has_only_dc(&self) -> bool {
        let column = 1 << self.size.coded_height_log2();
        self.rows == 1
            && self.kind == TxType::DctDct
            && self.coefs.iter().step_by(column).skip(1).all(|coef| *coef == 0)
    }
}

/// `Transform_Row_Shift`, by the logarithms of the sides from 0 for 4 samples.
const fn row_shift(size: TxSize) -> u32 {
    let (width, height) = (size.width_log2(), size.height_log2());
    match (width + height, width.abs_diff(height)) {
        (4 | 5, _) => 0,
        (6 | 7, _) | (9 | 11, 1) => 1,
        _ => 2,
    }
}

/// Inverse transforms the coefficients, and adds the result to the samples of `out`.
pub(crate) fn add_inverse_transform<L: Lanes, S: Sample>(
    transform: &InverseTransform<'_>,
    bit_depth: u8,
    out: &mut [S],
    stride: usize,
) {
    if transform.is_lossless {
        add_walsh_hadamard(transform.coefs, bit_depth, out, stride);
        return;
    }
    if transform.has_only_dc() {
        add_dc::<L, S>(transform, bit_depth, out, stride);
        return;
    }
    // Most transforms are small, and should not have to clear the memory of the largest one.
    match transform.size.width().max(transform.size.height()) {
        4 | 8 => add_with_side::<L, S, 8, 1>(transform, bit_depth, out, stride),
        16 => add_with_side::<L, S, 16, 2>(transform, bit_depth, out, stride),
        _ => add_with_side::<L, S, MAX_SIDE, { MAX_SIDE / LANES }>(transform, bit_depth, out, stride),
    }
}

/// Does the same as [`add_with_side`] when all samples have the same residual.
fn add_dc<L: Lanes, S: Sample>(transform: &InverseTransform<'_>, bit_depth: u8, out: &mut [S], stride: usize) {
    /// The cosine of 45 degrees.
    const COS: i32 = 2896;

    let size = transform.size;
    let (row_range, column_range) = ranges(bit_depth);
    let mut line = L::from_array([transform.coefs[0]; LANES]);
    if is_two_to_one(size) {
        line = line.scale(COS, 0, row_range);
    }
    let line = line.scale(COS, 0, row_range).round_shift(row_shift(size), column_range);
    let residual = line.scale(COS, 0, column_range).round_shift(4, column_range).to_words();
    for samples in out.chunks_mut(stride).take(size.height()) {
        if size.width() == 4 {
            add::<S, 4>(residual, bit_depth, samples);
        } else {
            for samples in samples[..size.width()].chunks_exact_mut(LANES) {
                add::<S, LANES>(residual, bit_depth, samples);
            }
        }
    }
}

/// Adds a residual to the first `N` samples, up to eight.
#[inline(always)]
fn add<S: Sample, const N: usize>(residual: i16x8, bit_depth: u8, samples: &mut [S]) {
    S::store_clipped::<N>(S::load(samples).saturating_add(residual), bit_depth, samples);
}

/// Ranges of the values in the transforms of the rows and of the columns.
fn ranges(bit_depth: u8) -> (Range, Range) {
    let bits = u32::from(bit_depth);
    (Range::new(bits + 8), Range::new((bits + 6).max(16)))
}

fn is_two_to_one(size: TxSize) -> bool {
    size.width_log2().abs_diff(size.height_log2()) == 1
}

/// `SIDE` is at least 8 and the largest side of the transform, and `GROUPS` is an eighth of this.
fn add_with_side<L: Lanes, S: Sample, const SIDE: usize, const GROUPS: usize>(
    transform: &InverseTransform<'_>,
    bit_depth: u8,
    out: &mut [S],
    stride: usize,
) {
    let size = transform.size;
    let (width, height) = (size.width(), size.height());
    let coded_height = 1 << size.coded_height_log2();
    let coded_width = 1 << size.coded_width_log2();
    let (row_range, column_range) = ranges(bit_depth);
    let (vertical, horizontal) = transform.kind.parts();
    let is_two_to_one = is_two_to_one(size);

    // The residual after the first pass: eight columns together, with one vector for each of their rows.
    let mut residual = [[L::ZERO; SIDE]; GROUPS];
    for first_row in (0..transform.rows.min(coded_height)).step_by(LANES) {
        let mut lines = [L::ZERO; SIDE];
        for (column, line) in lines[..coded_width].iter_mut().enumerate() {
            let coefs = &transform.coefs[column * coded_height + first_row..];
            let mut values = [0; LANES];
            let count = LANES.min(coded_height);
            values[..count].copy_from_slice(&coefs[..count]);
            *line = L::from_array(values);
            if is_two_to_one {
                *line = line.scale(2896, 0, row_range);
            }
        }
        inverse(horizontal, &mut lines, width, row_range, row_shift(size), column_range);
        for (first_column, residual) in (0..width).step_by(LANES).zip(&mut residual) {
            let mut block = [L::ZERO; LANES];
            block.copy_from_slice(&lines[first_column..first_column + LANES]);
            residual[first_row..first_row + LANES].copy_from_slice(&L::transpose(block));
        }
    }

    for (first_column, lines) in (0..width).step_by(LANES).zip(&mut residual) {
        inverse(vertical, lines, height, column_range, 4, column_range);
        for (row, line) in lines[..height].iter().enumerate() {
            let start = row * stride + first_column;
            let samples = &mut out[start..];
            if width == 4 {
                add::<S, 4>(line.to_words(), bit_depth, samples);
            } else {
                add::<S, LANES>(line.to_words(), bit_depth, samples);
            }
        }
    }
}

/// Inverse transforms the first `length` vectors, then divides the results by `1 << shift` and limits them.
#[inline(always)]
fn inverse<L: Lanes>(kind: Tx1d, lines: &mut [L], length: usize, range: Range, shift: u32, out_range: Range) {
    #[inline(always)]
    fn apply<L: Lanes, const N: usize>(lines: &mut [L], transform: impl Fn(&[L; N]) -> [L; N]) {
        let lines: &mut [L; N] = (&mut lines[..N]).try_into().expect("there are enough lines");
        *lines = transform(lines);
    }

    match (kind, length) {
        (Tx1d::Identity, _) => {
            // The square root of 2, once for each time that the length doubles.
            let factor = match length {
                4 => 5793,
                8 => 2 << 12,
                16 => 11586,
                _ => 4 << 12,
            };
            for line in &mut lines[..length] {
                *line = line.scale(factor, shift, out_range);
            }
            return;
        }
        (Tx1d::Dct, 4) => apply::<L, 4>(lines, |t| one_dimension::dct(t, range)),
        (Tx1d::Dct, 8) => apply::<L, 8>(lines, |t| one_dimension::dct(t, range)),
        (Tx1d::Dct, 16) => apply::<L, 16>(lines, |t| one_dimension::dct(t, range)),
        (Tx1d::Dct, 32) => apply::<L, 32>(lines, |t| one_dimension::dct(t, range)),
        (Tx1d::Dct, _) => apply::<L, 64>(lines, |t| one_dimension::dct(t, range)),
        (_, 4) => apply::<L, 4>(lines, one_dimension::adst4),
        (_, 8) => apply::<L, 8>(lines, |t| one_dimension::adst8(t, range)),
        (_, _) => apply::<L, 16>(lines, |t| one_dimension::adst16(t, range)),
    }
    for line in &mut lines[..length] {
        *line = line.round_shift(shift, out_range);
    }
    if kind == Tx1d::FlipAdst {
        lines[..length].reverse();
    }
}

/// Inverse Walsh-Hadamard transform of a lossless block of 4x4.
fn add_walsh_hadamard<S: Sample>(coefs: &[i32], bit_depth: u8, out: &mut [S], stride: usize) {
    fn inverse(values: [i32; 4], shift: u32) -> [i32; 4] {
        let [a, c, d, b] = values.map(|value| value >> shift);
        let a = a + c;
        let d = d - b;
        let e = (a - d) >> 1;
        let b = e - b;
        let c = e - c;
        [a - b, b, c, d + c]
    }

    let rows: [[i32; 4]; 4] =
        std::array::from_fn(|row| inverse(std::array::from_fn(|column| coefs[column * 4 + row]), 2));
    for column in 0..4 {
        let residual = inverse(rows.map(|row| row[column]), 0);
        for (row, residual) in residual.into_iter().enumerate() {
            let sample = &mut out[row * stride + column];
            *sample = S::clip((*sample).into() + residual, bit_depth);
        }
    }
}
