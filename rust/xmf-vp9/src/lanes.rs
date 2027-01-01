//! Vectors of 16-bit values, and the products of two of them.

use std::ops::{Add, Sub};

use bytemuck::cast;
#[cfg(any(test, not(target_feature = "simd128")))]
use wide::u64x2;
use wide::{i16x8, i32x4, i32x8, u8x16};

#[cfg(target_feature = "simd128")]
use crate::simd128;

/// Eight values of 32 bits.
#[derive(Clone, Copy)]
pub struct Sums([i32x4; 2]);

impl Sums {
    #[inline(always)]
    pub fn new(first: i32x4, last: i32x4) -> Self {
        Sums([first, last])
    }

    /// Adds half of `1 << SHIFT`, and removes this scale. The results must have 16 bits.
    #[inline(always)]
    pub fn round<const SHIFT: i32>(self) -> i16x8 {
        let round = i32x4::splat(1 << (SHIFT - 1));
        pack(self.0.map(|sums| (sums + round) >> SHIFT))
    }
}

impl Add for Sums {
    type Output = Self;
    #[inline(always)]
    fn add(self, other: Self) -> Self {
        Sums([self.0[0] + other.0[0], self.0[1] + other.0[1]])
    }
}

impl Sub for Sums {
    type Output = Self;
    #[inline(always)]
    fn sub(self, other: Self) -> Self {
        Sums([self.0[0] - other.0[0], self.0[1] - other.0[1]])
    }
}

/// Two vectors whose lanes are interleaved.
#[derive(Clone, Copy)]
pub struct Pairs([i16x8; 2]);

impl Pairs {
    #[inline(always)]
    pub fn new(a: i16x8, b: i16x8) -> Self {
        #[cfg(target_feature = "simd128")]
        let pairs = simd128::interleave(a, b);
        #[cfg(not(target_feature = "simd128"))]
        let pairs = {
            // The compiler sees that this only interleaves.
            let ([a0, a1], [b0, b1]) = (widen_unsigned(a), widen_unsigned(b));
            [cast(a0 | b0 << 16), cast(a1 | b1 << 16)]
        };
        Pairs(pairs)
    }

    /// The first four lanes of both vectors.
    #[inline(always)]
    pub fn first(self) -> i16x8 {
        self.0[0]
    }

    /// The last four lanes of both vectors.
    #[inline(always)]
    pub fn last(self) -> i16x8 {
        self.0[1]
    }

    /// `a * by_a + b * by_b`
    #[inline(always)]
    pub fn dot(self, by_a: i32, by_b: i32) -> Sums {
        let (a, b) = (by_a as i16, by_b as i16);
        let by = i16x8::new([a, b, a, b, a, b, a, b]);
        Sums(self.0.map(|pairs| pairs.dot(by)))
    }
}

#[cfg(not(target_feature = "simd128"))]
#[inline(always)]
fn widen_unsigned(values: i16x8) -> [i32x4; 2] {
    cast(i32x8::from_u16x8(cast(values)))
}

/// Values that a cosine transform takes together: the same position of several columns or rows.
pub trait Vector: Copy + Add<Output = Self> + Sub<Output = Self> {
    /// Also the side of the blocks of [`swap`](Self::swap).
    const LANES: usize;

    /// What it takes to make a vector.
    type Source: Copy;

    fn zeros(source: Self::Source) -> Self;

    /// The first values.
    fn load(source: Self::Source, values: &[i16]) -> Self;

    /// The first values, limited to 16 bits.
    fn load_narrow(source: Self::Source, values: &[i32]) -> Self;

    fn store(self, out: &mut [i16]);

    /// `a * weights[0] + b * weights[1]` for each of the pairs of weights, without their 14 fractional bits, and rounded.
    /// The results are limited to 16 bits.
    fn weigh(a: Self, b: Self, weights: [[i32; 2]; 2]) -> [Self; 2];

    /// Swaps the rows and the columns of a square block.
    fn swap(block: &mut [Self]);
}

impl Vector for i16x8 {
    const LANES: usize = 8;

    type Source = ();

    #[inline(always)]
    fn zeros((): ()) -> Self {
        Self::ZERO
    }

    #[inline(always)]
    fn load((): (), values: &[i16]) -> Self {
        load(values)
    }

    #[inline(always)]
    fn load_narrow((): (), values: &[i32]) -> Self {
        load_narrow(values)
    }

    #[inline(always)]
    fn store(self, out: &mut [i16]) {
        store(self, out);
    }

