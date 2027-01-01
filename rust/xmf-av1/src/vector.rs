//! Vectors of eight 16-bit values, which are the base of the predictions and of the filters.

use bytemuck::cast;
use wide::{i16x8, i32x4, i32x8, u8x16};

#[cfg(target_feature = "simd128")]
use crate::simd128;

/// Alternates the lanes: those of the first halves, then those of the last halves.
#[inline(always)]
pub fn interleave(a: i16x8, b: i16x8) -> [i16x8; 2] {
    #[cfg(target_feature = "simd128")]
    let lanes = simd128::interleave(a, b);
    #[cfg(not(target_feature = "simd128"))]
    let lanes = {
        // The compiler sees that this only interleaves.
        let widen = |values: i16x8| -> [i32x4; 2] { cast(i32x8::from_u16x8(cast(values))) };
        let ([a0, a1], [b0, b1]) = (widen(a), widen(b));
        [cast(a0 | b0 << 16), cast(a1 | b1 << 16)]
    };
    lanes
}

/// The first eight samples, with 16 bits.
#[inline(always)]
pub fn widen_first(samples: u8x16) -> i16x8 {
    #[cfg(target_feature = "simd128")]
    let widened = simd128::widen_first(samples);
    #[cfg(not(target_feature = "simd128"))]
    let widened = i16x8::from_u8x16_low(samples);
    widened
}

/// The last eight samples, with 16 bits.
#[inline(always)]
pub fn widen_last(samples: u8x16) -> i16x8 {
    #[cfg(target_feature = "simd128")]
    let widened = simd128::widen_last(samples);
    #[cfg(not(target_feature = "simd128"))]
    let widened = i16x8::from_u8x16_high(samples);
    widened
}

/// The same values, with 32 bits.
#[inline(always)]
pub fn widen_signed(values: i16x8) -> [i32x4; 2] {
    #[cfg(target_feature = "simd128")]
    let widened = simd128::widen_signed(values);
    #[cfg(not(target_feature = "simd128"))]
    let widened = cast(i32x8::from_i16x8(values));
    widened
}

/// Swaps the rows and the columns.
#[inline(always)]
pub fn transpose4(rows: [i32x4; 4]) -> [i32x4; 4] {
    #[cfg(target_feature = "simd128")]
    let lines = simd128::transpose4(rows);
    #[cfg(not(target_feature = "simd128"))]
    let lines = i32x4::transpose(rows);
    lines
}

/// Swaps the rows and the columns.
#[inline(always)]
pub fn transpose8(rows: [i32x8; 8]) -> [i32x8; 8] {
    #[cfg(target_feature = "simd128")]
    let lines = {
        let [a, b, c, d, e, f, g, h]: [[i32x4; 2]; 8] = cast(rows);
        let [top, top_end] = [0, 1].map(|half| transpose4([a[half], b[half], c[half], d[half]]));
        let [bottom, bottom_end] = [0, 1].map(|half| transpose4([e[half], f[half], g[half], h[half]]));
        std::array::from_fn(|line| {
            let (top, bottom) = if line < 4 {
                (&top, &bottom)
            } else {
                (&top_end, &bottom_end)
            };
            cast([top[line & 3], bottom[line & 3]])
        })
    };
    #[cfg(not(target_feature = "simd128"))]
    let lines = i32x8::transpose(rows);
    lines
}

/// Sum of the lanes.
#[inline(always)]
pub fn total(values: i32x4) -> i32 {
    #[cfg(target_feature = "simd128")]
    let total = simd128::total(values);
    #[cfg(not(target_feature = "simd128"))]
    let total = values.reduce_add();
    total
}

/// `a * by_a + b * by_b` for interleaved values. The factors must have 16 bits.
#[inline(always)]
pub fn dot(pairs: [i16x8; 2], by_a: i32, by_b: i32) -> [i32x4; 2] {
    let factors: i16x8 = cast(i32x4::splat((by_a & 0xFFFF) | by_b << 16));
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
    // The same value in four lanes.
    let four = |value: i16| u64::from(value as u16) * 0x0001_0001_0001_0001;
    cast([four(a), four(b)])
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

    #[test]
    fn samples_and_values_are_widened() {
        let samples: [u8; 16] = std::array::from_fn(|i| (i * 17) as u8);
        let [first, last] = [widen_first(samples.into()), widen_last(samples.into())];
        assert_eq!([first.to_array(), last.to_array()].concat(), samples.map(i16::from));

        let values = [i16::MIN, -2, -1, 0, 1, 2, 300, i16::MAX];
        let widened: [i32; 8] = cast(widen_signed(values.into()));
        assert_eq!(widened, values.map(i32::from));
        assert_eq!(total(i32x4::new([1, -20, 300, 1 << 20])), (1 << 20) + 281);
    }

    #[test]
    fn transposing_swaps_rows_and_columns() {
        let rows = std::array::from_fn(|y| i32x4::new(std::array::from_fn(|x| (10 * y + x) as i32)));
        let lines = transpose4(rows);
        for (x, line) in lines.iter().enumerate() {
            assert_eq!(line.to_array(), std::array::from_fn(|y| (10 * y + x) as i32));
        }
        let rows = std::array::from_fn(|y| i32x8::new(std::array::from_fn(|x| (10 * y + x) as i32)));
        for (x, line) in transpose8(rows).iter().enumerate() {
            assert_eq!(line.to_array(), std::array::from_fn(|y| (10 * y + x) as i32));
        }
    }
}
