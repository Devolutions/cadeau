//! Instructions of WebAssembly that neither `wide` nor the compiler use for the plain versions.

use core::arch::wasm32::{
    i16x8_extend_high_u8x16, i16x8_extend_low_u8x16, i16x8_shuffle, i32x4_add, i32x4_shuffle,
    u16x8_extadd_pairwise_u8x16, u32x4_extadd_pairwise_u16x8, u64x2, u64x2_extract_lane, u8x16_avgr, u8x16_sub_sat,
    v128, v128_or,
};

use bytemuck::{cast, Pod};
use wide::{i16x8, i32x4, u8x16};

/// The compiler makes nothing of this.
#[inline(always)]
fn to_v128(lanes: impl Pod) -> v128 {
    let [low, high]: [u64; 2] = cast(lanes);
    u64x2(low, high)
}

#[inline(always)]
fn from_v128<T: Pod>(lanes: v128) -> T {
    cast([u64x2_extract_lane::<0>(lanes), u64x2_extract_lane::<1>(lanes)])
}

/// Converts the first eight samples to 16 bits.
#[inline(always)]
pub fn widen_first(samples: u8x16) -> i16x8 {
    from_v128(i16x8_extend_low_u8x16(to_v128(samples)))
}

/// Converts the last eight samples to 16 bits.
#[inline(always)]
pub fn widen_last(samples: u8x16) -> i16x8 {
    from_v128(i16x8_extend_high_u8x16(to_v128(samples)))
}

/// Alternates the lanes of `a` and `b`: those of their first halves, then those of their last halves.
#[inline(always)]
pub fn interleave(a: i16x8, b: i16x8) -> [i16x8; 2] {
    let (a, b) = (to_v128(a), to_v128(b));
    [
        from_v128(i16x8_shuffle::<0, 8, 1, 9, 2, 10, 3, 11>(a, b)),
        from_v128(i16x8_shuffle::<4, 12, 5, 13, 6, 14, 7, 15>(a, b)),
    ]
}

/// Sum of the lanes of each vector.
#[inline(always)]
pub fn add_lanes(vectors: [i32x4; 4]) -> i32x4 {
    let [a, b, c, d] = vectors.map(to_v128);
    let ab = i32x4_add(i32x4_shuffle::<0, 1, 4, 5>(a, b), i32x4_shuffle::<2, 3, 6, 7>(a, b));
    let cd = i32x4_add(i32x4_shuffle::<0, 1, 4, 5>(c, d), i32x4_shuffle::<2, 3, 6, 7>(c, d));
    from_v128(i32x4_add(
        i32x4_shuffle::<0, 2, 4, 6>(ab, cd),
        i32x4_shuffle::<1, 3, 5, 7>(ab, cd),
    ))
}

/// Sums of four absolute differences in each lane.
#[inline(always)]
pub fn absolute_differences(a: u8x16, b: u8x16) -> i32x4 {
    let (a, b) = (to_v128(a), to_v128(b));
    let differences = v128_or(u8x16_sub_sat(a, b), u8x16_sub_sat(b, a));
    from_v128(u32x4_extadd_pairwise_u16x8(u16x8_extadd_pairwise_u8x16(differences)))
}

/// Averages of two samples, rounded up.
#[inline(always)]
pub fn average_up(a: u8x16, b: u8x16) -> u8x16 {
    from_v128(u8x16_avgr(to_v128(a), to_v128(b)))
}
