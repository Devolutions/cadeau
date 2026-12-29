//! Forward transforms.

use bytemuck::cast;
use wide::{i16x8, i32x4, CmpEq};

use crate::common::transform::{interleave, transpose};

/// Multiplies the pairs of `a` and `b` by two constants, adds the products and `rounding`, and shifts the sums.
///
/// The sums have 32 bits, and the results fit in 16 bits.
#[inline]
fn rotate<const SHIFT: i32>(a: i16x8, b: i16x8, [x, y]: [i16; 2], rounding: i32) -> i16x8 {
    let by = i16x8::new([x, y, x, y, x, y, x, y]);
    let halves = interleave(a, b).map(|pairs| -> i32x4 { (pairs.dot(by) + i32x4::splat(rounding)) >> SHIFT });
    i16x8::from_i32x8_saturate(cast(halves))
}

/// First dimension of the DCT. Each lane is a row.
#[inline]
fn dct_rows([i0, i1, i2, i3]: [i16x8; 4]) -> [i16x8; 4] {
    let (a, b): (i16x8, i16x8) = ((i0 + i3) << 3, (i1 + i2) << 3);
    let (c, d): (i16x8, i16x8) = ((i1 - i2) << 3, (i0 - i3) << 3);
    [
        a + b,
        rotate::<12>(c, d, [2217, 5352], 14_500),
        a - b,
        rotate::<12>(c, d, [-5352, 2217], 7500),
    ]
}

/// Second dimension of the DCT. Each lane is a column.
#[inline]
fn dct_columns([i0, i1, i2, i3]: [i16x8; 4]) -> [i16x8; 4] {
    let (a, b, c, d) = (i0 + i3, i1 + i2, i1 - i2, i0 - i3);
    let is_not_zero = i16x8::ONE + d.cmp_eq(i16x8::ZERO);
    let rounding = i16x8::splat(7);
    [
        (a + b + rounding) >> 4,
        rotate::<16>(c, d, [2217, 5352], 12_000) + is_not_zero,
        (a - b + rounding) >> 4,
        rotate::<16>(c, d, [-5352, 2217], 51_000),
    ]
}

/// Coefficients of a 4x4 block, by rows. Each vector has two rows.
///
/// These are vectors rather than an array, because reading a vector just after writing its parts makes the processor wait.
pub(crate) type Coeffs = [i16x8; 2];

/// Forward DCT of the four 4x4 blocks of an 8x8 block, from its rows. The differences have at most 9 bits.
#[inline]
pub(crate) fn dct_8x8(residual: [i16x8; 8]) -> [Coeffs; 4] {
    let on_halves = |f: fn([i16x8; 4]) -> [i16x8; 4], [i0, i1, i2, i3, i4, i5, i6, i7]: [i16x8; 8]| {
        let ([o0, o1, o2, o3], [o4, o5, o6, o7]) = (f([i0, i1, i2, i3]), f([i4, i5, i6, i7]));
        [o0, o1, o2, o3, o4, o5, o6, o7]
    };
    let rows = i16x8::transpose(on_halves(dct_rows, i16x8::transpose(residual)));
    let rows: [[u64; 2]; 8] = cast(on_halves(dct_columns, rows));
    let two_rows = |y: usize, x: usize| cast([rows[y][x], rows[y + 1][x]]);
    [(0, 0), (0, 1), (4, 0), (4, 1)].map(|(y, x)| [two_rows(y, x), two_rows(y + 2, x)])
}

/// First coefficients of the DCT of the four 4x4 blocks of an 8x8 block, from its rows.
#[inline]
pub(crate) fn first_coeffs_8x8(residual: [i16x8; 8]) -> [i16; 4] {
    let [r0, r1, r2, r3, r4, r5, r6, r7] = residual;
    let sums = |rows: i16x8| -> [i16; 2] {
        let [a, b, c, d] = rows.dot(i16x8::ONE).to_array();
        [a + b, c + d].map(|sum| ((sum * 8 + 7) >> 4) as i16)
    };
    let ([a, b], [c, d]) = (sums(r0 + r1 + r2 + r3), sums(r4 + r5 + r6 + r7));
    [a, b, c, d]
}

