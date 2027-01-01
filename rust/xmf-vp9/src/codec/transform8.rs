//! Inverse transforms of 8-bit streams, for eight columns at once.
//!
//! The specification says that the values inside the transforms have at most 16 bits, but encoders do not check it, and
//! libvpx itself makes streams that go beyond it. Its decoder and its encoder then keep 16 bits in a way that depends on the
//! operation: the coefficients and the products are limited, and the sums wrap around. This does exactly the same, because
//! the next frames depend on the result.

use bytemuck::cast;
use wide::{i16x8, u8x16};
use xmf_vp9_avx2::Avx2;

use super::tables::{ADST_ADST, ADST_DCT, DCT_ADST, DCT_DCT};
use super::transform::Residual;
use super::transform8_avx2::{AddDct, AddDct16, AddDct32};
use crate::lanes::{load_narrow, load_samples, swap4, Pairs, Sums, Vector};
use crate::view::rows_mut;

type Lanes = i16x8;

/// `cos(i * PI / 64)` with 14 fractional bits.
pub const COS: [i32; 32] = [
    16384, 16364, 16305, 16207, 16069, 15893, 15679, 15426, 15137, 14811, 14449, 14053, 13623, 13160, 12665, 12140,
    11585, 11003, 10394, 9760, 9102, 8423, 7723, 7005, 6270, 5520, 4756, 3981, 3196, 2404, 1606, 804,
];

/// `sqrt(2) * sin(i * PI / 9) * 2 / 3` with 14 fractional bits, from 1.
pub const SIN: [i32; 4] = [5283, 9929, 13377, 15212];

/// Inverse transforms the coefficients and adds the result to the samples.
#[inline]
pub fn add_residual(residual: &Residual<'_>, out: &mut [u8], stride: usize) {
    let &Residual {
        coefs,
        tx_size,
        tx_type,
        is_lossless,
        end,
        rows,
    } = residual;
    // libvpx only has a function for this if there is a single coefficient.
    if is_lossless && end == 1 {
        add_flat_walsh_hadamard(coefs[0], out, stride);
    } else if is_lossless {
        add_walsh_hadamard(coefs, out, stride);
    } else if end == 1 && tx_type == DCT_DCT {
        add_flat(coefs[0], 4 << tx_size, (u32::from(tx_size) + 4).min(6), out, stride);
    } else {
        add_transform(coefs, tx_size, tx_type, rows, out, stride);
    }
}

/// Adds the first `N` lanes to as many samples.
#[inline(always)]
fn add_row<const N: usize>(samples: &mut [u8], residual: Lanes) {
    let samples = &mut samples[..N];
    let sum = load_samples::<N>(samples) + residual;
    let limited = u8x16::narrow_i16x8(sum, sum).to_array();
    samples.copy_from_slice(&limited[..N]);
}

/// `a * by_a + b * by_b`, and the same with `a * by_b - b * by_a`.
#[inline(always)]
fn multiply(a: Lanes, b: Lanes, by_a: i32, by_b: i32) -> [Sums; 2] {
    let pairs = Pairs::new(a, b);
    [pairs.dot(by_a, by_b), pairs.dot(by_b, -by_a)]
}

/// Rotates two values: `a * by_a - b * by_b`, then `a * by_b + b * by_a`.
#[inline(always)]
fn rotate<V: Vector>(a: V, b: V, by_a: i32, by_b: i32) -> [V; 2] {
    V::weigh(a, b, [[by_a, -by_b], [by_b, by_a]])
}

/// The last step of the cosine transforms: the first half from the sums, and the second half from the differences.
#[inline(always)]
fn mirror<V: Vector, const HALF: usize, const N: usize>(even: &[V; HALF], odd: &[V; HALF]) -> [V; N] {
    let mut out = [even[0]; N];
    for i in 0..HALF {
        out[i] = even[i] + odd[i];
        out[N - 1 - i] = even[i] - odd[i];
    }
    out
}

