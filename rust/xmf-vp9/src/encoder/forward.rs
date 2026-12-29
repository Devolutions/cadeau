//! Forward transforms (`vpx_dsp/fwd_txfm.c`, `vp9_dct.c`).
//!
//! 16 bits are enough for each value. The residuals of 8-bit samples go from -255 to 255, and a value is the largest when
//! each of them has the sign of its weight. It is then at most 32,660, at any step of any transform.

use std::array;

use bytemuck::cast;
use wide::{i16x8, CmpGt, CmpLt};

use crate::codec::tables::{ADST_ADST, ADST_DCT, DCT_ADST, TX_16X16, TX_4X4, TX_8X8};
use crate::codec::transform8::{COS, SIN};
use crate::lanes::{load, store, swap4, Pairs, Sums};

/// The same position of eight columns or rows, transformed together.
type Lanes = i16x8;

/// Removes the scale of the cosines.
#[inline(always)]
fn round(sums: Sums) -> Lanes {
    sums.round::<14>()
}

/// `(a * cos + b * sin, b * cos - a * sin)`, rounded.
#[inline(always)]
fn rotate(a: Lanes, b: Lanes, cos: usize) -> (Lanes, Lanes) {
    let (cos, sin) = (COS[cos], COS[32 - cos]);
    let pairs = Pairs::new(a, b);
    (round(pairs.dot(cos, sin)), round(pairs.dot(-sin, cos)))
}

/// `((b - a) / sqrt(2), (b + a) / sqrt(2))`, rounded.
#[inline(always)]
fn half_turn(a: Lanes, b: Lanes) -> (Lanes, Lanes) {
    let pairs = Pairs::new(a, b);
    (round(pairs.dot(-COS[16], COS[16])), round(pairs.dot(COS[16], COS[16])))
}

#[inline(always)]
fn dct4(x: [Lanes; 4]) -> [Lanes; 4] {
    let (s0, s1, s2, s3) = (x[0] + x[3], x[1] + x[2], x[1] - x[2], x[0] - x[3]);
    let (out2, out0) = half_turn(s1, s0);
    let (out1, out3) = rotate(s2, s3, 24);
    [out0, out1, out2, out3]
}

#[inline(always)]
fn dct8(x: [Lanes; 8]) -> [Lanes; 8] {
    let even = dct4([x[0] + x[7], x[1] + x[6], x[2] + x[5], x[3] + x[4]]);
    let (s4, s5, s6, s7) = (x[3] - x[4], x[2] - x[5], x[1] - x[6], x[0] - x[7]);
    let (t2, t3) = half_turn(s5, s6);
    let (x0, x1, x2, x3) = (s4 + t2, s4 - t2, s7 - t3, s7 + t3);
    let (out1, out7) = rotate(x0, x3, 28);
    let (out5, out3) = rotate(x1, x2, 12);
    [even[0], out1, even[1], out3, even[2], out5, even[3], out7]
}

#[inline(always)]
fn dct16(x: [Lanes; 16]) -> [Lanes; 16] {
    let even = dct8(array::from_fn(|i| x[i] + x[15 - i]));
    let s: [Lanes; 8] = array::from_fn(|i| x[7 - i] - x[8 + i]);
    let (a2, a5) = half_turn(s[2], s[5]);
    let (a3, a4) = half_turn(s[3], s[4]);
    let b = [
        s[0] + a3,
        s[1] + a2,
        s[1] - a2,
        s[0] - a3,
        s[7] - a4,
        s[6] - a5,
        s[6] + a5,
        s[7] + a4,
    ];
    let (c6, c1) = rotate(b[1], b[6], 24);
    let (c2, c5) = rotate(b[5], b[2], 8);
    let d = [
        b[0] + c1,
        b[0] - c1,
        b[3] + c2,
        b[3] - c2,
        b[4] - c5,
        b[4] + c5,
        b[7] - c6,
        b[7] + c6,
    ];
    let (out1, out15) = rotate(d[0], d[7], 30);
    let (out9, out7) = rotate(d[1], d[6], 14);
    let (out5, out11) = rotate(d[2], d[5], 22);
    let (out13, out3) = rotate(d[3], d[4], 6);
    [
        even[0], out1, even[1], out3, even[2], out5, even[3], out7, even[4], out9, even[5], out11, even[6], out13,
        even[7], out15,
    ]
}

