//! From the coefficients of the transforms to the levels of the stream, and back.

use bytemuck::cast;
use wide::{f32x8, i16x8, i32x4, i32x8, u16x8, CmpGt};

use crate::tables::quantizer::{ac_step, dc_step};
use crate::tables::scan::scan;
use crate::transform::forward::MAX_COEFS;
use crate::types::{TxClass, TxSize, TxType};

const LANES: usize = 8;

/// The index 0 is for blocks without loss, which this encoder does not have.
pub const MIN_INDEX: u8 = 1;

/// Quantizer of a plane.
#[derive(Debug, Clone, Copy)]
pub struct Quantizer {
    /// Steps of the first coefficient, and of the others.
    steps: [u16; 2],
    /// What to add before a level is rounded down, in 1/64 of a step.
    rounding: u32,
}

/// Levels of a transform, and the coefficients that the decoder makes of them. Both are stored one column after the
/// other.
#[derive(Debug, Clone)]
pub struct Quantized {
    pub levels: [i32; MAX_COEFS],
    pub coefs: [i32; MAX_COEFS],
}

/// Which levels are not 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LevelRange {
    /// Number of coefficients up to the last one that is not 0, in the order of the stream. 0 when there is none.
    pub count: usize,
    /// The rows from this one only have zeros.
    pub rows: usize,
}

impl Default for Quantized {
    fn default() -> Self {
        Self {
            levels: [0; MAX_COEFS],
            coefs: [0; MAX_COEFS],
        }
    }
}

impl Quantizer {
    /// `index` is the one of the frame or of the block. `rounding` is in 1/64: 32 rounds to the closest level, and less
    /// gives more zeros.
    pub fn new(index: u8, rounding: u32) -> Self {
        debug_assert!(index >= MIN_INDEX && rounding <= 32);
        let index = index.into();
        Self {
            steps: [dc_step(index, 8), ac_step(index, 8)],
            rounding,
        }
    }

    /// Step of all coefficients but the first one. A sample has an error of about 1/8 of it.
    pub fn step(&self) -> u16 {
        self.steps[1]
    }

    /// Residuals have no levels when the largest value that their coefficients can have, before the scale of 16, is not
    /// larger than this.
    pub fn zero_limit(&self) -> u32 {
        let step = u32::from(self.steps[0].min(self.steps[1]));
        (step * (64 - self.rounding) / 64).saturating_sub(1) / 16
    }

    /// Returns the squared error of some coefficients, in 1/256 of the squared step.
    pub fn error(&self, size: TxSize, coefs: &[i16], quantized: &[i32]) -> u32 {
        let step = f32::from(self.steps[1] >> coef_shift(size));
        let mut sums = f32x8::ZERO;
        for (coefs, quantized) in coefs.chunks_exact(LANES).zip(quantized.chunks_exact(LANES)) {
            let coefs = i16x8::new(coefs.try_into().expect("the group has 8 coefficients"));
            let quantized = i32x8::new(quantized.try_into().expect("the group has 8 coefficients"));
            let error = (i32x8::from_i16x8(coefs) - quantized).round_float();
            sums += error * error;
        }
        (sums.reduce_add() * (256.0 / (step * step))) as u32
    }