#[inline(always)]
fn dct4<V: Vector>(x: [V; 4]) -> [V; 4] {
    let [b, a] = rotate(x[0], x[2], COS[16], COS[16]);
    let [c, d] = rotate(x[1], x[3], COS[24], COS[8]);
    mirror(&[a, b], &[d, c])
}

#[inline(always)]
fn dct8<V: Vector>(x: [V; 8]) -> [V; 8] {
    let even = dct4([x[0], x[2], x[4], x[6]]);
    let [a4, a7] = rotate(x[1], x[7], COS[28], COS[4]);
    let [a5, a6] = rotate(x[5], x[3], COS[12], COS[20]);
    let [b5, b6] = rotate(a7 - a6, a4 - a5, COS[16], COS[16]);
    mirror(&even, &[a7 + a6, b6, b5, a4 + a5])
}

#[inline(always)]
pub fn dct16<V: Vector>(x: [V; 16]) -> [V; 16] {
    let even = dct8([x[0], x[2], x[4], x[6], x[8], x[10], x[12], x[14]]);
    let [a8, a15] = rotate(x[1], x[15], COS[30], COS[2]);
    let [a9, a14] = rotate(x[9], x[7], COS[14], COS[18]);
    let [a10, a13] = rotate(x[5], x[11], COS[22], COS[10]);
    let [a11, a12] = rotate(x[13], x[3], COS[6], COS[26]);

    let (b8, b11, b12, b15) = (a8 + a9, a11 + a10, a12 + a13, a15 + a14);
    let [b9, b14] = rotate(a15 - a14, a8 - a9, COS[24], COS[8]);
    let [b10, b13] = rotate(a12 - a13, a11 - a10, -COS[8], COS[24]);

    let [c10, c13] = rotate(b14 - b13, b9 - b10, COS[16], COS[16]);
    let [c11, c12] = rotate(b15 - b12, b8 - b11, COS[16], COS[16]);
    mirror(&even, &[b15 + b12, b14 + b13, c13, c12, c11, c10, b9 + b10, b8 + b11])
}

#[inline(always)]
pub fn dct32<V: Vector>(x: [V; 32]) -> [V; 32] {
    let mut half = [x[0]; 16];
    for (i, half) in half.iter_mut().enumerate() {
        *half = x[2 * i];
    }
    let even = dct16(half);

    let [a16, a31] = rotate(x[1], x[31], COS[31], COS[1]);
    let [a17, a30] = rotate(x[17], x[15], COS[15], COS[17]);
    let [a18, a29] = rotate(x[9], x[23], COS[23], COS[9]);
    let [a19, a28] = rotate(x[25], x[7], COS[7], COS[25]);
    let [a20, a27] = rotate(x[5], x[27], COS[27], COS[5]);
    let [a21, a26] = rotate(x[21], x[11], COS[11], COS[21]);
    let [a22, a25] = rotate(x[13], x[19], COS[19], COS[13]);
    let [a23, a24] = rotate(x[29], x[3], COS[3], COS[29]);

    let (b16, b19, b20, b23) = (a16 + a17, a19 + a18, a20 + a21, a23 + a22);
    let (b24, b27, b28, b31) = (a24 + a25, a27 + a26, a28 + a29, a31 + a30);
    let [b17, b30] = rotate(a31 - a30, a16 - a17, COS[28], COS[4]);
    let [b18, b29] = rotate(a28 - a29, a19 - a18, -COS[4], COS[28]);
    let [b21, b26] = rotate(a27 - a26, a20 - a21, COS[12], COS[20]);
    let [b22, b25] = rotate(a24 - a25, a23 - a22, -COS[20], COS[12]);

    let (c16, c17, c22, c23) = (b16 + b19, b17 + b18, b22 + b21, b23 + b20);
    let (c24, c25, c30, c31) = (b24 + b27, b25 + b26, b30 + b29, b31 + b28);
    let [c18, c29] = rotate(b30 - b29, b17 - b18, COS[24], COS[8]);
    let [c19, c28] = rotate(b31 - b28, b16 - b19, COS[24], COS[8]);
    let [c20, c27] = rotate(b24 - b27, b23 - b20, -COS[8], COS[24]);
    let [c21, c26] = rotate(b25 - b26, b22 - b21, -COS[8], COS[24]);

    let [d20, d27] = rotate(c28 - c27, c19 - c20, COS[16], COS[16]);
    let [d21, d26] = rotate(c29 - c26, c18 - c21, COS[16], COS[16]);
    let [d22, d25] = rotate(c30 - c25, c17 - c22, COS[16], COS[16]);
    let [d23, d24] = rotate(c31 - c24, c16 - c23, COS[16], COS[16]);
    let odd = [
        c31 + c24,
        c30 + c25,
        c29 + c26,
        c28 + c27,
        d27,
        d26,
        d25,
        d24,
        d23,
        d22,
        d21,
        d20,
        c19 + c20,
        c18 + c21,
        c17 + c22,
        c16 + c23,
    ];
    mirror(&even, &odd)
}

