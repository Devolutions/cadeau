//! Inverse transforms.
//!
//! The sums wrap at 16 bits, like those of the vectorized code of libvpx. Valid streams never do it, but damaged ones
//! then give the same pictures as libvpx.

use bytemuck::cast;
use wide::{i16x8, u8x16};

/// `sqrt(2) * cos(pi / 8) - 1` in 1/65536.
const COS_MINUS_1: i32 = 20_091;
/// `sqrt(2) * sin(pi / 8)` in 1/65536.
const SIN: i32 = 35_468;

/// Four values, in the first lanes.
type Lanes = i16x8;

/// One dimension of the inverse DCT, on each lane.
#[inline]
fn idct_1d([i0, i1, i2, i3]: [Lanes; 4]) -> [Lanes; 4] {
    // Multiply by 1 more or 1 less than the constants, so that they fit in 16 bits.
    let mul_cos = |value: Lanes| value + Lanes::mul_keep_high(value, Lanes::splat(COS_MINUS_1 as i16));
    let mul_sin = |value: Lanes| value + Lanes::mul_keep_high(value, Lanes::splat((SIN - 0x1_0000) as i16));
    let (a, b) = (i0 + i2, i0 - i2);
    let c = mul_sin(i1) - mul_cos(i3);
    let d = mul_cos(i1) + mul_sin(i3);
    [a + d, b + c, b - c, a - d]
}

/// Transposes the first four lanes.
#[inline]
fn transpose(rows: [Lanes; 4]) -> [Lanes; 4] {
    let [r0, r1, r2, r3] = rows.map(Lanes::to_array);
    [0, 1, 2, 3].map(|x| Lanes::new([r0[x], r1[x], r2[x], r3[x], 0, 0, 0, 0]))
}

/// Adds the inverse DCT of `coeffs` to the 4x4 block at the start of `dst`.
#[inline]
pub(crate) fn idct_add(coeffs: &[i16; 16], dst: &mut [u8], stride: usize) {
    let c = coeffs;
    let rows = [0, 4, 8, 12].map(|y| Lanes::new([c[y], c[y + 1], c[y + 2], c[y + 3], 0, 0, 0, 0]));
    let [mut first, other @ ..] = transpose(idct_1d(rows));
    first += Lanes::splat(4);
    let residual = transpose(idct_1d([first, other[0], other[1], other[2]]));
    add_rows(residual.map(|row| row >> 3), dst, stride);
}

/// Same as [`idct_add`] when only the first coefficient is not zero.
#[inline]
pub(crate) fn idct_dc_add(dc: i16, dst: &mut [u8], stride: usize) {
    add_rows([Lanes::splat(dc.wrapping_add(4) >> 3); 4], dst, stride);
}

#[inline]
fn add_rows(residual: [Lanes; 4], dst: &mut [u8], stride: usize) {
    for (row, residual) in dst.chunks_mut(stride).zip(residual) {
        let samples = u32::from_ne_bytes([row[0], row[1], row[2], row[3]]);
        let samples = Lanes::from_u8x16_low(cast([samples, 0, 0, 0]));
        let sum = samples.saturating_add(residual);
        row[..4].copy_from_slice(&u8x16::narrow_i16x8(sum, sum).as_array_ref()[..4]);
    }
}

/// Inverse Walsh-Hadamard transform: gives the first coefficient of each luma block.
pub(crate) fn inverse_walsh(input: &[i16; 16]) -> [i16; 16] {
    let butterfly = |i: [i16; 4], rounding: i16| {
        let a = i[0].wrapping_add(rounding).wrapping_add(i[3]);
        let b = i[1].wrapping_add(i[2]);
        let c = i[1].wrapping_sub(i[2]);
        let d = i[0].wrapping_add(rounding).wrapping_sub(i[3]);
        [
            a.wrapping_add(b),
            c.wrapping_add(d),
            a.wrapping_sub(b),
            d.wrapping_sub(c),
        ]
    };
    let mut columns = [[0; 4]; 4];
    for (i, column) in columns.iter_mut().enumerate() {
        *column = butterfly([input[i], input[4 + i], input[8 + i], input[12 + i]], 0);
    }
    let mut output = [0; 16];
    for (y, row) in output.chunks_exact_mut(4).enumerate() {
        let sums = butterfly([columns[0][y], columns[1][y], columns[2][y], columns[3][y]], 3);
        for (value, sum) in row.iter_mut().zip(sums) {
            *value = sum >> 3;
        }
    }
    output
}

/// Same as [`inverse_walsh`] when only the first coefficient is not zero: the result is the same for all blocks.
pub(crate) fn inverse_walsh_dc(dc: i16) -> i16 {
    ((i32::from(dc) + 3) >> 3) as i16
}
