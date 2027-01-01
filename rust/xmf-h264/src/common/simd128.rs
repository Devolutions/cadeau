//! Instructions of WebAssembly that neither `wide` nor the compiler use for the plain versions.

use core::arch::wasm32::{
    i16x8_extend_high_u8x16, i16x8_extend_low_u8x16, i16x8_narrow_i32x4, i16x8_shuffle, i32x4_add, i32x4_extract_lane,
    i32x4_shuffle, i64x2_shuffle, u16x8_extadd_pairwise_u8x16, u32x4_extadd_pairwise_u16x8, u64x2, u64x2_extract_lane,
    u8x16_avgr, u8x16_sub_sat, v128, v128_or,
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

/// The first four lanes of two vectors.
#[inline(always)]
pub fn join_first(a: i16x8, b: i16x8) -> i16x8 {
    from_v128(i64x2_shuffle::<0, 2>(to_v128(a), to_v128(b)))
}

/// The last four lanes of two vectors.
#[inline(always)]
pub fn join_last(a: i16x8, b: i16x8) -> i16x8 {
    from_v128(i64x2_shuffle::<1, 3>(to_v128(a), to_v128(b)))
}

/// Limits the values to 16 bits, and joins them.
#[inline(always)]
pub fn narrow_i32(first: i32x4, last: i32x4) -> i16x8 {
    from_v128(i16x8_narrow_i32x4(to_v128(first), to_v128(last)))
}

/// Averages of two samples, rounded up.
#[inline(always)]
pub fn average_up(a: u8x16, b: u8x16) -> u8x16 {
    from_v128(u8x16_avgr(to_v128(a), to_v128(b)))
}

/// Swaps the rows and the columns of two blocks of 4x4 values, in the first and in the last lanes.
#[inline(always)]
pub fn swap_4x4_pair(rows: [i16x8; 4]) -> [i16x8; 4] {
    let [a, b, c, d] = rows.map(to_v128);
    // The columns 0 and 1 of each block, then 2 and 3.
    let (ab, cd) = (
        i16x8_shuffle::<0, 8, 1, 9, 4, 12, 5, 13>(a, b),
        i16x8_shuffle::<0, 8, 1, 9, 4, 12, 5, 13>(c, d),
    );
    let (last_ab, last_cd) = (
        i16x8_shuffle::<2, 10, 3, 11, 6, 14, 7, 15>(a, b),
        i16x8_shuffle::<2, 10, 3, 11, 6, 14, 7, 15>(c, d),
    );
    [
        i32x4_shuffle::<0, 4, 2, 6>(ab, cd),
        i32x4_shuffle::<1, 5, 3, 7>(ab, cd),
        i32x4_shuffle::<0, 4, 2, 6>(last_ab, last_cd),
        i32x4_shuffle::<1, 5, 3, 7>(last_ab, last_cd),
    ]
    .map(from_v128)
}

/// Sums of four absolute differences in each lane.
#[inline(always)]
pub fn absolute_differences(a: u8x16, b: u8x16) -> i32x4 {
    let (a, b) = (to_v128(a), to_v128(b));
    let differences = v128_or(u8x16_sub_sat(a, b), u8x16_sub_sat(b, a));
    from_v128(u32x4_extadd_pairwise_u16x8(u16x8_extadd_pairwise_u8x16(differences)))
}

/// Sum of the lanes.
#[inline(always)]
pub fn add_lanes(lanes: i32x4) -> i32 {
    let lanes = to_v128(lanes);
    let pairs = i32x4_add(lanes, i32x4_shuffle::<2, 3, 0, 1>(lanes, lanes));
    i32x4_extract_lane::<0>(pairs).wrapping_add(i32x4_extract_lane::<1>(pairs))
}

/// The coefficients of a block of 4x4, in the order of the stream.
#[inline(always)]
pub fn scan(block: [i16; 16]) -> [i16; 16] {
    let [first, last]: [i16x8; 2] = cast(block);
    let (first, last) = (to_v128(first), to_v128(last));
    cast([
        from_v128::<i16x8>(i16x8_shuffle::<0, 1, 4, 8, 5, 2, 3, 6>(first, last)),
        from_v128::<i16x8>(i16x8_shuffle::<9, 12, 13, 10, 7, 11, 14, 15>(first, last)),
    ])
}

/// The values after the first one, then 0.
#[inline(always)]
pub fn without_first(levels: [i16; 16]) -> [i16; 16] {
    let [first, last]: [i16x8; 2] = cast(levels);
    let (first, last) = (to_v128(first), to_v128(last));
    cast([
        from_v128::<i16x8>(i16x8_shuffle::<1, 2, 3, 4, 5, 6, 7, 8>(first, last)),
        from_v128::<i16x8>(i16x8_shuffle::<1, 2, 3, 4, 5, 6, 7, 8>(last, u64x2(0, 0))),
    ])
}