/// Sums and differences of products.
#[inline(always)]
fn cross(a: [Sums; 2], b: [Sums; 2]) -> [Lanes; 4] {
    [
        (a[0] + b[0]).round::<14>(),
        (a[1] + b[1]).round::<14>(),
        (a[0] - b[0]).round::<14>(),
        (a[1] - b[1]).round::<14>(),
    ]
}

/// `a * by_a + b * by_b`
#[inline(always)]
fn combine(a: Lanes, b: Lanes, by_a: i32, by_b: i32) -> Lanes {
    Pairs::new(a, b).dot(by_a, by_b).round::<14>()
}

#[inline(always)]
fn adst4(x: [Lanes; 4]) -> [Lanes; 4] {
    let (first, last) = (Pairs::new(x[0], x[1]), Pairs::new(x[2], x[3]));
    let (a, b) = (last.dot(SIN[3], SIN[1]), last.dot(SIN[0], SIN[3]));
    let sum = Pairs::new(x[0] - x[2] + x[3], Lanes::ZERO);
    [
        (first.dot(SIN[0], SIN[2]) + a).round::<14>(),
        (first.dot(SIN[1], SIN[2]) - b).round::<14>(),
        sum.dot(SIN[2], 0).round::<14>(),
        (a - b + first.dot(SIN[0] + SIN[1], -SIN[2])).round::<14>(),
    ]
}

#[inline(always)]
fn adst8(x: [Lanes; 8]) -> [Lanes; 8] {
    let [a0, a1, a4, a5] = cross(
        multiply(x[7], x[0], COS[2], COS[30]),
        multiply(x[3], x[4], COS[18], COS[14]),
    );
    let [a2, a3, a6, a7] = cross(
        multiply(x[5], x[2], COS[10], COS[22]),
        multiply(x[1], x[6], COS[26], COS[6]),
    );
    let (b2, b3) = (a0 - a2, a1 - a3);
    let [b4, b5, b6, b7] = cross(multiply(a4, a5, COS[8], COS[24]), multiply(a6, a7, -COS[24], COS[8]));
    [
        a0 + a2,
        Lanes::ZERO - b4,
        combine(b6, b7, COS[16], COS[16]),
        Lanes::ZERO - combine(b2, b3, COS[16], COS[16]),
        combine(b2, b3, COS[16], -COS[16]),
        Lanes::ZERO - combine(b6, b7, COS[16], -COS[16]),
        b5,
        Lanes::ZERO - (a1 + a3),
    ]
}