/// The butterflies of a stage replace pairs of values, so there is nothing to copy between the stages. The values are
/// scaled down after the second stage in the second pass.
#[inline(always)]
fn dct32(x: &mut [Lanes; 32], scale: impl Fn(Lanes) -> Lanes) {
    // The sum goes to the first position, and the difference between the first and the second one to the second position.
    let butterfly = |x: &mut [Lanes; 32], a: usize, b: usize| (x[a], x[b]) = (x[a] + x[b], x[a] - x[b]);
    // Each output replaces an input.
    let turn = |x: &mut [Lanes; 32], a: usize, b: usize, cos: usize| (x[b], x[a]) = rotate(x[a], x[b], cos);
    let turn_opposite = |x: &mut [Lanes; 32], a: usize, b: usize, cos: usize| (x[b], x[a]) = rotate(x[b], -x[a], cos);

    for i in 0..16 {
        butterfly(x, i, 31 - i);
    }
    for i in 0..8 {
        butterfly(x, i, 15 - i);
    }
    for i in 20..24 {
        (x[i], x[47 - i]) = half_turn(x[i], x[47 - i]);
    }
    for value in &mut *x {
        *value = scale(*value);
    }

    for i in 0..4 {
        butterfly(x, i, 7 - i);
        butterfly(x, 16 + i, 23 - i);
        butterfly(x, 31 - i, 24 + i);
    }
    for i in 10..12 {
        (x[i], x[23 - i]) = half_turn(x[i], x[23 - i]);
    }

    for i in 0..2 {
        butterfly(x, i, 3 - i);
        butterfly(x, 8 + i, 11 - i);
        butterfly(x, 15 - i, 12 + i);
        turn(x, 18 + i, 29 - i, 24);
        turn_opposite(x, 20 + i, 27 - i, 24);
    }
    (x[5], x[6]) = half_turn(x[5], x[6]);

    (x[1], x[0]) = half_turn(x[1], x[0]);
    (x[2], x[3]) = rotate(x[2], x[3], 24);
    turn(x, 9, 14, 24);
    turn_opposite(x, 10, 13, 24);
    for (a, b) in [
        (4, 5),
        (7, 6),
        (16, 19),
        (17, 18),
        (23, 20),
        (22, 21),
        (24, 27),
        (25, 26),
        (31, 28),
        (30, 29),
    ] {
        butterfly(x, a, b);
    }

    (x[4], x[7]) = rotate(x[4], x[7], 28);
    (x[5], x[6]) = rotate(x[5], x[6], 12);
    turn(x, 17, 30, 28);
    turn_opposite(x, 18, 29, 28);
    turn(x, 21, 26, 12);
    turn_opposite(x, 22, 25, 12);
    for i in [8, 12, 16, 20, 24, 28] {
        butterfly(x, i, i + 1);
        butterfly(x, i + 3, i + 2);
    }

    let last = *x;
    for (i, position) in [0, 16, 8, 24, 4, 20, 12, 28].into_iter().enumerate() {
        x[position] = last[i];
    }
    for (i, angle) in [30, 14, 22, 6].into_iter().enumerate() {
        (x[32 - angle], x[angle]) = rotate(last[8 + i], last[15 - i], angle);
    }
    for (i, angle) in [31, 15, 23, 7, 27, 11, 19, 3].into_iter().enumerate() {
        (x[32 - angle], x[angle]) = rotate(last[16 + i], last[31 - i], angle);
    }
}

#[inline(always)]
fn adst4(x: [Lanes; 4]) -> [Lanes; 4] {
    // The sines are such that `SIN[3] = SIN[0] + SIN[1]`.
    let (first, last) = (Pairs::new(x[0], x[1]), Pairs::new(x[3], x[2]));
    [
        round(first.dot(SIN[0], SIN[1]) + last.dot(SIN[3], SIN[2])),
        round(first.dot(SIN[2], SIN[2]) + last.dot(-SIN[2], 0)),
        round(first.dot(SIN[3], -SIN[0]) + last.dot(SIN[1], -SIN[2])),
        round(first.dot(SIN[1], -SIN[3]) + last.dot(-SIN[0], SIN[2])),
    ]
}

/// `(a * cos + b * sin, a * sin - b * cos)`
#[inline(always)]
fn reflect(a: Lanes, b: Lanes, cos: usize) -> (Sums, Sums) {
    let (cos, sin) = (COS[cos], COS[32 - cos]);
    let pairs = Pairs::new(a, b);
    (pairs.dot(cos, sin), pairs.dot(sin, -cos))
}

