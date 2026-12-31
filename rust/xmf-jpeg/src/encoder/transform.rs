//! Coefficients of the blocks, from their samples: the accurate transform of libjpeg.

use bytemuck::Zeroable;
use wide::{i16x8, i32x4, i8x16, u16x8, u8x16, CmpEq};

use crate::dct::*;
use crate::simd::{unpack_i16, unpack_u8};

/// Coefficients in rows, from the lowest frequencies.
pub(super) type Block = [i16; 64];

/// What divides the coefficients, which are eight times too large.
///
/// The quotients are rounded to the nearest number.
pub(super) struct Divisors {
    corrections: [u16x8; 8],
    reciprocals: [u16x8; 8],
    scales: [u16x8; 8],
}

impl Divisors {
    pub(super) fn new(quant: &[u8; 64]) -> Self {
        let [mut corrections, mut reciprocals, mut scales] = [[0u16; 64]; 3];
        for (i, &quant) in quant.iter().enumerate() {
            let divisor = u32::from(quant) * 8;
            let mut bits = 16 + divisor.ilog2();
            let (mut reciprocal, rest) = ((1 << bits) / divisor, (1 << bits) % divisor);
            let mut correction = divisor / 2;
            if rest == 0 {
                // The divisor is a power of two, and its reciprocal has one bit too many.
                reciprocal >>= 1;
                bits -= 1;
            } else if rest <= divisor / 2 {
                correction += 1;
            } else {
                reciprocal += 1;
            }
            corrections[i] = correction as u16;
            reciprocals[i] = reciprocal as u16;
            scales[i] = 1 << (32 - bits);
        }
        Self {
            corrections: bytemuck::cast(corrections),
            reciprocals: bytemuck::cast(reciprocals),
            scales: bytemuck::cast(scales),
        }
    }

    #[inline(always)]
    fn divide(&self, i: usize, values: i16x8) -> i16x8 {
        let sign = values >> 15;
        let positive: u16x8 = bytemuck::cast((values ^ sign) - sign);
        let quotients = (positive + self.corrections[i])
            .mul_keep_high(self.reciprocals[i])
            .mul_keep_high(self.scales[i]);
        (bytemuck::cast::<_, i16x8>(quotients) ^ sign) - sign
    }
}

/// Transforms the columns. The second pass removes the bits that the first one adds.
#[inline(always)]
fn transform<const SHIFT: i32>(x: [i16x8; 8]) -> [i16x8; 8] {
    let sums = [x[0] + x[7], x[1] + x[6], x[2] + x[5], x[3] + x[4]];
    let [x7, x6, x5, x4] = [x[0] - x[7], x[1] - x[6], x[2] - x[5], x[3] - x[4]];
    let (even_0, even_3) = (sums[0] + sums[3], sums[0] - sums[3]);
    let (even_1, even_2) = (sums[1] + sums[2], sums[1] - sums[2]);
    let scale = |value: i16x8| {
        if SHIFT < CONST_BITS {
            value << PASS1_BITS
        } else {
            (value + i16x8::splat(1 << (PASS1_BITS - 1))) >> PASS1_BITS
        }
    };

    let rounding = i32x4::splat(1 << (SHIFT - 1));
    let rounding = Wide(rounding, rounding);
    let pairs = unpack_i16(even_3, even_2);
    let y2 = Wide::dot(pairs, F_0_541 + F_0_765, F_0_541).add(rounding);
    let y6 = Wide::dot(pairs, F_0_541, F_0_541 - F_1_847).add(rounding);

    let pairs = unpack_i16(x4 + x6, x5 + x7);
    let z3 = Wide::dot(pairs, F_1_175 - F_1_961, F_1_175).add(rounding);
    let z4 = Wide::dot(pairs, F_1_175, F_1_175 - F_0_390).add(rounding);
    let pairs = unpack_i16(x4, x7);
    let y7 = Wide::dot(pairs, F_0_298 - F_0_899, -F_0_899).add(z3);
    let y1 = Wide::dot(pairs, -F_0_899, F_1_501 - F_0_899).add(z4);
    let pairs = unpack_i16(x5, x6);
    let y5 = Wide::dot(pairs, F_2_053 - F_2_562, -F_2_562).add(z4);
    let y3 = Wide::dot(pairs, -F_2_562, F_3_072 - F_2_562).add(z3);

    [
        scale(even_0 + even_1),
        y1.narrow::<SHIFT>(),
        y2.narrow::<SHIFT>(),
        y3.narrow::<SHIFT>(),
        scale(even_0 - even_1),
        y5.narrow::<SHIFT>(),
        y6.narrow::<SHIFT>(),
        y7.narrow::<SHIFT>(),
    ]
}