#[inline(always)]
fn adst16(x: [Lanes; 16]) -> [Lanes; 16] {
    let [a0, a1, a8, a9] = cross(
        multiply(x[15], x[0], COS[1], COS[31]),
        multiply(x[7], x[8], COS[17], COS[15]),
    );
    let [a2, a3, a10, a11] = cross(
        multiply(x[13], x[2], COS[5], COS[27]),
        multiply(x[5], x[10], COS[21], COS[11]),
    );
    let [a4, a5, a12, a13] = cross(
        multiply(x[11], x[4], COS[9], COS[23]),
        multiply(x[3], x[12], COS[25], COS[7]),
    );
    let [a6, a7, a14, a15] = cross(
        multiply(x[9], x[6], COS[13], COS[19]),
        multiply(x[1], x[14], COS[29], COS[3]),
    );

    let (b0, b1, b2, b3) = (a0 + a4, a1 + a5, a2 + a6, a3 + a7);
    let (b4, b5, b6, b7) = (a0 - a4, a1 - a5, a2 - a6, a3 - a7);
    let [b8, b9, b12, b13] = cross(multiply(a8, a9, COS[4], COS[28]), multiply(a12, a13, -COS[28], COS[4]));
    let [b10, b11, b14, b15] = cross(
        multiply(a10, a11, COS[20], COS[12]),
        multiply(a14, a15, -COS[12], COS[20]),
    );

    let (c2, c3, c10, c11) = (b0 - b2, b1 - b3, b8 - b10, b9 - b11);
    let [c4, c5, c6, c7] = cross(multiply(b4, b5, COS[8], COS[24]), multiply(b6, b7, -COS[24], COS[8]));
    let [c12, c13, c14, c15] = cross(
        multiply(b12, b13, COS[8], COS[24]),
        multiply(b14, b15, -COS[24], COS[8]),
    );
    // The signs are inside the products, because they change how the halves are rounded.
    [
        b0 + b2,
        Lanes::ZERO - (b8 + b10),
        c12,
        Lanes::ZERO - c4,
        combine(c6, c7, COS[16], COS[16]),
        combine(c14, c15, -COS[16], -COS[16]),
        combine(c10, c11, COS[16], COS[16]),
        combine(c2, c3, -COS[16], -COS[16]),
        combine(c2, c3, COS[16], -COS[16]),
        combine(c10, c11, -COS[16], COS[16]),
        combine(c14, c15, COS[16], -COS[16]),
        combine(c6, c7, -COS[16], COS[16]),
        c5,
        Lanes::ZERO - c13,
        b9 + b11,
        Lanes::ZERO - (b1 + b3),
    ]
}

/// Transforms 4x4 coefficients and adds the result to the samples.
#[inline(always)]
fn add4(
    coefs: &[i32],
    out: &mut [u8],
    stride: usize,
    rows: impl Fn([Lanes; 4]) -> [Lanes; 4],
    columns: impl Fn([Lanes; 4]) -> [Lanes; 4],
) {
    let [top, bottom] = [load_narrow(coefs), load_narrow(&coefs[8..])];
    let halves = |pair: Lanes| cast::<Lanes, [u64; 2]>(pair).map(|half| cast::<[u64; 2], Lanes>([half, 0]));
    let ([x0, x1], [x2, x3]) = (halves(top), halves(bottom));
    let residual = columns(swap4(rows(swap4([x0, x1, x2, x3]))));
    for (out, residual) in rows_mut(out, stride, 4).zip(residual) {
        add_row::<4>(out, (residual + Lanes::splat(8)) >> 4);
    }
}

/// How the sum of the residual and of half a unit keeps 16 bits.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Rounding {
    Wrapping,
    Saturating,
}

/// Transforms the first rows, which are at most `V::LANES * out.len()`. This gives the values of each of these groups of
/// rows, with the rows and the columns of the square blocks swapped.
#[inline(always)]
pub fn transform_rows<V: Vector, const N: usize>(
    source: V::Source,
    coefs: &[i32],
    out: &mut [[V; N]],
    rows: impl Fn([V; N]) -> [V; N],
) {
    for (coefs, out) in coefs.chunks_exact(V::LANES * N).zip(out) {
        let mut lines = [V::zeros(source); N];
        for (x, block) in lines.chunks_exact_mut(V::LANES).enumerate() {
            for (line, coefs) in block.iter_mut().zip(coefs.chunks_exact(N)) {
                *line = V::load_narrow(source, &coefs[V::LANES * x..]);
            }
            V::swap(block);
        }
        *out = rows(lines);
        for block in out.chunks_exact_mut(V::LANES) {
            V::swap(block);
        }
    }
}