/// The sum and the difference, rounded.
#[inline(always)]
fn fold(a: Sums, b: Sums) -> (Lanes, Lanes) {
    (round(a + b), round(a - b))
}

#[inline(always)]
fn adst8(x: [Lanes; 8]) -> [Lanes; 8] {
    let (s0, s1) = reflect(x[7], x[0], 2);
    let (s2, s3) = reflect(x[5], x[2], 10);
    let (s4, s5) = reflect(x[3], x[4], 18);
    let (s6, s7) = reflect(x[1], x[6], 26);
    let ((x0, x4), (x1, x5), (x2, x6), (x3, x7)) = (fold(s0, s4), fold(s1, s5), fold(s2, s6), fold(s3, s7));
    let (s4, s5) = reflect(x4, x5, 8);
    let (s7, s6) = reflect(x7, x6, 24);
    let ((x4, x6), (x5, x7)) = (fold(s4, s6), fold(s5, s7));
    let (y0, y1, y2, y3) = (x0 + x2, x1 + x3, x0 - x2, x1 - x3);
    let (y3, y2) = half_turn(y3, y2);
    let (x7, x6) = half_turn(x7, x6);
    [y0, -x4, x6, -y2, y3, -x7, x5, -y1]
}

#[inline(always)]
fn adst16(x: [Lanes; 16]) -> [Lanes; 16] {
    let s: [(Sums, Sums); 8] = array::from_fn(|i| reflect(x[15 - 2 * i], x[2 * i], 4 * i + 1));
    let mut y = [x[0]; 16];
    for i in 0..4 {
        (y[2 * i], y[2 * i + 8]) = fold(s[i].0, s[i + 4].0);
        (y[2 * i + 1], y[2 * i + 9]) = fold(s[i].1, s[i + 4].1);
    }

    let (s8, s9) = reflect(y[8], y[9], 4);
    let (s10, s11) = reflect(y[10], y[11], 20);
    let (s13, s12) = reflect(y[13], y[12], 28);
    let (s15, s14) = reflect(y[15], y[14], 12);
    let mut x = y;
    for i in 0..4 {
        (x[i], x[4 + i]) = (y[i] + y[4 + i], y[i] - y[4 + i]);
    }
    (x[8], x[12]) = fold(s8, s12);
    (x[9], x[13]) = fold(s9, s13);
    (x[10], x[14]) = fold(s10, s14);
    (x[11], x[15]) = fold(s11, s15);

    let quarter = |a: Lanes, b: Lanes, c: Lanes, d: Lanes| {
        let (s0, s1) = reflect(a, b, 8);
        let (s3, s2) = reflect(d, c, 24);
        let ((x0, x2), (x1, x3)) = (fold(s0, s2), fold(s1, s3));
        [x0, x1, x2, x3]
    };
    let [x4, x5, x6, x7] = quarter(x[4], x[5], x[6], x[7]);
    let [x12, x13, x14, x15] = quarter(x[12], x[13], x[14], x[15]);
    let (x0, x1, x2, x3) = (x[0] + x[2], x[1] + x[3], x[0] - x[2], x[1] - x[3]);
    let (x8, x9, x10, x11) = (x[8] + x[10], x[9] + x[11], x[8] - x[10], x[9] - x[11]);
    // `((a + b) / sqrt(2), (b - a) / sqrt(2))`, and the same with the opposite of the first one.
    let turn = |a: Lanes, b: Lanes| {
        let (difference, sum) = half_turn(a, b);
        (sum, difference)
    };
    let turn_opposite = |a: Lanes, b: Lanes| {
        let pairs = Pairs::new(a, b);
        (
            round(pairs.dot(-COS[16], -COS[16])),
            round(pairs.dot(COS[16], -COS[16])),
        )
    };
    let ((out4, out11), (out6, out9)) = (turn(x6, x7), turn(x10, x11));
    let ((out5, out10), (out7, out8)) = (turn_opposite(x14, x15), turn_opposite(x2, x3));
    [
        x0, -x8, x12, -x4, out4, out5, out6, out7, out8, out9, out10, out11, x5, -x13, x9, -x1,
    ]
}

/// The rounding steps of a transform.
#[inline(always)]
fn halve(values: Lanes) -> Lanes {
    // Toward zero.
    (values - values.cmp_lt(Lanes::ZERO)) >> 1
}

