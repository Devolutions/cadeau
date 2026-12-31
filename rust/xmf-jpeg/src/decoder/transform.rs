//! Pixels of the blocks, from their coefficients: the accurate transform of libjpeg.
//!
//! The numbers of 16 bits wrap like those of the SSE2 code of libjpeg-turbo, for the damaged files whose coefficients
//! are too large.

use wide::{i16x8, i32x4, u8x16};

use crate::decoder::entropy::Block;
use crate::simd::{narrow_i32, unpack_i16, unpack_i32, unpack_u8};

/// Number of bits after the point in the constants.
const CONST_BITS: i32 = 13;
/// Number of bits after the point between the two passes.
const PASS1_BITS: i32 = 2;

/// The first coefficients of a file, before this position, are in the first four rows and columns.
const CORNER: usize = 10;

// Products of cosines and square roots.
const F_0_298: i16 = 2446;
const F_0_390: i16 = 3196;
const F_0_541: i16 = 4433;
const F_0_765: i16 = 6270;
const F_0_899: i16 = 7373;
const F_1_175: i16 = 9633;
const F_1_501: i16 = 12299;
const F_1_847: i16 = 15137;
const F_1_961: i16 = 16069;
const F_2_053: i16 = 16819;
const F_2_562: i16 = 20995;
const F_3_072: i16 = 25172;

/// Two halves of eight numbers of 32 bits.
#[derive(Clone, Copy)]
struct Wide(i32x4, i32x4);

impl Wide {
    /// Returns `a * x + b * y` for the pairs that [`unpack_i16`] gives.
    #[inline(always)]
    fn dot(pairs: (i16x8, i16x8), x: i16, y: i16) -> Self {
        let factors = i16x8::new([x, y, x, y, x, y, x, y]);
        Self(pairs.0.dot(factors), pairs.1.dot(factors))
    }

    #[inline(always)]
    fn from_i16(values: i16x8) -> Self {
        let (low, high) = unpack_i16(i16x8::default(), values);
        let widen = |values: i16x8| bytemuck::cast::<_, i32x4>(values) >> (16 - CONST_BITS);
        Self(widen(low), widen(high))
    }

    #[inline(always)]
    fn add(self, other: Self) -> Self {
        Self(self.0 + other.0, self.1 + other.1)
    }

    #[inline(always)]
    fn sub(self, other: Self) -> Self {
        Self(self.0 - other.0, self.1 - other.1)
    }

    #[inline(always)]
    fn narrow<const SHIFT: i32>(self) -> i16x8 {
        narrow_i32(self.0 >> SHIFT, self.1 >> SHIFT)
    }
}

/// Transforms the columns.
#[inline(always)]
fn transform<const SHIFT: i32>(x: [i16x8; 8]) -> [i16x8; 8] {
    let pairs = unpack_i16(x[2], x[6]);
    let even_3 = Wide::dot(pairs, F_0_541 + F_0_765, F_0_541);
    let even_2 = Wide::dot(pairs, F_0_541, F_0_541 - F_1_847);
    let rounding = i32x4::splat(1 << (SHIFT - 1));
    let rounding = Wide(rounding, rounding);
    let even_0 = Wide::from_i16(x[0] + x[4]).add(rounding);
    let even_1 = Wide::from_i16(x[0] - x[4]).add(rounding);
    let sums = [
        even_0.add(even_3),
        even_1.add(even_2),
        even_1.sub(even_2),
        even_0.sub(even_3),
    ];

    let pairs = unpack_i16(x[7] + x[3], x[5] + x[1]);
    let z3 = Wide::dot(pairs, F_1_175 - F_1_961, F_1_175);
    let z4 = Wide::dot(pairs, F_1_175, F_1_175 - F_0_390);
    let pairs = unpack_i16(x[7], x[1]);
    let odd_3 = Wide::dot(pairs, F_0_298 - F_0_899, -F_0_899).add(z3);
    let odd_0 = Wide::dot(pairs, -F_0_899, F_1_501 - F_0_899).add(z4);
    let pairs = unpack_i16(x[5], x[3]);
    let odd_2 = Wide::dot(pairs, F_2_053 - F_2_562, -F_2_562).add(z4);
    let odd_1 = Wide::dot(pairs, -F_2_562, F_3_072 - F_2_562).add(z3);

    [
        sums[0].add(odd_0).narrow::<SHIFT>(),
        sums[1].add(odd_1).narrow::<SHIFT>(),
        sums[2].add(odd_2).narrow::<SHIFT>(),
        sums[3].add(odd_3).narrow::<SHIFT>(),
        sums[3].sub(odd_3).narrow::<SHIFT>(),
        sums[2].sub(odd_2).narrow::<SHIFT>(),
        sums[1].sub(odd_1).narrow::<SHIFT>(),
        sums[0].sub(odd_0).narrow::<SHIFT>(),
    ]
}

