//! Forward transforms (`vpx_dsp/fwd_txfm.c`, `vp9_dct.c`).
//!
//! 16 bits are enough for each value. The residuals of 8-bit samples go from -255 to 255, and a value is the largest when
//! each of them has the sign of its weight. It is then at most 32,660, at any step of any transform.

use std::array;

use bytemuck::cast;
use wide::{i16x8, CmpEq, CmpGt, CmpLt};
use xmf_vp9_avx2::Avx2;

use super::dsp::RESIDUAL_STRIDE;
use super::forward_avx2::{Forward16, Forward32};
use crate::codec::tables::{ADST_ADST, ADST_DCT, DCT_ADST, TX_16X16, TX_4X4, TX_8X8};
use crate::codec::transform8::{COS, SIN};
use crate::lanes::{load, store, swap4, swap4_pair, Pairs, Sums, Vector};

/// The rows of a residual that have `N` values. The compiler then sees that they are all inside.
#[inline(always)]
fn block<const N: usize>(residual: &[i16]) -> &[i16] {
    &residual[..(N - 1) * RESIDUAL_STRIDE + N]
}

/// The same position of eight columns or rows, transformed together.
type Lanes = i16x8;

/// Removes the scale of the cosines.
#[inline(always)]
fn round(sums: Sums) -> Lanes {
    sums.round::<14>()
}

/// The steps of the forward transforms that the inverse ones do not have.
pub trait Scale: Vector {
    fn times_four(self) -> Self;

    fn opposite(self) -> Self;

    /// A quarter, rounded up.
    fn quarter(self) -> Self;

    fn quarter_up_if_negative(self) -> Self;

    fn quarter_up_if_positive(self) -> Self;
}

impl Scale for Lanes {
    #[inline(always)]
    fn times_four(self) -> Self {
        self << 2
    }

    #[inline(always)]
    fn opposite(self) -> Self {
        -self
    }

    #[inline(always)]
    fn quarter(self) -> Self {
        (self + Self::ONE) >> 2
    }

    #[inline(always)]
    fn quarter_up_if_negative(self) -> Self {
        (self + Self::ONE - self.cmp_lt(Self::ZERO)) >> 2
    }

    #[inline(always)]
    fn quarter_up_if_positive(self) -> Self {
        (self + Self::ONE - self.cmp_gt(Self::ZERO)) >> 2
    }
}

/// `(a * cos + b * sin, b * cos - a * sin)`, rounded.
#[inline(always)]
fn rotate<V: Scale>(a: V, b: V, cos: usize) -> (V, V) {
    let (cos, sin) = (COS[cos], COS[32 - cos]);
    V::weigh(a, b, [[cos, sin], [-sin, cos]]).into()
}

/// `((b - a) / sqrt(2), (b + a) / sqrt(2))`, rounded.
#[inline(always)]
fn half_turn<V: Scale>(a: V, b: V) -> (V, V) {
    V::weigh(a, b, [[-COS[16], COS[16]], [COS[16], COS[16]]]).into()
}

#[inline(always)]
fn dct4<V: Scale>(x: [V; 4]) -> [V; 4] {
    let (s0, s1, s2, s3) = (x[0] + x[3], x[1] + x[2], x[1] - x[2], x[0] - x[3]);
    let (out2, out0) = half_turn(s1, s0);
    let (out1, out3) = rotate(s2, s3, 24);
    [out0, out1, out2, out3]
}

#[inline(always)]
fn dct8<V: Scale>(x: [V; 8]) -> [V; 8] {
    let even = dct4([x[0] + x[7], x[1] + x[6], x[2] + x[5], x[3] + x[4]]);
    let (s4, s5, s6, s7) = (x[3] - x[4], x[2] - x[5], x[1] - x[6], x[0] - x[7]);
    let (t2, t3) = half_turn(s5, s6);
    let (x0, x1, x2, x3) = (s4 + t2, s4 - t2, s7 - t3, s7 + t3);
    let (out1, out7) = rotate(x0, x3, 28);
    let (out5, out3) = rotate(x1, x2, 12);
    [even[0], out1, even[1], out3, even[2], out5, even[3], out7]
}