#[inline(always)]
fn quarter(values: Lanes) -> Lanes {
    (values + Lanes::ONE) >> 2
}

#[inline(always)]
fn quarter_up_if_negative(values: Lanes) -> Lanes {
    (values + Lanes::ONE - values.cmp_lt(Lanes::ZERO)) >> 2
}

#[inline(always)]
fn quarter_up_if_positive(values: Lanes) -> Lanes {
    (values + Lanes::ONE - values.cmp_gt(Lanes::ZERO)) >> 2
}

/// Transforms the columns, then the rows, eight at a time. `GROUPS` is the number of groups of eight.
#[inline(always)]
fn transform<const N: usize, const GROUPS: usize>(
    residual: &[i16],
    stride: usize,
    out: &mut [i16],
    columns: impl Fn(&mut [Lanes; N]),
    middle: impl Fn(Lanes) -> Lanes,
    rows: impl Fn(&mut [Lanes; N]),
    end: impl Fn(Lanes) -> Lanes,
) {
    // For each group of eight columns, the blocks of 8x8 values from top to bottom, with their rows and columns swapped.
    let mut swapped = [[Lanes::ZERO; N]; GROUPS];
    for (x, lines) in swapped.iter_mut().enumerate() {
        for (y, line) in lines.iter_mut().enumerate() {
            *line = load(&residual[y * stride + 8 * x..]) << 2;
        }
        columns(lines);
        for block in lines.chunks_exact_mut(8) {
            swap8(block, &middle);
        }
    }
    let mut lines = [Lanes::ZERO; N];
    for (y, out) in out[..N * N].chunks_exact_mut(8 * N).enumerate() {
        for (lines, swapped) in lines.chunks_exact_mut(8).zip(&swapped) {
            lines.copy_from_slice(&swapped[8 * y..][..8]);
        }
        rows(&mut lines);
        for (x, block) in lines.chunks_exact_mut(8).enumerate() {
            swap8(block, &end);
            for (&line, out) in block.iter().zip(out.chunks_exact_mut(N)) {
                store(line, &mut out[8 * x..]);
            }
        }
    }
}

/// Changes each of 8x8 values, and swaps the rows and the columns.
#[inline(always)]
fn swap8(block: &mut [Lanes], change: impl Fn(Lanes) -> Lanes) {
    let lines: [Lanes; 8] = (&*block).try_into().expect("the block has this length");
    let changed = [
        change(lines[0]),
        change(lines[1]),
        change(lines[2]),
        change(lines[3]),
        change(lines[4]),
        change(lines[5]),
        change(lines[6]),
        change(lines[7]),
    ];
    block.copy_from_slice(&Lanes::transpose(changed));
}

macro_rules! square_transform {
    ($name:ident, $n:literal, $dct:ident, $adst:ident, $middle:expr, $end:expr) => {
        fn $name(residual: &[i16], stride: usize, out: &mut [i16], tx_type: u8) {
            let dct = |x: &mut [Lanes; $n]| *x = $dct(*x);
            let adst = |x: &mut [Lanes; $n]| *x = $adst(*x);
            match tx_type {
                ADST_DCT => transform::<$n, { $n / 8 }>(residual, stride, out, adst, $middle, dct, $end),
                DCT_ADST => transform::<$n, { $n / 8 }>(residual, stride, out, dct, $middle, adst, $end),
                ADST_ADST => transform::<$n, { $n / 8 }>(residual, stride, out, adst, $middle, adst, $end),
                _ => transform::<$n, { $n / 8 }>(residual, stride, out, dct, $middle, dct, $end),
            }
        }
    };
}

square_transform!(forward8, 8, dct8, adst8, |v| v, halve);
square_transform!(forward16, 16, dct16, adst16, quarter_up_if_negative, |v| v);

/// The 16x16 DCT rounds between the passes in another way than the other types.
fn forward16_dct(residual: &[i16], stride: usize, out: &mut [i16]) {
    let dct = |x: &mut [Lanes; 16]| *x = dct16(*x);
    transform::<16, 2>(residual, stride, out, dct, quarter, dct, |v| v);
}

/// The variant for rate-distortion decisions, with less precision. The presets of XMF use it everywhere.
fn forward32(residual: &[i16], stride: usize, out: &mut [i16]) {
    transform::<32, 4>(
        residual,
        stride,
        out,
        |x| dct32(x, |v| v),
        quarter_up_if_positive,
        |x| dct32(x, quarter_up_if_negative),
        |v| v,
    );
}