    /// Quantizes the coefficients of a transform.
    pub fn quantize(&self, size: TxSize, kind: TxType, coefs: &[i16], out: &mut Quantized) -> LevelRange {
        let (width_log2, height_log2) = (size.coded_width_log2(), size.coded_height_log2());
        let height = 1 << height_log2;
        let count = 1 << (width_log2 + height_log2);
        let shift = coef_shift(size);
        let steps = self.steps.map(u32::from);
        // `1 / step` with as many bits as possible, and the rounding in the scale of the coefficients.
        let precision = steps[0].ilog2();
        let factors = steps.map(|step| (((1 << (16 + precision)) + step / 2) / step).min(0xFFFF) as u16);
        let level_shift = precision - shift;
        let roundings = steps.map(|step| ((step * self.rounding / 64) >> shift) as i16);
        // The first vector also has the first coefficient.
        let first = |values: [i16; 2]| {
            let mut lanes = [values[1]; LANES];
            lanes[0] = values[0];
            i16x8::new(lanes)
        };
        let step_lanes = self.steps.map(|step| step as i16);
        let factor_lanes = factors.map(|factor| factor as i16);

        // Groups of 8 coefficients that are not all 0. Columns of 4 have two in a group.
        let mut last_group = None;
        let mut row_groups = 0u32;
        for (group, coefs) in coefs[..count].chunks_exact(LANES).enumerate() {
            let is_first = group == 0;
            let lanes = |values: [i16; 2]| {
                if is_first {
                    first(values)
                } else {
                    i16x8::splat(values[1])
                }
            };
            let start = group * LANES;
            let levels = out.levels[start..]
                .first_chunk_mut::<LANES>()
                .expect("the group is inside");
            let dequantized = out.coefs[start..]
                .first_chunk_mut::<LANES>()
                .expect("the group is inside");
            let coefs = i16x8::new(coefs.try_into().expect("the group has 8 coefficients"));
            let sizes = coefs.abs().saturating_add(lanes(roundings));
            let level: i16x8 = high_product(sizes, lanes(factor_lanes)) >> level_shift;
            if level.cmp_gt(i16x8::ZERO).none() {
                *levels = [0; LANES];
                *dequantized = [0; LANES];
                continue;
            }
            last_group = Some(group);
            row_groups |= 1 << (group % (height / LANES).max(1));
            let sign = coefs >> 15;
            *levels = cast(widen_signed((level ^ sign) - sign));
            // The product has up to 24 bits before the shift.
            let steps = lanes(step_lanes);
            let products = widen(level * steps, high_product(level, steps));
            let signs = widen_signed(sign);
            *dequantized = cast([0, 1].map(|half: usize| {
                // -32768 is allowed, but not 32768.
                let limit = i32x4::splat(0x7FFF) - signs[half];
                let value = i32x4::min(products[half] >> shift, limit);
                (value ^ signs[half]) - signs[half]
            }));
        }
        let Some(last_group) = last_group else {
            return LevelRange::default();
        };

        // Limits of the levels that are not 0, to look for the last one from there.
        let last_column = (last_group * LANES + LANES - 1) >> height_log2;
        let last_row = if height < LANES {
            height - 1
        } else {
            row_groups.ilog2() as usize * LANES + LANES - 1
        };
        let class = kind.class();
        let bound = match class {
            TxClass::TwoDimensions => {
                let diagonal = last_column + last_row + 1;
                diagonal * (diagonal + 1) / 2
            }
            TxClass::Vertical => (last_row + 1) << width_log2,
            TxClass::Horizontal => (last_column + 1) << height_log2,
        };
        let scan = &scan(size, class)[..bound.min(count)];
        LevelRange {
            count: self.trim(scan, coefs, shift, out),
            rows: last_row + 1,
        }
    }
}

impl Quantizer {
    /// Removes the last levels when they take more bits than what they are worth. Returns the number of coefficients up
    /// to the last level that stays.
    fn trim(&self, scan: &[u16], coefs: &[i16], shift: u32, out: &mut Quantized) -> usize {
        /// Squared error that is worth one bit, in 1/64 of the squared step.
        const BIT_WORTH: i32 = 4;
        /// Bits of a level of 1 and of its sign, and 1/64 of those of each zero before it.
        const LEVEL_BITS: i32 = 5;
        const ZERO_BITS: i32 = 26;

        let mut count = scan.len();
        loop {
            let before = |end: usize| {
                let last = scan[..end]
                    .iter()
                    .rposition(|position| out.levels[usize::from(*position)] != 0);
                last.map_or(0, |last| last + 1)
            };
            count = before(count);
            if count == 0 {
                return 0;
            }
            let position = usize::from(scan[count - 1]);
            if out.levels[position].abs() > 1 {
                return count;
            }
            let zeros = (count - 1 - before(count - 1)) as i32;
            // How much the error grows without this level: `c² - (c - step)²`, in 1/64 of the squared step.
            let step = i32::from(self.steps[usize::from(position > 0)]);
            let ratio = ((i32::from(coefs[position]).abs() << shift) * 64) / step;
            let worth = 2 * ratio - 64;
            if worth * 64 >= BIT_WORTH * (LEVEL_BITS * 64 + ZERO_BITS * zeros) {
                return count;
            }
            (out.levels[position], out.coefs[position]) = (0, 0);
            count -= 1;
        }
    }
}

/// `dqDenom`: large transforms have smaller coefficients.
fn coef_shift(size: TxSize) -> u32 {
    match size.width_log2() + size.height_log2() {
        0..=8 => 0,
        9 | 10 => 1,
        _ => 2,
    }
}

/// The 16 high bits of the products of values without sign.
#[inline(always)]
fn high_product(a: i16x8, b: i16x8) -> i16x8 {
    cast(u16x8::mul_keep_high(cast(a), cast(b)))
}