#[inline(always)]
fn dct16<V: Scale>(x: [V; 16]) -> [V; 16] {
    let even = dct8([
        x[0] + x[15],
        x[1] + x[14],
        x[2] + x[13],
        x[3] + x[12],
        x[4] + x[11],
        x[5] + x[10],
        x[6] + x[9],
        x[7] + x[8],
    ]);
    let s = [
        x[7] - x[8],
        x[6] - x[9],
        x[5] - x[10],
        x[4] - x[11],
        x[3] - x[12],
        x[2] - x[13],
        x[1] - x[14],
        x[0] - x[15],
    ];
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

/// The sum goes to the first position, and the difference between the first and the second one to the second position.
#[inline(always)]
fn butterfly<V: Scale>(x: &mut [V; 32], a: usize, b: usize) {
    (x[a], x[b]) = (x[a] + x[b], x[a] - x[b]);
}

/// Each output replaces an input.
#[inline(always)]
fn turn<V: Scale>(x: &mut [V; 32], a: usize, b: usize, cos: usize) {
    (x[b], x[a]) = rotate(x[a], x[b], cos);
}

#[inline(always)]
fn turn_opposite<V: Scale>(x: &mut [V; 32], a: usize, b: usize, cos: usize) {
    (x[b], x[a]) = rotate(x[b], x[a].opposite(), cos);
}

/// The butterflies of a stage replace pairs of values, so there is nothing to copy between the stages. The values are
/// scaled down after the second stage in the second pass.
#[inline(always)]
fn dct32<V: Scale>(x: &mut [V; 32], out: &mut [V; 32], scale: impl Fn(V) -> V) {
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

    for (i, position) in [0, 16, 8, 24, 4, 20, 12, 28].into_iter().enumerate() {
        out[position] = x[i];
    }
    for (i, angle) in [30, 14, 22, 6].into_iter().enumerate() {
        (out[32 - angle], out[angle]) = rotate(x[8 + i], x[15 - i], angle);
    }
    for (i, angle) in [31, 15, 23, 7, 27, 11, 19, 3].into_iter().enumerate() {
        (out[32 - angle], out[angle]) = rotate(x[16 + i], x[31 - i], angle);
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

/// Transforms the columns, then the rows, as many at a time as there are lanes. `GROUPS` is the number of these groups.
/// `columns` and `rows` can change their input.
#[inline(always)]
fn transform<V: Scale, const N: usize, const GROUPS: usize>(
    source: V::Source,
    residual: &[i16],
    out: &mut [i16],
    columns: impl Fn(&mut [V; N], &mut [V; N]),
    middle: impl Fn(V) -> V,
    rows: impl Fn(&mut [V; N], &mut [V; N]),
    end: impl Fn(V) -> V,
) {
    // For each group of columns, the square blocks from top to bottom, with their rows and columns swapped.
    let residual = block::<N>(residual);
    let zeros = V::zeros(source);
    let mut swapped = [[zeros; N]; GROUPS];
    let mut lines = [zeros; N];
    for (x, out) in swapped.iter_mut().enumerate() {
        for (y, line) in lines.iter_mut().enumerate() {
            *line = V::load(source, &residual[y * RESIDUAL_STRIDE + V::LANES * x..]).times_four();
        }
        columns(&mut lines, out);
        for block in out.chunks_exact_mut(V::LANES) {
            for line in &mut *block {
                *line = middle(*line);
            }
            V::swap(block);
        }
    }
    let mut transformed = [zeros; N];
    for (y, out) in out[..N * N].chunks_exact_mut(V::LANES * N).enumerate() {
        for (lines, swapped) in lines.chunks_exact_mut(V::LANES).zip(&swapped) {
            lines.copy_from_slice(&swapped[V::LANES * y..][..V::LANES]);
        }
        rows(&mut lines, &mut transformed);
        for (x, block) in transformed.chunks_exact_mut(V::LANES).enumerate() {
            for line in &mut *block {
                *line = end(*line);
            }
            V::swap(block);
            for (&line, out) in block.iter().zip(out.chunks_exact_mut(N)) {
                line.store(&mut out[V::LANES * x..]);
            }
        }
    }
}

macro_rules! square_transform {
    ($name:ident, $n:literal, $dct:ident, $adst:ident, $middle:expr, $end:expr) => {
        #[inline(never)]
        fn $name(residual: &[i16], out: &mut [i16], tx_type: u8) {
            let dct = |x: &mut [Lanes; $n], out: &mut [Lanes; $n]| *out = $dct(*x);
            let adst = |x: &mut [Lanes; $n], out: &mut [Lanes; $n]| *out = $adst(*x);
            match tx_type {
                ADST_DCT => transform::<Lanes, $n, { $n / 8 }>((), residual, out, adst, $middle, dct, $end),
                DCT_ADST => transform::<Lanes, $n, { $n / 8 }>((), residual, out, dct, $middle, adst, $end),
                ADST_ADST => transform::<Lanes, $n, { $n / 8 }>((), residual, out, adst, $middle, adst, $end),
                _ => transform::<Lanes, $n, { $n / 8 }>((), residual, out, dct, $middle, dct, $end),
            }
        }
    };
}

square_transform!(forward8, 8, dct8, adst8, |v| v, halve);
square_transform!(forward16, 16, dct16, adst16, Lanes::quarter_up_if_negative, |v| v);

/// The 16x16 DCT rounds between the passes in another way than the other types.
#[inline(never)]
fn forward16_dct(residual: &[i16], out: &mut [i16]) {
    if let Some(avx2) = Avx2::detect() {
        return avx2.run(Forward16 { residual, out });
    }
    forward16_with::<Lanes, 2>((), residual, out);
}

#[inline(always)]
pub fn forward16_with<V: Scale, const GROUPS: usize>(source: V::Source, residual: &[i16], out: &mut [i16]) {
    transform::<V, 16, GROUPS>(
        source,
        residual,
        out,
        #[inline(always)]
        |x, out| *out = dct16(*x),
        #[inline(always)]
        |v| v.quarter(),
        #[inline(always)]
        |x, out| *out = dct16(*x),
        #[inline(always)]
        |v| v,
    );
}

/// The variant for rate-distortion decisions, with less precision. The presets of XMF use it everywhere.
#[inline(never)]
fn forward32(residual: &[i16], out: &mut [i16]) {
    if let Some(avx2) = Avx2::detect() {
        return avx2.run(Forward32 { residual, out });
    }
    forward32_with::<Lanes, 4>((), residual, out);
}

#[inline(always)]
pub fn forward32_with<V: Scale, const GROUPS: usize>(source: V::Source, residual: &[i16], out: &mut [i16]) {
    transform::<V, 32, GROUPS>(
        source,
        residual,
        out,
        #[inline(always)]
        |x, out| {
            dct32(
                x,
                out,
                #[inline(always)]
                |v| v,
            );
        },
        #[inline(always)]
        |v| v.quarter_up_if_positive(),
        #[inline(always)]
        |x, out| {
            dct32(
                x,
                out,
                #[inline(always)]
                |v| v.quarter_up_if_negative(),
            );
        },
        #[inline(always)]
        |v| v,
    );
}

/// Only uses the first four lanes.
#[inline(always)]
fn transform4(
    residual: &[i16],
    out: &mut [i16],
    columns: impl Fn([Lanes; 4]) -> [Lanes; 4],
    rows: impl Fn([Lanes; 4]) -> [Lanes; 4],
) {
    let residual = block::<4>(residual);
    let mut input: [Lanes; 4] = array::from_fn(|y| {
        let row: [i16; 4] = residual[y * RESIDUAL_STRIDE..][..4]
            .try_into()
            .expect("the slice has this length");
        cast::<[[i16; 4]; 2], Lanes>([row, [0; 4]]) << 4
    });
    input[0] += Lanes::new([i16::from(residual[0] != 0), 0, 0, 0, 0, 0, 0, 0]);
    let output = swap4(rows(swap4(columns(input))));
    for (out, line) in out[..16].chunks_exact_mut(4).zip(output) {
        out.copy_from_slice(&line.quarter().as_array_ref()[..4]);
    }
}

/// The DCT of two blocks of 4x4 values next to each other, in the first and in the last lanes. The rows and the columns
/// are swapped.
#[inline(always)]
pub fn forward4_pair(residual: &[i16]) -> [Lanes; 4] {
    let residual = &residual[..3 * RESIDUAL_STRIDE + 8];
    let mut input: [Lanes; 4] = array::from_fn(|y| load(&residual[y * RESIDUAL_STRIDE..]) << 4);
    // One more for the first value of each block, unless it is zero.
    let ones = Lanes::new([1, 0, 0, 0, 1, 0, 0, 0]);
    input[0] += !input[0].cmp_eq(Lanes::ZERO) & ones;
    dct4(swap4_pair(dct4(input))).map(Scale::quarter)
}

/// One pass of the DCT of a single block. It takes the rows 0 and 1, then 3 and 2, and gives the values in the order for
/// the next pass, with the rows and the columns swapped.
#[inline(always)]
fn dct4_pass([first, last]: [Lanes; 2]) -> [Lanes; 2] {
    // The first four lanes with the last ones.
    let pairs_of = |values: Lanes| {
        let [a, b]: [u64; 2] = cast(values);
        Pairs::new(values, cast([b, a])).first()
    };
    let (sums, differences) = (pairs_of(first + last), pairs_of(first - last));
    let dot = |pairs: Lanes, a: i32, b: i32| {
        let (a, b) = (a as i16, b as i16);
        pairs.dot(Lanes::new([a, b, a, b, a, b, a, b]))
    };
    let out01 = Sums::new(dot(sums, COS[16], COS[16]), dot(differences, COS[8], COS[24]));
    let out23 = Sums::new(dot(sums, COS[16], -COS[16]), dot(differences, COS[24], -COS[8]));
    // The rows 0 and 1, then 2 and 3, become columns.
    let pairs = Pairs::new(round(out01), round(out23));
    let pairs = Pairs::new(pairs.first(), pairs.last());
    let [line2, line3]: [u64; 2] = cast(pairs.last());
    [pairs.first(), cast([line3, line2])]
}

fn forward4_dct(residual: &[i16], out: &mut [i16]) {
    let residual = block::<4>(residual);
    let row = |y: usize| -> [i16; 4] {
        let row = &residual[y * RESIDUAL_STRIDE..][..4];
        row.try_into().expect("the slice has this length")
    };
    let mut first = cast::<[[i16; 4]; 2], Lanes>([row(0), row(1)]) << 4;
    let last = cast::<[[i16; 4]; 2], Lanes>([row(3), row(2)]) << 4;
    first += Lanes::new([i16::from(residual[0] != 0), 0, 0, 0, 0, 0, 0, 0]);
    let [first, last] = dct4_pass(dct4_pass([first, last])).map(Scale::quarter);
    let [line3, line2]: [u64; 2] = cast(last);
    store(first, out);
    store(cast([line2, line3]), &mut out[8..]);
}

fn forward4(residual: &[i16], out: &mut [i16], tx_type: u8) {
    match tx_type {
        ADST_DCT => transform4(residual, out, adst4, dct4),
        DCT_ADST => transform4(residual, out, dct4, adst4),
        ADST_ADST => transform4(residual, out, adst4, adst4),
        _ => forward4_dct(residual, out),
    }
}

/// Transforms a block of `4 << tx_size` samples per side.
///
/// The functions for the larger sizes stay apart, because they save many registers, and the smallest blocks are common.
pub fn forward_transform(residual: &[i16], out: &mut [i16], tx_size: u8, tx_type: u8) {
    match (tx_size, tx_type) {
        (TX_4X4, _) => forward4(residual, out, tx_type),
        (TX_8X8, _) => forward8(residual, out, tx_type),
        (TX_16X16, 0) => forward16_dct(residual, out),
        (TX_16X16, _) => forward16(residual, out, tx_type),
        _ => forward32(residual, out),
    }
}

/// Lossless transform (`vp9_fwht4x4`).
pub fn walsh_hadamard(residual: &[i16], out: &mut [i16]) {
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
    let columns: [[i32; 4]; 4] =
        array::from_fn(|x| pass(array::from_fn(|y| i32::from(residual[y * RESIDUAL_STRIDE + x]))));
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

/// Hadamard transform of 8x8 samples. It costs less than a DCT, and is good enough for an estimate.
///
/// The coefficients are only added up, so their order does not matter, but for the first one. 16 bits are enough for the
/// residuals of 8-bit samples, even for 16x16 of them: 256 of them, halved, make at most 32,640.
#[inline(always)]
pub fn hadamard8x8(residual: &[i16]) -> [Lanes; 8] {
    let residual = block::<8>(residual);
    let mut rows = [Lanes::ZERO; 8];
    for (y, row) in rows.iter_mut().enumerate() {
        *row = load(&residual[y * RESIDUAL_STRIDE..]);
    }
    hadamard8(Lanes::transpose(hadamard8(rows)))
}

/// Hadamard transform of 16x16 samples, see [`hadamard8x8`].
#[inline(always)]
pub fn hadamard16x16(residual: &[i16]) -> [Lanes; 32] {
    let quarter = |i: usize| hadamard8x8(&residual[i / 2 * 8 * RESIDUAL_STRIDE + i % 2 * 8..]);
    let (first, second, third, fourth) = (quarter(0), quarter(1), quarter(2), quarter(3));
    let mut out = [Lanes::ZERO; 32];
    for (i, out) in out.chunks_exact_mut(4).enumerate() {
        let (a, b) = ((first[i] + second[i]) >> 1, (first[i] - second[i]) >> 1);
        let (c, d) = ((third[i] + fourth[i]) >> 1, (third[i] - fourth[i]) >> 1);
        out.copy_from_slice(&[a + c, b + d, a - c, b - d]);
    }
    out
}

/// A residual of `n` by `n` values, with [`RESIDUAL_STRIDE`] values from a row to the next one.
#[cfg(test)]
pub fn in_rows(residual: &[i16], n: usize) -> Vec<i16> {
    let mut rows = vec![0; n * RESIDUAL_STRIDE];
    for (out, row) in rows.chunks_exact_mut(RESIDUAL_STRIDE).zip(residual.chunks_exact(n)) {
        out[..n].copy_from_slice(row);
    }
    rows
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

    #[test]
    fn the_width_of_the_vectors_does_not_change_the_result() {
        let mut state = 7u32;
        for shift in [23, 25, 28, 30] {
            let half = 256 >> (shift - 23);
            let residual: Vec<i16> = (0..32 * RESIDUAL_STRIDE)
                .map(|_| {
                    state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    ((state >> shift) as i16 - half).max(-255)
                })
                .collect();
            let (mut wide, mut narrow) = (vec![0; 32 * 32], vec![0; 32 * 32]);
            forward16_dct(&residual, &mut wide);
            forward16_with::<Lanes, 2>((), &residual, &mut narrow);
            assert!(wide == narrow, "16x16, shift {shift}");
            forward32(&residual, &mut wide);
            forward32_with::<Lanes, 4>((), &residual, &mut narrow);
            assert!(wide == narrow, "32x32, shift {shift}");
        }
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
                forward_transform(&in_rows(&residual, n), &mut coefficients, tx_size, tx_type);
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
                    forward_transform(&in_rows(&residual, n), &mut coefficients, tx_size, tx_type);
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