/// Only uses the first four lanes.
#[inline(always)]
fn transform4(
    residual: &[i16],
    stride: usize,
    out: &mut [i16],
    columns: impl Fn([Lanes; 4]) -> [Lanes; 4],
    rows: impl Fn([Lanes; 4]) -> [Lanes; 4],
) {
    let mut input: [Lanes; 4] = array::from_fn(|y| {
        let row: [i16; 4] = residual[y * stride..][..4]
            .try_into()
            .expect("the slice has this length");
        cast::<[[i16; 4]; 2], Lanes>([row, [0; 4]]) << 4
    });
    input[0] += Lanes::new([i16::from(residual[0] != 0), 0, 0, 0, 0, 0, 0, 0]);
    let output = swap4(rows(swap4(columns(input))));
    for (out, line) in out[..16].chunks_exact_mut(4).zip(output) {
        out.copy_from_slice(&quarter(line).as_array_ref()[..4]);
    }
}

fn forward4(residual: &[i16], stride: usize, out: &mut [i16], tx_type: u8) {
    match tx_type {
        ADST_DCT => transform4(residual, stride, out, adst4, dct4),
        DCT_ADST => transform4(residual, stride, out, dct4, adst4),
        ADST_ADST => transform4(residual, stride, out, adst4, adst4),
        _ => transform4(residual, stride, out, dct4, dct4),
    }
}

/// Transforms a block of `4 << tx_size` samples per side.
pub fn forward_transform(residual: &[i16], stride: usize, out: &mut [i16], tx_size: u8, tx_type: u8) {
    match (tx_size, tx_type) {
        (TX_4X4, _) => forward4(residual, stride, out, tx_type),
        (TX_8X8, _) => forward8(residual, stride, out, tx_type),
        (TX_16X16, 0) => forward16_dct(residual, stride, out),
        (TX_16X16, _) => forward16(residual, stride, out, tx_type),
        _ => forward32(residual, stride, out),
    }
}

/// Lossless transform (`vp9_fwht4x4`).
pub fn walsh_hadamard(residual: &[i16], stride: usize, out: &mut [i16]) {
    let pass = |[mut a, mut b, mut c, mut d]: [i32; 4]| {
        a += b;
        d -= c;
        let e = (a - d) >> 1;
        b = e - b;
        c = e - c;
        a -= c;
        d += b;
        [a, c, d, b]
    };
    let columns: [[i32; 4]; 4] = array::from_fn(|x| pass(array::from_fn(|y| i32::from(residual[y * stride + x]))));
    for (y, row) in out[..16].chunks_exact_mut(4).enumerate() {
        row.copy_from_slice(&pass(array::from_fn(|x| columns[x][y])).map(|v| (v * 4) as i16));
    }
}

/// One dimension of the Hadamard transform of 8 values, in the order of libvpx.
#[inline(always)]
fn hadamard8(x: [Lanes; 8]) -> [Lanes; 8] {
    let (a0, a1, a2, a3) = (x[0] + x[1], x[0] - x[1], x[2] + x[3], x[2] - x[3]);
    let (a4, a5, a6, a7) = (x[4] + x[5], x[4] - x[5], x[6] + x[7], x[6] - x[7]);
    let (b0, b2, b1, b3) = (a0 + a2, a0 - a2, a1 + a3, a1 - a3);
    let (b4, b6, b5, b7) = (a4 + a6, a4 - a6, a5 + a7, a5 - a7);
    [b0 + b4, b2 - b6, b0 - b4, b2 + b6, b3 + b7, b3 - b7, b1 - b5, b1 + b5]
}

/// Gives the columns of the transform: the coefficients are only added up, so their order does not matter, but for the
/// first one.
#[inline(always)]
fn hadamard8x8(residual: &[i16], stride: usize) -> [Lanes; 8] {
    let mut rows = [Lanes::ZERO; 8];
    for (y, row) in rows.iter_mut().enumerate() {
        *row = load(&residual[y * stride..]);
    }
    hadamard8(Lanes::transpose(hadamard8(rows)))
}