/// Forward DCT of a 4x4 block.
#[inline]
pub(crate) fn dct(residual: Coeffs) -> Coeffs {
    let rows: [[u64; 2]; 2] = cast(residual);
    let [[r0, r1], [r2, r3]] = rows;
    let columns = dct_rows(transpose([r0, r1, r2, r3].map(|row| cast([row; 2]))));
    let [r0, r1, r2, r3] = dct_columns(transpose(columns)).map(|row| cast::<_, [u64; 2]>(row)[0]);
    [cast([r0, r1]), cast([r2, r3])]
}

/// Forward Walsh-Hadamard transform of the first coefficients of the luma blocks.
pub(crate) fn walsh(input: &[i16; 16]) -> [i16; 16] {
    let mut rows = [0i32; 16];
    for (input, output) in input.chunks_exact(4).zip(rows.chunks_exact_mut(4)) {
        let [i0, i1, i2, i3] = [0, 1, 2, 3].map(|i| i32::from(input[i]));
        let a = (i0 + i2) * 4;
        let b = (i0 - i2) * 4;
        let c = (i1 - i3) * 4;
        let d = (i1 + i3) * 4;
        output[0] = a + d + i32::from(a != 0);
        output[1] = b + c;
        output[2] = b - c;
        output[3] = a - d;
    }
    let mut coeffs = [0; 16];
    let round = |value: i32| ((value + i32::from(value < 0) + 3) >> 3) as i16;
    for i in 0..4 {
        let a = rows[i] + rows[8 + i];
        let b = rows[i] - rows[8 + i];
        let c = rows[4 + i] - rows[12 + i];
        let d = rows[4 + i] + rows[12 + i];
        coeffs[i] = round(a + d);
        coeffs[4 + i] = round(b + c);
        coeffs[8 + i] = round(b - c);
        coeffs[12 + i] = round(a - d);
    }
    coeffs
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::transform::{idct_add, inverse_walsh};

    /// Values between -`max` and `max`.
    fn noise(seed: u32, max: i16) -> [i16; 16] {
        core::array::from_fn(|i| {
            let value = (seed * 16 + i as u32).wrapping_mul(2_654_435_769) >> 16;
            (value % (2 * max as u32 + 1)) as i16 - max
        })
    }

    #[test]
    fn inverse_dct_gives_the_residual_back() {
        for seed in 0..1000 {
            let residual = noise(seed, 127);
            let mut pixels = [128; 16];
            idct_add(&cast(dct(cast(residual))), &mut pixels, 0, 4);
            for (pixel, residual) in pixels.into_iter().zip(residual) {
                assert!((i16::from(pixel) - 128 - residual).abs() <= 2);
            }
        }
    }

    #[test]
    fn four_blocks_are_transformed_like_one() {
        for seed in 0..1000 {
            let blocks = [0, 1, 2, 3].map(|block| noise(seed * 4 + block, 255));
            let rows = [0, 1, 2, 3, 4, 5, 6, 7]
                .map(|y| i16x8::new(core::array::from_fn(|x| blocks[y / 4 * 2 + x / 4][y % 4 * 4 + x % 4])));
            assert_eq!(dct_8x8(rows), blocks.map(|block| dct(cast(block))));
            assert_eq!(
                first_coeffs_8x8(rows),
                blocks.map(|block| dct(cast(block))[0].to_array()[0])
            );
        }
    }

    #[test]
    fn inverse_walsh_gives_the_input_back() {
        for seed in 0..1000 {
            let input = noise(seed, 2000);
            for (output, input) in inverse_walsh(&walsh(&input)).into_iter().zip(input) {
                assert!((output - input).abs() <= 2);
            }
        }
    }
}
