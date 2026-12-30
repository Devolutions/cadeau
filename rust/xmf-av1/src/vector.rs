//! Vectors of eight 16-bit values, which are the base of the predictions and of the filters.

use bytemuck::cast;
use wide::{i16x8, i32x4, i32x8};

/// Alternates the lanes: those of the first halves, then those of the last halves.
#[inline(always)]
pub fn interleave(a: i16x8, b: i16x8) -> [i16x8; 2] {
    // The compiler sees that this only interleaves.
    let widen = |values: i16x8| -> [i32x4; 2] { cast(i32x8::from_u16x8(cast(values))) };
    let ([a0, a1], [b0, b1]) = (widen(a), widen(b));
    [cast(a0 | b0 << 16), cast(a1 | b1 << 16)]
}

/// `a * by_a + b * by_b` for interleaved values. The factors must have 16 bits.
#[inline(always)]
pub fn dot(pairs: [i16x8; 2], by_a: i32, by_b: i32) -> [i32x4; 2] {
    let (a, b) = (by_a as i16, by_b as i16);
    let factors = i16x8::new([a, b, a, b, a, b, a, b]);
    pairs.map(|pairs| pairs.dot(factors))
}

/// Limits the values to 16 bits.
#[inline(always)]
pub fn pack(values: [i32x4; 2]) -> i16x8 {
    i16x8::from_i32x8_saturate(cast(values))
}

/// The first eight values.
#[inline(always)]
pub fn load(values: &[i16]) -> i16x8 {
    values.first_chunk().map_or(i16x8::ZERO, |values| i16x8::new(*values))
}

/// The first four values.
#[inline(always)]
pub fn load_wide(values: &[i32]) -> i32x4 {
    values.first_chunk().map_or(i32x4::ZERO, |values| i32x4::new(*values))
}

/// Divides by a power of two, and rounds.
#[inline(always)]
pub fn round(values: i32x4, bits: i32) -> i32x4 {
    (values + i32x4::splat((1 << bits) >> 1)) >> bits
}

/// `a` in the first four lanes, and `b` in the last ones.
#[inline(always)]
pub fn halves(a: i16, b: i16) -> i16x8 {
    i16x8::new([a, a, a, a, b, b, b, b])
}

/// Absolute differences. They must have 16 bits.
#[inline(always)]
pub fn difference(a: i16x8, b: i16x8) -> i16x8 {
    (a - b).max(b - a)
}

#[inline(always)]
pub fn clamp(values: i16x8, least: i16x8, most: i16x8) -> i16x8 {
    values.max(least).min(most)
}

/// Moves the lanes up by `N`, from 0 to 7. Returns the lanes that stay, then those that go to a second vector.
#[inline(always)]
pub fn move_up<const N: usize>(values: i16x8) -> [i16x8; 2] {
    let lanes = values.to_array();
    let mut moved = [0; 16];
    moved[N..N + 8].copy_from_slice(&lanes);
    cast(moved)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lanes_have_the_right_order() {
        let (a, b) = (
            i16x8::new([0, 1, 2, 3, 4, 5, 6, 7]),
            i16x8::new([10, 11, 12, 13, 14, 15, 16, -17]),
        );
        let [low, high] = interleave(a, b);
        assert_eq!(low.to_array(), [0, 10, 1, 11, 2, 12, 3, 13]);
        assert_eq!(high.to_array(), [4, 14, 5, 15, 6, 16, 7, -17]);
        assert_eq!(pack(dot([low, high], 3, -2)), a * 3 - b * 2);
        assert_eq!(halves(1, 2).to_array(), [1, 1, 1, 1, 2, 2, 2, 2]);
        let [low, high] = move_up::<3>(a);
        assert_eq!(low.to_array(), [0, 0, 0, 0, 1, 2, 3, 4]);
        assert_eq!(high.to_array(), [5, 6, 7, 0, 0, 0, 0, 0]);
    }
}