/// Hadamard transform of 8x8 or 16x16 samples. It costs less than a DCT, and is good enough for an estimate.
///
/// 16 bits are enough for the residuals of 8-bit samples: 256 of them, halved, make at most 32,640.
pub fn hadamard(residual: &[i16], stride: usize, out: &mut [i16], tx_size: u8) {
    if tx_size == TX_8X8 {
        let columns = hadamard8x8(residual, stride);
        for (column, out) in columns.into_iter().zip(out[..64].chunks_exact_mut(8)) {
            store(column, out);
        }
        return;
    }
    let quarter = |i: usize| hadamard8x8(&residual[i / 2 * 8 * stride + i % 2 * 8..], stride);
    let (first, second, third, fourth) = (quarter(0), quarter(1), quarter(2), quarter(3));
    let (top, bottom) = out[..256].split_at_mut(128);
    let ((out0, out1), (out2, out3)) = (top.split_at_mut(64), bottom.split_at_mut(64));
    for i in 0..8 {
        let (a, b) = ((first[i] + second[i]) >> 1, (first[i] - second[i]) >> 1);
        let (c, d) = ((third[i] + fourth[i]) >> 1, (third[i] - fourth[i]) >> 1);
        store(a + c, &mut out0[8 * i..]);
        store(b + d, &mut out1[8 * i..]);
        store(a - c, &mut out2[8 * i..]);
        store(b - d, &mut out3[8 * i..]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::transform::Residual;
    use crate::codec::transform8::add_residual;

    /// Transforms all the coefficients of a block back.
    fn inverse_transform(coefficients: &[i16], tx_size: u8, tx_type: u8, out: &mut [u8]) {
        let size = 4 << tx_size;
        let coefs: Vec<i32> = coefficients.iter().map(|&coefficient| coefficient.into()).collect();
        let residual = Residual {
            coefs: &coefs,
            tx_size,
            tx_type,
            is_lossless: false,
            end: size * size,
            rows: size,
        };
        add_residual(&residual, out, size);
    }

    /// The forward and inverse transforms cancel, with a scale of 8 (4 for the largest size), up to the rounding.
    #[test]
    fn inverse_restores_the_residual() {
        let mut state = 7u32;
        for tx_size in 0..4u8 {
            let n = 4usize << tx_size;
            for tx_type in 0..if tx_size == 3 { 1 } else { 4 } {
                let residual: Vec<i16> = (0..n * n)
                    .map(|_| {
                        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                        (state >> 25) as i16 - 64
                    })
                    .collect();
                let mut coefficients = vec![0; n * n];
                forward_transform(&residual, n, &mut coefficients, tx_size, tx_type);
                let mut out = vec![128u8; n * n];
                inverse_transform(&coefficients, tx_size, tx_type, &mut out);
                for (i, (&got, &want)) in out.iter().zip(&residual).enumerate() {
                    let error = i32::from(got) - 128 - i32::from(want);
                    assert!(error.abs() <= 2, "size {n} type {tx_type} sample {i}: {got} for {want}");
                }
            }
        }
    }

    /// The largest residuals, with the signs of each basis function of a cosine transform, are those that give the
    /// largest values inside the transforms.
    #[test]
    fn extreme_residuals_fit_in_16_bits() {
        let sign = |n: usize, frequency: usize, position: usize| {
            let angle = ((2 * position + 1) * frequency) as f64 * std::f64::consts::PI / (2 * n) as f64;
            angle.cos() >= 0.0
        };
        for tx_size in 0..4u8 {
            let n = 4usize << tx_size;
            for index in 0..n * n {
                let (row, column) = (index / n, index % n);
                let is_white: Vec<bool> = (0..n * n)
                    .map(|i| sign(n, row, i / n) == sign(n, column, i % n))
                    .collect();
                let residual: Vec<i16> = is_white.iter().map(|&white| if white { 255 } else { -255 }).collect();
                // From black to white, or from white to black.
                let prediction: Vec<u8> = is_white.iter().map(|&white| if white { 0 } else { 255 }).collect();
                let mut coefficients = vec![0; n * n];
                for tx_type in 0..if tx_size == 3 { 1 } else { 4 } {
                    let mut out = prediction.clone();
                    forward_transform(&residual, n, &mut coefficients, tx_size, tx_type);
                    inverse_transform(&coefficients, tx_size, tx_type, &mut out);
                    for (&got, &white) in out.iter().zip(&is_white) {
                        let error = i32::from(got) - if white { 255 } else { 0 };
                        assert!(
                            error.abs() <= 2,
                            "size {n} type {tx_type} basis {row} {column}: {error}"
                        );
                    }
                }
            }
        }
    }
}