/// Transforms coefficients and adds the result to the samples. Only the first rows, up to `row_count`, have
/// coefficients. `GROUPS` is `N / 8`.
#[inline(always)]
fn add<const N: usize, const GROUPS: usize, const SHIFT: i32>(
    coefs: &[i32],
    row_count: usize,
    out: &mut [u8],
    stride: usize,
    rounding: Rounding,
    rows: impl Fn([Lanes; N]) -> [Lanes; N],
    columns: impl Fn([Lanes; N]) -> [Lanes; N],
) {
    let mut swapped = [[Lanes::ZERO; N]; GROUPS];
    transform_rows((), coefs, &mut swapped[..row_count.div_ceil(8)], rows);
    let half = Lanes::splat(1 << (SHIFT - 1));
    for x in (0..N).step_by(8) {
        let mut lines = [Lanes::ZERO; N];
        for (block, swapped) in lines.chunks_exact_mut(8).zip(&swapped) {
            block.copy_from_slice(&swapped[x..][..8]);
        }
        for (out, residual) in rows_mut(out, stride, N).zip(columns(lines)) {
            let rounded = match rounding {
                Rounding::Wrapping => residual + half,
                Rounding::Saturating => residual.saturating_add(half),
            };
            add_row::<8>(&mut out[x..], rounded >> SHIFT);
        }
    }
}

/// Functions for each type of a transform size.
macro_rules! by_type {
    ($tx_type:expr, $dct:ident, $adst:ident, |$rows:ident, $columns:ident| $transform:expr) => {{
        macro_rules! with {
            ($a:expr, $b:expr) => {{
                let ($rows, $columns) = ($a, $b);
                $transform
            }};
        }
        match $tx_type {
            ADST_DCT => with!($dct, $adst),
            DCT_ADST => with!($adst, $dct),
            ADST_ADST => with!($adst, $adst),
            _ => with!($dct, $dct),
        }
    }};
}

/// Transforms the coefficients of a block of `4 << tx_size` by as many samples, and adds the result to the samples. Only
/// the first rows, up to `row_count`, have coefficients.
fn add_transform(coefs: &[i32], tx_size: u8, tx_type: u8, row_count: usize, out: &mut [u8], stride: usize) {
    use Rounding::{Saturating, Wrapping};
    match tx_size {
        0 => by_type!(tx_type, dct4, adst4, |rows, columns| add4(
            coefs, out, stride, rows, columns
        )),
        1 => {
            // libvpx has two functions, which do not round in the same way.
            let rounding = if tx_type == DCT_DCT { Wrapping } else { Saturating };
            by_type!(tx_type, dct8, adst8, |rows, columns| {
                add::<8, 1, 5>(coefs, row_count, out, stride, rounding, rows, columns)
            });
        }
        2 if tx_type == DCT_DCT => {
            if let Some(avx2) = Avx2::detect() {
                avx2.run(AddDct16(AddDct {
                    coefs,
                    row_count,
                    out,
                    stride,
                }));
            } else {
                add::<16, 2, 6>(coefs, row_count, out, stride, Saturating, dct16, dct16);
            }
        }
        2 => by_type!(tx_type, dct16, adst16, |rows, columns| {
            add::<16, 2, 6>(coefs, row_count, out, stride, Saturating, rows, columns)
        }),
        _ => {
            if let Some(avx2) = Avx2::detect() {
                avx2.run(AddDct32(AddDct {
                    coefs,
                    row_count,
                    out,
                    stride,
                }));
            } else {
                add::<32, 4, 6>(coefs, row_count, out, stride, Saturating, dct32, dct32);
            }
        }
    }
}