    #[inline(always)]
    fn weigh(a: Self, b: Self, weights: [[i32; 2]; 2]) -> [Self; 2] {
        let pairs = Pairs::new(a, b);
        weights.map(|[by_a, by_b]| pairs.dot(by_a, by_b).round::<14>())
    }

    #[inline(always)]
    fn swap(block: &mut [Self]) {
        let lines: [Self; 8] = (&*block).try_into().expect("the block has this length");
        block.copy_from_slice(&Self::transpose(lines));
    }
}

/// Limits the values to 16 bits.
#[inline(always)]
pub fn pack(values: [i32x4; 2]) -> i16x8 {
    i16x8::from_i32x8_saturate(cast(values))
}

/// The first eight values.
#[inline(always)]
pub fn load(values: &[i16]) -> i16x8 {
    i16x8::new(values[..8].try_into().expect("the slice has this length"))
}

/// The first eight values, limited to 16 bits.
#[inline(always)]
pub fn load_narrow(values: &[i32]) -> i16x8 {
    let values: [i32; 8] = values[..8].try_into().expect("the slice has this length");
    i16x8::from_i32x8_saturate(i32x8::new(values))
}

/// The first `N` samples, up to eight. The other lanes are zeros.
#[inline(always)]
pub fn load_samples<const N: usize>(samples: &[u8]) -> i16x8 {
    let mut bytes = [0; 16];
    bytes[..N].copy_from_slice(&samples[..N]);
    widen_first(u8x16::new(bytes))
}

/// Stores eight values.
#[inline(always)]
pub fn store(values: i16x8, out: &mut [i16]) {
    out[..8].copy_from_slice(values.as_array_ref());
}

/// Swaps the rows and the columns of 4x4 values, in the first four lanes.
#[inline(always)]
pub fn swap4(x: [i16x8; 4]) -> [i16x8; 4] {
    let even = Pairs::new(x[0], x[2]).first();
    let odd = Pairs::new(x[1], x[3]).first();
    let pairs = Pairs::new(even, odd);
    let ([y0, y1], [y2, y3]): ([u64; 2], [u64; 2]) = (cast(pairs.first()), cast(pairs.last()));
    [y0, y1, y2, y3].map(|line| cast([line, 0]))
}

/// Swaps the rows and the columns of two blocks of 4x4 values, in the first and in the last lanes.
#[inline(always)]
pub fn swap4_pair(x: [i16x8; 4]) -> [i16x8; 4] {
    let (even, odd) = (Pairs::new(x[0], x[2]), Pairs::new(x[1], x[3]));
    let first = Pairs::new(even.first(), odd.first());
    let second = Pairs::new(even.last(), odd.last());
    let join = |a: i16x8, b: i16x8| {
        let ([a0, a1], [b0, b1]): ([u64; 2], [u64; 2]) = (cast(a), cast(b));
        [cast([a0, b0]), cast([a1, b1])]
    };
    let ([y0, y1], [y2, y3]) = (join(first.first(), second.first()), join(first.last(), second.last()));
    [y0, y1, y2, y3]
}

/// Sums of the pairs of lanes.
#[inline(always)]
pub fn add_pairs(values: i16x8) -> i32x4 {
    #[cfg(not(target_feature = "simd128"))]
    let sums = values.dot(i16x8::ONE);
    // On WebAssembly, rustc 1.100.1 often crashes on the other version, when it optimizes `add_blended_rows`.
    #[cfg(target_feature = "simd128")]
    let sums = {
        let pairs: i32x4 = cast(values);
        ((pairs << 16) >> 16) + (pairs >> 16)
    };
    sums
}

/// Averages of two samples, rounded up.
#[inline(always)]
pub fn average_up(a: u8x16, b: u8x16) -> u8x16 {
    // Not all the versions of the compiler find this instruction.
    #[cfg(target_feature = "sse2")]
    let average = cast(safe_arch::average_u8_m128i(cast(a), cast(b)));
    #[cfg(target_feature = "simd128")]
    let average = simd128::average_up(a, b);
    #[cfg(not(any(target_feature = "sse2", target_feature = "simd128")))]
    let average = portable_average_up(a, b);
    average
}

/// Averages of two samples, rounded down.
#[inline(always)]
pub fn average_down(a: u8x16, b: u8x16) -> u8x16 {
    average_up(a, b) - ((a ^ b) & u8x16::splat(1))
}