/// Makes values of 32 bits from their halves.
#[inline(always)]
fn widen(low: i16x8, high: i16x8) -> [i32x4; 2] {
    // The compiler sees that this only interleaves.
    let unsigned = |values: i16x8| -> [i32x4; 2] { cast(i32x8::from_u16x8(cast(values))) };
    let ([a0, a1], [b0, b1]) = (unsigned(low), unsigned(high));
    [a0 | b0 << 16, a1 | b1 << 16]
}

#[inline(always)]
fn widen_signed(values: i16x8) -> [i32x4; 2] {
    cast(i32x8::from_i16x8(values))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_is_in_squared_steps() {
        for (index, size) in [(1, TxSize::T4x4), (60, TxSize::T8x8), (255, TxSize::T32x32)] {
            let quantizer = Quantizer::new(index, 32);
            let step = i32::from(quantizer.steps[1] >> coef_shift(size));
            let quantized = [0, step, -step, 0, 3 * step, 0, 0, 0].repeat(2);
            let mut coefs: Vec<i16> = quantized.iter().map(|coef| *coef as i16).collect();
            assert_eq!(quantizer.error(size, &coefs, &quantized), 0);
            coefs[0] = (step / 2) as i16;
            coefs[9] = 0;
            // A quarter and a whole one. The half of an odd step is rounded.
            let error = quantizer.error(size, &coefs, &quantized);
            assert!((300..=320).contains(&error), "{index}: {error}");
        }
    }

    #[test]
    fn levels_are_those_of_a_division() {
        let mut number = 0x1234_5678u32;
        let mut next = || {
            number ^= number << 13;
            number ^= number >> 17;
            number ^= number << 5;
            number >> 8
        };
        let mut out = Quantized::default();
        for index in (MIN_INDEX..=255).step_by(5) {
            for (&size, kind) in TxSize::ALL.iter().zip(
                [TxType::DctDct, TxType::VerticalDct, TxType::HorizontalDct]
                    .into_iter()
                    .cycle(),
            ) {
                let rounding = next() % 33;
                let quantizer = Quantizer::new(index, rounding);
                let count = 1 << (size.coded_width_log2() + size.coded_height_log2());
                let limit = 1 << (next() % 15 + 1);
                let density = 1 + next() % 40;
                let coefs: Vec<i16> = (0..count)
                    .map(|_| {
                        let coef = (next() % (2 * limit)) as i32 - limit as i32;
                        if next() % density == 0 {
                            coef as i16
                        } else {
                            0
                        }
                    })
                    .collect();
                let range = quantizer.quantize(size, kind, &coefs, &mut out);

                let scan = scan(size, kind.class());
                let is_trimmed = |position: usize| {
                    let mut after = scan[range.count..].iter();
                    after.any(|other| usize::from(*other) == position)
                };
                let shift = [0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 2, 2][size.width_log2() + size.height_log2()];
                for (position, coef) in coefs.iter().enumerate() {
                    let step = i32::from(quantizer.steps[usize::from(position > 0)]);
                    let exact = f64::from(coef.unsigned_abs()) * f64::from(1 << shift) / f64::from(step);
                    let expected = exact + f64::from(rounding) / 64.0;
                    let level = out.levels[position];
                    // Close to the boundary between two levels, any of them is right. The largest values are limited.
                    let mut error = expected - f64::from(level.abs());
                    // The last levels of 1 are removed when they are not worth their bits.
                    if (1.0..2.1).contains(&error) && level == 0 && is_trimmed(position) {
                        error -= 1.0;
                    }
                    let slack = 0.02 + exact * 0.0005 + f64::from(1 << shift) / f64::from(step);
                    assert!(
                        (-slack..1.0 + slack).contains(&error),
                        "{size:?} {index} {coef} {level} {expected}"
                    );
                    assert!(level == 0 || (level < 0) == (*coef < 0));
                    let value = (level.abs() * step) >> shift;
                    let expected = if level < 0 { -value } else { value };
                    assert_eq!(out.coefs[position], expected.clamp(-0x8000, 0x7FFF));
                }
                let last = scan
                    .iter()
                    .rposition(|position| out.levels[usize::from(*position)] != 0);
                assert_eq!(range.count, last.map_or(0, |last| last + 1));
                let height = 1 << size.coded_height_log2();
                let is_used = |position: usize| out.levels[position] != 0 && position % height >= range.rows;
                assert!(!(0..count).any(is_used));
            }
        }
    }
}