/// Same as [`transform`] when the last four rows are zeros.
#[inline(always)]
fn transform_first<const SHIFT: i32>(x: [i16x8; 4]) -> [i16x8; 8] {
    let pairs = unpack_i16(x[2], i16x8::default());
    let even_3 = Wide::dot(pairs, F_0_541 + F_0_765, 0);
    let even_2 = Wide::dot(pairs, F_0_541, 0);
    let rounding = i32x4::splat(1 << (SHIFT - 1));
    let even_0 = Wide::from_i16(x[0]).add(Wide(rounding, rounding));
    let sums = [
        even_0.add(even_3),
        even_0.add(even_2),
        even_0.sub(even_2),
        even_0.sub(even_3),
    ];

    let pairs = unpack_i16(x[3], x[1]);
    let odd = [
        Wide::dot(pairs, F_1_175, F_1_175 - F_0_390 + F_1_501 - F_0_899),
        Wide::dot(pairs, F_1_175 - F_1_961 + F_3_072 - F_2_562, F_1_175),
        Wide::dot(pairs, F_1_175 - F_2_562, F_1_175 - F_0_390),
        Wide::dot(pairs, F_1_175 - F_1_961, F_1_175 - F_0_899),
    ];

    [
        sums[0].add(odd[0]).narrow::<SHIFT>(),
        sums[1].add(odd[1]).narrow::<SHIFT>(),
        sums[2].add(odd[2]).narrow::<SHIFT>(),
        sums[3].add(odd[3]).narrow::<SHIFT>(),
        sums[3].sub(odd[3]).narrow::<SHIFT>(),
        sums[2].sub(odd[2]).narrow::<SHIFT>(),
        sums[1].sub(odd[1]).narrow::<SHIFT>(),
        sums[0].sub(odd[0]).narrow::<SHIFT>(),
    ]
}

#[inline(always)]
fn unpack_i64(a: i16x8, b: i16x8) -> [i16x8; 2] {
    let (a, b): ([i64; 2], [i64; 2]) = (bytemuck::cast(a), bytemuck::cast(b));
    [bytemuck::cast([a[0], b[0]]), bytemuck::cast([a[1], b[1]])]
}

/// Returns the first four columns.
#[inline(always)]
fn transpose_first(x: [i16x8; 8]) -> [i16x8; 4] {
    let (a0, _) = unpack_i16(x[0], x[1]);
    let (a1, _) = unpack_i16(x[2], x[3]);
    let (a2, _) = unpack_i16(x[4], x[5]);
    let (a3, _) = unpack_i16(x[6], x[7]);
    let ((b0, b1), (b2, b3)) = (unpack_i32(a0, a1), unpack_i32(a2, a3));
    let ([c0, c1], [c2, c3]) = (unpack_i64(b0, b2), unpack_i64(b1, b3));
    [c0, c1, c2, c3]
}

/// Swaps the rows and the columns.
#[inline(always)]
fn transpose(x: [i16x8; 8]) -> [i16x8; 8] {
    let (a0, a1) = unpack_i16(x[0], x[1]);
    let (a2, a3) = unpack_i16(x[2], x[3]);
    let (a4, a5) = unpack_i16(x[4], x[5]);
    let (a6, a7) = unpack_i16(x[6], x[7]);
    let (b0, b1) = unpack_i32(a0, a2);
    let (b2, b3) = unpack_i32(a1, a3);
    let (b4, b5) = unpack_i32(a4, a6);
    let (b6, b7) = unpack_i32(a5, a7);
    let ([c0, c1], [c2, c3]) = (unpack_i64(b0, b4), unpack_i64(b1, b5));
    let ([c4, c5], [c6, c7]) = (unpack_i64(b2, b6), unpack_i64(b3, b7));
    [c0, c1, c2, c3, c4, c5, c6, c7]
}

/// Writes the pixels of a block, whose rows are `stride` bytes apart in `out`.
///
/// `last` is the position of the last coefficient that is not zero, in the order of the file.
pub(super) fn inverse(block: &Block, quant: &Block, last: usize, out: &mut [u8], stride: usize) {
    if last == 0 {
        let first = block[0].wrapping_mul(quant[0]) << PASS1_BITS;
        let pixel = ((i32::from(first) + 16) >> 5) + 128;
        let pixels = [pixel.clamp(0, 255) as u8; 8];
        for row in out.chunks_mut(stride).take(8) {
            row[..8].copy_from_slice(&pixels);
        }
        return;
    }

    let (blocks, quants): (&[[i16; 8]; 8], &[[i16; 8]; 8]) = (bytemuck::cast_ref(block), bytemuck::cast_ref(quant));
    let row = |i: usize| i16x8::new(blocks[i]) * i16x8::new(quants[i]);
    let columns = if last < CORNER {
        let rows = [row(0), row(1), row(2), row(3)];
        let columns = transpose_first(transform_first::<{ CONST_BITS - PASS1_BITS }>(rows));
        transform_first::<{ CONST_BITS + PASS1_BITS + 3 }>(columns)
    } else {
        let columns = transpose(transform::<{ CONST_BITS - PASS1_BITS }>(core::array::from_fn(row)));
        transform::<{ CONST_BITS + PASS1_BITS + 3 }>(columns)
    };

    let center = i16x8::splat(128);
    let columns = columns.map(|column| column.saturating_add(center));
    let (a0, a1) = unpack_u8(
        u8x16::narrow_i16x8(columns[0], columns[2]),
        u8x16::narrow_i16x8(columns[1], columns[3]),
    );
    let (a2, a3) = unpack_u8(
        u8x16::narrow_i16x8(columns[4], columns[6]),
        u8x16::narrow_i16x8(columns[5], columns[7]),
    );
    let (b0, b1) = unpack_i16(bytemuck::cast(a0), bytemuck::cast(a1));
    let (b2, b3) = unpack_i16(bytemuck::cast(a2), bytemuck::cast(a3));
    let ((c0, c1), (c2, c3)) = (unpack_i32(b0, b2), unpack_i32(b1, b3));
    for (rows, two_rows) in out.chunks_mut(stride * 2).zip([c0, c1, c2, c3]) {
        let [first, second]: [[u8; 8]; 2] = bytemuck::cast(two_rows);
        rows[..8].copy_from_slice(&first);
        rows[stride..stride + 8].copy_from_slice(&second);
    }
}