#[cfg(any(test, not(any(target_feature = "sse2", target_feature = "simd128"))))]
#[inline(always)]
fn portable_average_up(a: u8x16, b: u8x16) -> u8x16 {
    let halves: u64x2 = cast((a ^ b) & u8x16::splat(0xFE));
    (a | b) - cast::<u64x2, u8x16>(halves >> 1)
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

/// Sums of absolute differences. The instructions of the processors do not give the same lanes.
#[cfg(not(target_feature = "simd128"))]
pub type AbsoluteSums = u64x2;
#[cfg(target_feature = "simd128")]
pub type AbsoluteSums = i32x4;

/// Sum of the lanes, which has 32 bits.
#[inline(always)]
pub fn total(sums: AbsoluteSums) -> u32 {
    #[cfg(not(target_feature = "simd128"))]
    let total = {
        let [a, b] = sums.to_array();
        (a + b) as u32
    };
    #[cfg(target_feature = "simd128")]
    let total = {
        let [a, b, c, d]: [u32; 4] = cast(sums);
        a + b + c + d
    };
    total
}

/// The [`total`] of each of the sums.
#[inline(always)]
pub fn totals(sums: [AbsoluteSums; 4]) -> i32x4 {
    #[cfg(not(target_feature = "simd128"))]
    let totals = {
        let [a, b, c, d] = sums;
        // Each sum fits in the first half of its lane.
        let (ab, cd): ([u64; 2], [u64; 2]) = (cast(a | b << 32), cast(c | d << 32));
        cast::<[u64; 2], i32x4>([ab[0], cd[0]]) + cast::<[u64; 2], i32x4>([ab[1], cd[1]])
    };
    #[cfg(target_feature = "simd128")]
    let totals = simd128::add_lanes(sums);
    totals
}

/// Absolute differences, whose sum is the sum of the lanes.
#[inline(always)]
pub fn absolute_differences(a: u8x16, b: u8x16) -> AbsoluteSums {
    #[cfg(target_feature = "sse2")]
    let sums = cast(safe_arch::sum_of_u8_abs_diff_m128i(cast(a), cast(b)));
    #[cfg(target_feature = "simd128")]
    let sums = simd128::absolute_differences(a, b);
    #[cfg(not(any(target_feature = "sse2", target_feature = "simd128")))]
    let sums = portable_absolute_differences(a, b);
    sums
}

/// Whether no lane is set. The lanes must be 0 or 255.
#[inline(always)]
pub fn is_empty(mask: u8x16) -> bool {
    #[cfg(any(target_feature = "sse2", target_feature = "simd128", target_feature = "neon"))]
    let is_empty = mask.none();
    // Without vector instructions, `wide` 0.7.33 ignores the last lane of each half.
    #[cfg(not(any(target_feature = "sse2", target_feature = "simd128", target_feature = "neon")))]
    let is_empty = cast::<u8x16, u128>(mask) == 0;
    is_empty
}

#[cfg(any(test, not(any(target_feature = "sse2", target_feature = "simd128"))))]
#[inline(always)]
fn portable_absolute_differences(a: u8x16, b: u8x16) -> u64x2 {
    let pairs = a.to_array().into_iter().zip(b.to_array());
    let sum: u32 = pairs.map(|(a, b)| (i32::from(a) - i32::from(b)).unsigned_abs()).sum();
    u64x2::new([sum.into(), 0])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn any_lane_can_be_set() {
        assert!(is_empty(u8x16::ZERO));
        for i in 0..16 {
            let mut lanes = [0; 16];
            lanes[i] = 255;
            assert!(!is_empty(u8x16::new(lanes)));
        }
    }

    /// All the pairs of samples.
    #[test]
    fn averages_and_differences_are_those_of_the_samples() {
        for (a, start) in (0..=255).flat_map(|a| (0..=240).step_by(16).map(move |start| (a, start))) {
            let others: [u8; 16] = std::array::from_fn(|i| start + i as u8);
            let average = |round: u16| others.map(|b| ((u16::from(a) + u16::from(b) + round) / 2) as u8);
            let (a, b) = (u8x16::splat(a), u8x16::new(others));
            assert_eq!(average_up(a, b).to_array(), average(1));
            assert_eq!(average_down(a, b).to_array(), average(0));
            assert_eq!(portable_average_up(a, b).to_array(), average(1));

            let [sum, _] = portable_absolute_differences(a, b).to_array();
            let sums = absolute_differences(a, b);
            assert_eq!(u64::from(total(sums)), sum);
            let several = [sums, sums + sums, AbsoluteSums::ZERO, sums];
            assert_eq!(cast::<i32x4, [u32; 4]>(totals(several)), several.map(total));

            let samples = b.to_array().map(i16::from);
            assert_eq!([widen_first(b), widen_last(b)].map(i16x8::to_array).concat(), samples);
        }
    }
}
