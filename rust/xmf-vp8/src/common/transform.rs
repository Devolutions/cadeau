//! Inverse transforms.
//!
//! The sums wrap at 16 bits, like those of the vectorized code of libvpx. Valid streams never do it, but damaged ones
//! then give the same pictures as libvpx.

use bytemuck::cast;
use wide::{i16x8, u8x16};

use crate::common::rows::{read_row, widen, widen_first, write_row};
#[cfg(target_feature = "simd128")]
use crate::common::simd128;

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
    #[cfg(target_feature = "simd128")]
    let lanes = simd128::interleave(a, b);
    #[cfg(not(any(target_feature = "sse2", target_feature = "simd128")))]
    let lanes = portable_interleave(a, b);
    lanes
}

#[cfg(any(test, not(any(target_feature = "sse2", target_feature = "simd128"))))]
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

/// Inverse DCT. The rows of the result are in the first four lanes.
#[inline]
fn idct(coeffs: &[i16; 16]) -> [Lanes; 4] {
    let rows: [[i16; 4]; 4] = cast(*coeffs);
    let [mut first, other @ ..] = transpose(idct_1d(rows.map(|row| cast([row; 2]))));
    first += Lanes::splat(4);
    transpose(idct_1d([first, other[0], other[1], other[2]])).map(|row| row >> 3)
}

/// Adds the inverse DCT of `coeffs` to the 4x4 block at `position`.
#[inline]
pub(crate) fn idct_add(coeffs: &[i16; 16], samples: &mut [u8], position: usize, stride: usize) {
    add_rows(idct(coeffs), samples, position, stride);
}

/// Returns the sum of a 4x4 block and of the inverse DCT of `coeffs`.
#[inline]
pub(crate) fn idct_sum(coeffs: &[i16; 16], block: [[u8; 4]; 4]) -> [[u8; 4]; 4] {
    let [r0, r1, r2, r3] = idct(coeffs).map(|row| cast::<_, [u64; 2]>(row)[0]);
    sum_of_rows([cast([r0, r1]), cast([r2, r3])], block)
}

/// Same as [`idct_sum`] when only the first coefficient is not zero.
#[inline]
pub(crate) fn idct_dc_sum(dc: i16, block: [[u8; 4]; 4]) -> [[u8; 4]; 4] {
    sum_of_rows([Lanes::splat(dc.wrapping_add(4) >> 3); 2], block)
}

/// Each half of the residual has two rows.
#[inline]
fn sum_of_rows(residual: [Lanes; 2], block: [[u8; 4]; 4]) -> [[u8; 4]; 4] {
    let [a, b] = widen(cast(block));
    cast(u8x16::narrow_i16x8(
        a.saturating_add(residual[0]),
        b.saturating_add(residual[1]),
    ))
}

/// Same as [`idct_add`] for two blocks side by side.
#[inline]
pub(crate) fn idct_add_pair(coeffs: [&[i16; 16]; 2], samples: &mut [u8], position: usize, stride: usize) {
    let [a, b]: [[u64; 4]; 2] = coeffs.map(|coeffs| cast(*coeffs));
    let rows = [0, 1, 2, 3].map(|i| cast([a[i], b[i]]));
    let [mut first, other @ ..] = transpose_pair(idct_1d(rows));
    first += Lanes::splat(4);
    let residual = transpose_pair(idct_1d([first, other[0], other[1], other[2]]));
    add_wide_rows(residual.map(|row| row >> 3), samples, position, stride);
}

/// Same as [`transpose`] for two blocks: one in the first four lanes, and one in the last ones.
#[inline]
fn transpose_pair([r0, r1, r2, r3]: [Lanes; 4]) -> [Lanes; 4] {
    let ([a_even, b_even], [a_odd, b_odd]) = (interleave(r0, r2), interleave(r1, r3));
    let ([a01, a23], [b01, b23]) = (interleave(a_even, a_odd), interleave(b_even, b_odd));
    let halves = |a: Lanes, b: Lanes| {
        let ([a0, a1], [b0, b1]): ([u64; 2], [u64; 2]) = (cast(a), cast(b));
        [cast([a0, b0]), cast([a1, b1])]
    };
    let ([c0, c1], [c2, c3]) = (halves(a01, b01), halves(a23, b23));
    [c0, c1, c2, c3]
}

/// Same as [`idct_dc_add`] for two blocks side by side.
#[inline]
pub(crate) fn idct_dc_add_pair(dcs: [i16; 2], samples: &mut [u8], position: usize, stride: usize) {
    let [a, b] = dcs.map(|dc| [dc.wrapping_add(4) >> 3; 4]);
    add_wide_rows([cast([a, b]); 4], samples, position, stride);
}

#[inline]
fn add_wide_rows(residual: [Lanes; 4], samples: &mut [u8], position: usize, stride: usize) {
    for (y, residual) in residual.into_iter().enumerate() {
        let position = position + y * stride;
        let row = u64::from_ne_bytes(read_row(samples, position));
        let sum = widen_first(cast([row, 0])).saturating_add(residual);
        let [row, _]: [[u8; 8]; 2] = cast(u8x16::narrow_i16x8(sum, sum));
        write_row(samples, position, &row);
    }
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
        let sum = widen_first(cast([row, 0, 0, 0])).saturating_add(residual);
        let [row, ..]: [[u8; 4]; 4] = cast(u8x16::narrow_i16x8(sum, sum));
        write_row(samples, position, &row);
    }
}

/// Inverse Walsh-Hadamard transform: gives the first coefficient of each luma block.
#[inline]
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

    #[test]
    fn pairs_of_blocks_are_added_like_single_blocks() {
        const STRIDE: usize = 9;
        let mut state = 5u32;
        let mut random = |end: u32| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 8) % end
        };
        for i in 0..2000 {
            // The last ones overflow.
            let range = [20, 600, 5000, 65536][i % 4];
            let mut block = || core::array::from_fn(|_| (random(range) as i32 - range as i32 / 2) as i16);
            let (a, b): ([i16; 16], [i16; 16]) = (block(), block());
            let before: [u8; 4 * STRIDE] = core::array::from_fn(|_| random(256) as u8);

            let (mut expected, mut samples) = (before, before);
            idct_add(&a, &mut expected, 0, STRIDE);
            idct_add(&b, &mut expected, 4, STRIDE);
            idct_add_pair([&a, &b], &mut samples, 0, STRIDE);
            assert_eq!(samples, expected, "{a:?} {b:?}");

            let (mut expected, mut samples) = (before, before);
            idct_dc_add(a[0], &mut expected, 0, STRIDE);
            idct_dc_add(b[0], &mut expected, 4, STRIDE);
            idct_dc_add_pair([a[0], b[0]], &mut samples, 0, STRIDE);
            assert_eq!(samples, expected, "{} {}", a[0], b[0]);
        }
    }
}