/// Returns the coefficients of a block, whose rows are `stride` bytes apart in `samples`.
///
/// The bits of the second number are set for the coefficients that are not zero.
#[inline(always)]
pub(super) fn forward(samples: &[u8], stride: usize, divisors: &Divisors) -> (Block, u64) {
    let rows: [[u8; 8]; 8] = core::array::from_fn(|y| {
        let mut row = [0; 8];
        row.copy_from_slice(&samples[y * stride..][..8]);
        row
    });
    // Screens have many blocks of one color.
    let numbers = rows.map(u64::from_ne_bytes);
    let color = u64::from(rows[0][0]) * (u64::MAX / 0xff);
    if numbers.iter().fold(0, |bits, row| bits | (row ^ color)) == 0 {
        let first = (i16::from(rows[0][0]) - 128) * 64;
        let first = divisors.divide(0, i16x8::splat(first)).to_array()[0];
        let mut block = [0; 64];
        block[0] = first;
        return (block, u64::from(first != 0));
    }

    let zero = u8x16::default();
    let rows = rows.map(|row| {
        let row: u8x16 = bytemuck::cast([row, [0; 8]]);
        bytemuck::cast::<_, i16x8>(unpack_u8(row, zero).0) - i16x8::splat(128)
    });
    let columns = transform::<{ CONST_BITS - PASS1_BITS }>(transpose(rows));
    let rows = transform::<{ CONST_BITS + PASS1_BITS }>(transpose(columns));

    let mut block = [i16x8::zeroed(); 8];
    let mut used = 0;
    for i in 0..4 {
        let first = divisors.divide(2 * i, rows[2 * i]);
        let second = divisors.divide(2 * i + 1, rows[2 * i + 1]);
        let unused = i8x16::from_i16x16_saturate(bytemuck::cast([first, second])).cmp_eq(i8x16::default());
        used |= u64::from(!unused.move_mask() as u16) << (16 * i);
        block[2 * i] = first;
        block[2 * i + 1] = second;
    }
    (bytemuck::cast(block), used)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The C code of libjpeg, with numbers of 32 bits.
    fn expected(samples: &[u8], quant: &[u8; 64]) -> Block {
        fn transform(x: [i32; 8], is_second: bool) -> [i32; 8] {
            let [f_0_298, f_0_390, f_0_541, f_0_765, f_0_899, f_1_175] =
                [F_0_298, F_0_390, F_0_541, F_0_765, F_0_899, F_1_175].map(i32::from);
            let [f_1_501, f_1_847, f_1_961, f_2_053, f_2_562, f_3_072] =
                [F_1_501, F_1_847, F_1_961, F_2_053, F_2_562, F_3_072].map(i32::from);
            let sums: [i32; 4] = core::array::from_fn(|i| x[i] + x[7 - i]);
            let [x7, x6, x5, x4] = core::array::from_fn(|i| x[i] - x[7 - i]);
            let [t10, t13] = [sums[0] + sums[3], sums[0] - sums[3]];
            let [t11, t12] = [sums[1] + sums[2], sums[1] - sums[2]];
            let z1 = (t12 + t13) * f_0_541;
            let z5 = (x4 + x6 + x5 + x7) * f_1_175;
            let z3 = z5 - (x4 + x6) * f_1_961;
            let z4 = z5 - (x5 + x7) * f_0_390;
            let (z6, z7) = (-(x4 + x7) * f_0_899, -(x5 + x6) * f_2_562);
            let shift = CONST_BITS + if is_second { PASS1_BITS } else { -PASS1_BITS };
            let descale = |value: i32| (value + (1 << (shift - 1))) >> shift;
            let scale = |value: i32| if is_second { (value + 2) >> 2 } else { value << 2 };
            [
                scale(t10 + t11),
                descale(x7 * f_1_501 + z6 + z4),
                descale(z1 + t13 * f_0_765),
                descale(x6 * f_3_072 + z7 + z3),
                scale(t10 - t11),
                descale(x5 * f_2_053 + z7 + z4),
                descale(z1 - t12 * f_1_847),
                descale(x4 * f_0_298 + z6 + z3),
            ]
        }
        let rows: [[i32; 8]; 8] =
            core::array::from_fn(|y| transform(core::array::from_fn(|x| i32::from(samples[y * 11 + x]) - 128), false));
        let columns: [[i32; 8]; 8] = core::array::from_fn(|x| transform(core::array::from_fn(|y| rows[y][x]), true));
        core::array::from_fn(|i| {
            let (value, divisor) = (columns[i % 8][i / 8], i32::from(quant[i]) * 8);
            (value.signum() * ((value.abs() + divisor / 2) / divisor)) as i16
        })
    }

    #[test]
    fn coefficients_are_those_of_the_reference() {
        let mut seed = 1u32;
        let mut random = |end: u32| {
            seed = seed.wrapping_mul(0x915f_77f5).wrapping_add(0x3c6e_f35f);
            ((u64::from(seed) * u64::from(end)) >> 32) as u8
        };
        for i in 0..20000 {
            let amplitude = [2, 20, 256][i % 3];
            let mut samples = [0; 7 * 11 + 8];
            samples.fill_with(|| match i % 4 {
                0 => 255 * random(2),
                1 => (i / 4) as u8,
                _ => random(amplitude),
            });
            let quant = core::array::from_fn(|_| 1 + random([1, 30, 255][i / 3 % 3]));
            let (block, used) = forward(&samples, 11, &Divisors::new(&quant));
            assert_eq!(block, expected(&samples, &quant));
            for (i, value) in block.into_iter().enumerate() {
                assert_eq!(value != 0, used >> i & 1 != 0);
            }
        }
    }

    #[test]
    fn all_quotients_are_rounded() {
        for quant in 1..=255u8 {
            let divisors = Divisors::new(&[quant; 64]);
            let divisor = i32::from(quant) * 8;
            for value in 0..=16384i16 {
                let quotient = divisors.divide(0, i16x8::splat(-value)).to_array()[0];
                assert_eq!(-i32::from(quotient), (i32::from(value) + divisor / 2) / divisor);
            }
        }
    }
}