/// Adds the result of a transform that only has the first coefficient to a block of `size` by `size` samples.
fn add_flat(dc: i32, size: usize, shift: u32, out: &mut [u8], stride: usize) {
    // Unlike the others, this coefficient wraps around.
    let scale = |value: i32| (value * COS[16] + (1 << 13)) >> 14;
    let residual = (scale(scale(i32::from(dc as i16))) + (1 << (shift - 1))) >> shift;
    let residual = Lanes::splat(residual as i16);
    for row in rows_mut(out, stride, size) {
        if size == 4 {
            add_row::<4>(row, residual);
        } else {
            for samples in row[..size].chunks_exact_mut(8) {
                add_row::<8>(samples, residual);
            }
        }
    }
}

/// Inverse Walsh-Hadamard transform of a lossless block that only has the first coefficient.
fn add_flat_walsh_hadamard(dc: i32, out: &mut [u8], stride: usize) {
    let transform = |value: i32| [value - (value >> 1), value >> 1, value >> 1, value >> 1];
    let columns = transform(dc >> 2).map(transform);
    for (y, out) in rows_mut(out, stride, 4).enumerate() {
        for (sample, column) in out.iter_mut().zip(&columns) {
            *sample = (i32::from(*sample) + column[y]).clamp(0, 255) as u8;
        }
    }
}

/// Inverse Walsh-Hadamard transform of the other lossless blocks.
fn add_walsh_hadamard(coefs: &[i32], out: &mut [u8], stride: usize) {
    fn transform([a, c, d, b]: [i16; 4]) -> [i16; 4] {
        let (a, d) = (a.wrapping_add(c), d.wrapping_sub(b));
        let half = ((i32::from(a) - i32::from(d)) >> 1) as i16;
        let (b, c) = (half.wrapping_sub(b), half.wrapping_sub(c));
        [a.wrapping_sub(b), b, c, d.wrapping_add(c)]
    }
    let mut lines = [[0i16; 4]; 4];
    for (line, coefs) in lines.iter_mut().zip(coefs.chunks_exact(4)) {
        let limited = |i: usize| coefs[i].clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
        *line = transform([0, 1, 2, 3].map(|i| limited(i) >> 2));
    }
    let columns = [0, 1, 2, 3].map(|x| transform(lines.map(|line| line[x])));
    for (y, out) in rows_mut(out, stride, 4).enumerate() {
        let mut residual = [0; 8];
        for (value, column) in residual.iter_mut().zip(&columns) {
            *value = column[y];
        }
        add_row::<4>(out, Lanes::new(residual));
    }
}

#[cfg(test)]
mod tests {
    use md5::{Digest, Md5};

    use super::super::tables::{scan, TX_16X16};
    use super::*;

    const STRIDE: usize = 40;

