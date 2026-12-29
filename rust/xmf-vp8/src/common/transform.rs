//! Inverse transforms.
//!
//! The sums wrap at 16 bits, like those of the vectorized code of libvpx. Valid streams never do it, but damaged ones
//! then give the same pictures as libvpx.

use bytemuck::cast;
use wide::{i16x8, u8x16};

use crate::common::rows::{read_row, write_row};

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
pub(crate) fn transpose([r0, r1, r2, r3]: [Lanes; 4]) -> [Lanes; 4] {
    let ([even, _], [odd, _]) = (interleave(r0, r2), interleave(r1, r3));
    let [first, last] = interleave(even, odd);
    [first, upper_half(first), last, upper_half(last)]
}

/// Alternates the lanes of `a` and `b`: those of their first halves, then those of their last halves.
#[inline]
pub(crate) fn interleave(a: Lanes, b: Lanes) -> [Lanes; 2] {
    #[cfg(target_feature = "sse2")]
    let lanes = [
        cast(safe_arch::unpack_low_i16_m128i(cast(a), cast(b))),
        cast(safe_arch::unpack_high_i16_m128i(cast(a), cast(b))),
    ];
    #[cfg(not(target_feature = "sse2"))]
    let lanes = portable_interleave(a, b);
    lanes
}

#[cfg(any(test, not(target_feature = "sse2")))]
#[inline]
fn portable_interleave(a: Lanes, b: Lanes) -> [Lanes; 2] {
    let (a, b) = (a.to_array(), b.to_array());
    [0, 4].map(|first| {
        Lanes::new(core::array::from_fn(|i| {
            if i % 2 == 0 {
                a[first + i / 2]
            } else {
                b[first + i / 2]
            }
        }))
    })
}

/// Moves the last four lanes to the first ones.
#[inline]
fn upper_half(lanes: Lanes) -> Lanes {
    let [_, upper]: [[i16; 4]; 2] = cast(lanes);
    cast([upper; 2])
}

/// Adds the inverse DCT of `coeffs` to the 4x4 block at `position`.
#[inline]
pub(crate) fn idct_add(coeffs: &[i16; 16], samples: &mut [u8], position: usize, stride: usize) {
    let rows: [[i16; 4]; 4] = cast(*coeffs);
    let [mut first, other @ ..] = transpose(idct_1d(rows.map(|row| cast([row; 2]))));
    first += Lanes::splat(4);
    let residual = transpose(idct_1d([first, other[0], other[1], other[2]]));
    add_rows(residual.map(|row| row >> 3), samples, position, stride);
}

/// Same as [`idct_add`] when only the first coefficient is not zero.
#[inline]
pub(crate) fn idct_dc_add(dc: i16, samples: &mut [u8], position: usize, stride: usize) {
    add_rows([Lanes::splat(dc.wrapping_add(4) >> 3); 4], samples, position, stride);
}

#[inline]
fn add_rows(residual: [Lanes; 4], samples: &mut [u8], position: usize, stride: usize) {
    for (y, residual) in residual.into_iter().enumerate() {
        let position = position + y * stride;
        let row = u32::from_ne_bytes(read_row(samples, position));
        let sum = Lanes::from_u8x16_low(cast([row, 0, 0, 0])).saturating_add(residual);
        let [row, ..]: [[u8; 4]; 4] = cast(u8x16::narrow_i16x8(sum, sum));
        write_row(samples, position, &row);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lanes_are_interleaved() {
        let (a, b) = (
            Lanes::new([0, 1, 2, 3, 4, 5, 6, 7]),
            Lanes::new([10, 11, 12, 13, 14, 15, 16, 17]),
        );
        let expected = [[0, 10, 1, 11, 2, 12, 3, 13], [4, 14, 5, 15, 6, 16, 7, 17]];
        assert_eq!(interleave(a, b).map(Lanes::to_array), expected);
        assert_eq!(portable_interleave(a, b).map(Lanes::to_array), expected);
    }
}
