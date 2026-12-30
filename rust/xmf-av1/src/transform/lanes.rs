//! Vectors for the transforms: 16 bits are enough when the samples have 8 bits.

use bytemuck::cast;
use wide::{i16x8, i32x4, i32x8};

/// Scale of the factors.
const FACTOR_BITS: i32 = 12;

/// Limits of the values between two steps of a transform.
#[derive(Debug, Clone, Copy)]
pub struct Range {
    min: i32,
    max: i32,
}

impl Range {
    pub fn new(bits: u32) -> Self {
        Self {
            min: -1 << (bits - 1),
            max: (1 << (bits - 1)) - 1,
        }
    }
}

/// Eight values, of which each comes from another row or column.
pub trait Lanes: Copy {
    const ZERO: Self;

    fn from_array(values: [i32; 8]) -> Self;
    fn to_array(self) -> [i32; 8];

    /// The sum and the difference, within the range: `H()` in the specification.
    fn sum_and_difference(self, other: Self, range: Range) -> [Self; 2];

    /// `a * cos - b * sin` and `a * sin + b * cos`, without the scale of the factors: `B()` in the specification.
    fn rotate(a: Self, b: Self, cos: i32, sin: i32) -> [Self; 2];

    /// Multiplies by a factor and removes its scale, then divides by `1 << shift`. Both round, and the result is limited.
    fn scale(self, factor: i32, shift: u32, range: Range) -> Self;

    fn negate(self) -> Self;

    /// Divides by `1 << shift` with rounding, and limits the result.
    fn round_shift(self, shift: u32, range: Range) -> Self;

    /// The sum of products, without the scale of the factors.
    fn combine(values: [Self; 4], factors: [i32; 4]) -> Self;

    /// Swaps the rows and the columns.
    fn transpose(rows: [Self; 8]) -> [Self; 8];
}

impl Lanes for i32x8 {
    const ZERO: Self = Self::ZERO;

    #[inline(always)]
    fn from_array(values: [i32; 8]) -> Self {
        Self::new(values)
    }

    #[inline(always)]
    fn to_array(self) -> [i32; 8] {
        self.to_array()
    }

    #[inline(always)]
    fn sum_and_difference(self, other: Self, range: Range) -> [Self; 2] {
        [limit(self + other, range), limit(self - other, range)]
    }

    #[inline(always)]
    fn rotate(a: Self, b: Self, cos: i32, sin: i32) -> [Self; 2] {
        let (cos, sin) = (Self::splat(cos), Self::splat(sin));
        [
            divide(a * cos - b * sin, FACTOR_BITS),
            divide(a * sin + b * cos, FACTOR_BITS),
        ]
    }

    #[inline(always)]
    fn scale(self, factor: i32, shift: u32, range: Range) -> Self {
        limit(
            divide(divide(self * Self::splat(factor), FACTOR_BITS), shift as i32),
            range,
        )
    }

    #[inline(always)]
    fn negate(self) -> Self {
        Self::ZERO - self
    }

    #[inline(always)]
    fn round_shift(self, shift: u32, range: Range) -> Self {
        limit(divide(self, shift as i32), range)
    }

    #[inline(always)]
    fn combine(values: [Self; 4], factors: [i32; 4]) -> Self {
        let [a, b, c, d] = values;
        let [by_a, by_b, by_c, by_d] = factors.map(Self::splat);
        divide(a * by_a + b * by_b + c * by_c + d * by_d, FACTOR_BITS)
    }

    #[inline(always)]
    fn transpose(rows: [Self; 8]) -> [Self; 8] {
        Self::transpose(rows)
    }
}

/// `Round2()`
#[inline(always)]
fn divide(values: i32x8, shift: i32) -> i32x8 {
    (values + i32x8::splat((1 << shift) >> 1)) >> shift
}

#[inline(always)]
fn limit(values: i32x8, range: Range) -> i32x8 {
    values.max(i32x8::splat(range.min)).min(i32x8::splat(range.max))
}

/// All the ranges have 16 bits.
impl Lanes for i16x8 {
    const ZERO: Self = Self::ZERO;

    #[inline(always)]
    fn from_array(values: [i32; 8]) -> Self {
        Self::from_i32x8_saturate(i32x8::new(values))
    }

    #[inline(always)]
    fn to_array(self) -> [i32; 8] {
        i32x8::from_i16x8(self).to_array()
    }

    #[inline(always)]
    fn sum_and_difference(self, other: Self, _range: Range) -> [Self; 2] {
        [self.saturating_add(other), self.saturating_sub(other)]
    }

    #[inline(always)]
    fn rotate(a: Self, b: Self, cos: i32, sin: i32) -> [Self; 2] {
        let pairs = interleave(a, b);
        [narrow(dot(pairs, cos, -sin), 0), narrow(dot(pairs, sin, cos), 0)]
    }

    #[inline(always)]
    fn scale(self, factor: i32, shift: u32, _range: Range) -> Self {
        // The factor can have more than 16 bits when it is doubled, so it is cut in two.
        let half = factor >> 1;
        narrow(dot(interleave(self, self), half, factor - half), shift as i32)
    }

    #[inline(always)]
    fn negate(self) -> Self {
        Self::ZERO.saturating_sub(self)
    }

    #[inline(always)]
    fn round_shift(self, shift: u32, _range: Range) -> Self {
        // This does not overflow, unlike adding half of the divisor first.
        match shift {
            0 => self,
            1 => (self >> 1) + (self & Self::ONE),
            _ => ((self >> (shift as i32 - 1)) + Self::ONE) >> 1,
        }
    }

    #[inline(always)]
    fn combine(values: [Self; 4], factors: [i32; 4]) -> Self {
        let first = dot(interleave(values[0], values[1]), factors[0], factors[1]);
        let last = dot(interleave(values[2], values[3]), factors[2], factors[3]);
        narrow([first[0] + last[0], first[1] + last[1]], 0)
    }

    #[inline(always)]
    fn transpose(rows: [Self; 8]) -> [Self; 8] {
        Self::transpose(rows)
    }
}

/// Alternates the lanes: those of the first halves, then those of the last halves.
#[inline(always)]
fn interleave(a: i16x8, b: i16x8) -> [i16x8; 2] {
    // The compiler sees that this only interleaves.
    let widen = |values: i16x8| -> [i32x4; 2] { cast(i32x8::from_u16x8(cast(values))) };
    let ([a0, a1], [b0, b1]) = (widen(a), widen(b));
    [cast(a0 | b0 << 16), cast(a1 | b1 << 16)]
}

/// `a * by_a + b * by_b` for interleaved values.
#[inline(always)]
fn dot(pairs: [i16x8; 2], by_a: i32, by_b: i32) -> [i32x4; 2] {
    let (a, b) = (by_a as i16, by_b as i16);
    let factors = i16x8::new([a, b, a, b, a, b, a, b]);
    pairs.map(|pairs| pairs.dot(factors))
}

/// Removes the scale of the factors, then divides by `1 << shift`. Both round. The result is limited to 16 bits.
#[inline(always)]
fn narrow(values: [i32x4; 2], shift: i32) -> i16x8 {
    let round = |values: i32x4, shift: i32| (values + i32x4::splat((1 << shift) >> 1)) >> shift;
    let values = values.map(|values| round(round(values, FACTOR_BITS), shift));
    i16x8::from_i32x8_saturate(cast(values))
}