/// Returns the position of the last coefficient to consider in [`inverse`], for a block that is known otherwise.
pub(super) fn last_position(block: &Block) -> usize {
    let is_used = |row: &[i16]| row.iter().fold(0, |bits, &value| bits | value) != 0;
    if is_used(&block[1..8]) || block[8..].chunks_exact(8).any(is_used) {
        63
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The C code of libjpeg, with numbers of 32 bits.
    fn expected(block: &Block, quant: &Block) -> [u8; 64] {
        fn transform(x: [i32; 8], shift: i32) -> [i32; 8] {
            let [f_0_298, f_0_390, f_0_541, f_0_765, f_0_899, f_1_175] =
                [F_0_298, F_0_390, F_0_541, F_0_765, F_0_899, F_1_175].map(i32::from);
            let [f_1_501, f_1_847, f_1_961, f_2_053, f_2_562, f_3_072] =
                [F_1_501, F_1_847, F_1_961, F_2_053, F_2_562, F_3_072].map(i32::from);
            let z1 = (x[2] + x[6]) * f_0_541;
            let even = [z1 - x[6] * f_1_847, z1 + x[2] * f_0_765];
            let sums = [(x[0] + x[4]) << CONST_BITS, (x[0] - x[4]) << CONST_BITS];
            let sums = [
                sums[0] + even[1],
                sums[1] + even[0],
                sums[1] - even[0],
                sums[0] - even[1],
            ];
            let z5 = (x[7] + x[3] + x[5] + x[1]) * f_1_175;
            let z1 = -(x[7] + x[1]) * f_0_899;
            let z2 = -(x[5] + x[3]) * f_2_562;
            let z3 = z5 - (x[7] + x[3]) * f_1_961;
            let z4 = z5 - (x[5] + x[1]) * f_0_390;
            let odd = [
                x[1] * f_1_501 + z1 + z4,
                x[3] * f_3_072 + z2 + z3,
                x[5] * f_2_053 + z2 + z4,
                x[7] * f_0_298 + z1 + z3,
            ];
            core::array::from_fn(|i| {
                let value = if i < 4 {
                    sums[i] + odd[i]
                } else {
                    sums[7 - i] - odd[7 - i]
                };
                (value + (1 << (shift - 1))) >> shift
            })
        }
        let mut values = [[0; 8]; 8];
        for x in 0..8 {
            let column = core::array::from_fn(|y| i32::from(block[y * 8 + x]) * i32::from(quant[y * 8 + x]));
            for (row, value) in values.iter_mut().zip(transform(column, CONST_BITS - PASS1_BITS)) {
                row[x] = value;
            }
        }
        let mut pixels = [0; 64];
        for (pixels, row) in pixels.chunks_exact_mut(8).zip(values) {
            for (pixel, value) in pixels.iter_mut().zip(transform(row, CONST_BITS + PASS1_BITS + 3)) {
                *pixel = (value + 128).clamp(0, 255) as u8;
            }
        }
        pixels
    }

    #[test]
    fn pixels_are_those_of_the_reference() {
        let mut seed = 1u32;
        let mut random = |end: u32| {
            seed = seed.wrapping_mul(0x915f_77f5).wrapping_add(0x3c6e_f35f);
            ((u64::from(seed) * u64::from(end)) >> 32) as i16
        };
        for i in 0..20000 {
            let quant: Block = core::array::from_fn(|_| 1 + random(16));
            let mut block = [0; 64];
            let count = i % 65;
            let mut last = 0;
            for (position, &index) in crate::decoder::markers::NATURAL_ORDER[..count].iter().enumerate() {
                let value = (random(101) - 50) / (1 + position as i16 / 4);
                block[usize::from(index)] = value;
                if value != 0 {
                    last = position;
                }
            }
            let expected = expected(&block, &quant);
            for last in [last, last_position(&block), 63] {
                let mut pixels = [0; 7 * 11 + 8];
                inverse(&block, &quant, last, &mut pixels, 11);
                for (row, expected) in pixels.chunks(11).zip(expected.chunks_exact(8)) {
                    assert_eq!(&row[..8], expected);
                }
            }
        }
    }
}