    /// Transforms made-up blocks, most of which need more than 16 bits, and gives a checksum of the samples.
    fn checksum(tx_size: u8, tx_type: u8, is_lossless: bool) -> String {
        let mut seed = 0x9e37_79b9u32;
        let mut random = |limit: u32| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            (seed >> 8) % limit
        };
        let size = 4usize << tx_size;
        let mut samples = Vec::new();
        for i in 0..500 {
            // libvpx has functions for blocks with few coefficients.
            let end = [1, 2, 10, 12, 34, 38, 135, 1024][i % 8].min(size * size);
            let amplitude = [300, 3000, 12_000, 32_767, 60_000][random(5) as usize];
            let mut coefs = vec![0; size * size];
            for &position in &scan(tx_size, tx_type)[..end] {
                coefs[usize::from(position)] = match random(4) {
                    0 => amplitude,
                    1 => -amplitude,
                    2 => random(2 * amplitude as u32) as i32 - amplitude,
                    _ => 1,
                };
            }
            let rows = coefs.chunks(size).rposition(|row| row.iter().any(|&coef| coef != 0));
            let rows = rows.expect("there is a coefficient") + 1;
            let mut bytes: Vec<u8> = (0..STRIDE * size).map(|_| random(256) as u8).collect();
            let residual = Residual {
                coefs: &coefs,
                tx_size,
                tx_type,
                is_lossless,
                end,
                rows,
            };
            add_residual(&residual, &mut bytes, STRIDE);
            samples.extend(bytes);
        }
        format!("{:x}", Md5::digest(samples))
    }

    /// The checksums come from the SSE2 and SSSE3 functions of libvpx 1.10.0.
    #[test]
    fn overflows_are_those_of_libvpx() {
        let expected = [
            (0, 0, false, "26d998ac92c4a5d0c0e3ac451629990f"),
            (0, 1, false, "423f7d3a5e1a8bdcd94fed77406ff41b"),
            (0, 2, false, "63d69e541b7484b49aff66325c8788fd"),
            (0, 3, false, "b6b0221c9a3a841cb2b21e813954c64c"),
            (1, 0, false, "9c9640720948fa889acedb3127014c0c"),
            (1, 1, false, "de9e71f841297dbe409165294526593e"),
            (1, 2, false, "ab2c65d3da47ef51aca5587a32a4fef6"),
            (1, 3, false, "f30db726e497191ee5da4dd76fa41bad"),
            (2, 0, false, "5b564bd662239dc0b8f82863d47affc0"),
            (2, 1, false, "5b434f369427399fa8d1db3c809be0f5"),
            (2, 2, false, "4f332224f3d15b60e71845dfbfff5cf6"),
            (2, 3, false, "3f812c7bf63ec95561e93a1b13574cee"),
            (3, 0, false, "40f981ac9d39c99358c74f60340bb79d"),
            (0, 0, true, "6216d8c16381100b4b35e1b6d2de82e5"),
        ];
        for (tx_size, tx_type, lossless, expected) in expected {
            let result = checksum(tx_size, tx_type, lossless);
            assert_eq!(result, expected, "size {tx_size} type {tx_type} lossless {lossless}");
        }
    }

    #[test]
    fn the_width_of_the_vectors_does_not_change_the_result() {
        fn check<const N: usize, const GROUPS: usize>(tx_size: u8, dct: impl Fn([Lanes; N]) -> [Lanes; N] + Copy) {
            let mut seed = 0x9e37_79b9u32;
            let mut random = || {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                seed
            };
            for i in 0..40 * N {
                let row_count = i % N + 1;
                let mut coefs = vec![0; N * N];
                for coef in &mut coefs[..row_count * N] {
                    // From nearly no coefficients to many that need more than 16 bits.
                    *coef = if random() >> 28 <= i as u32 / 64 {
                        random() as i32 >> (14 + i % 13)
                    } else {
                        0
                    };
                }
                let before: Vec<u8> = (0..STRIDE * N).map(|_| (random() >> 24) as u8).collect();
                let (mut wide, mut narrow) = (before.clone(), before);
                add_transform(&coefs, tx_size, DCT_DCT, row_count, &mut wide, STRIDE);
                add::<N, GROUPS, 6>(&coefs, row_count, &mut narrow, STRIDE, Rounding::Saturating, dct, dct);
                assert!(wide == narrow, "{N}x{N}, {row_count} rows, block {i}");
            }
        }
        check::<16, 2>(2, dct16);
        check::<32, 4>(3, dct32);
    }

    /// A block that libvpx coded, with two columns that go beyond 16 bits.
    #[test]
    fn coded_block_is_reconstructed_like_libvpx() {
        let mut coefs = [0; 256];
        let levels = [-10, -4, -2, -2, -2, -2, -3, -8, 7, 2, 1, 1, 1, 1];
        for (coef, level) in coefs[128..].iter_mut().zip(levels) {
            *coef = level * 1369;
        }
        let mut samples = [128u8; 256];
        let residual = Residual {
            coefs: &coefs,
            tx_size: TX_16X16,
            tx_type: DCT_ADST,
            is_lossless: false,
            end: 214,
            rows: 9,
        };
        add_residual(&residual, &mut samples, 16);
        let expected = [116, 0, 0, 148, 107, 0, 255, 129, 131, 255, 0, 130, 148, 0, 0, 144];
        assert_eq!(samples[..16], expected);
    }
}
