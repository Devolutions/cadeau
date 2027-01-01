//! Vectors of samples.

use bytemuck::cast;
use wide::{i16x8, i32x4, u16x8, u8x16};

#[cfg(target_feature = "simd128")]
use super::simd128;

/// The first `W` samples, up to 16. The other lanes are zeros.
#[inline(always)]
pub fn load<const W: usize>(samples: &[u8]) -> u8x16 {
    // Reading a vector just after a part of it was written in memory is slow, so the usual sizes do not do it.
    match W {
        8 => cast([u64::from_le_bytes(first(samples)), 0]),
        4 => cast([u32::from_le_bytes(first(samples)), 0, 0, 0]),
        _ => {
            let mut bytes = [0; 16];
            bytes[..W].copy_from_slice(&samples[..W]);
            u8x16::new(bytes)
        }
    }
}

#[inline(always)]
fn first<const N: usize>(samples: &[u8]) -> [u8; N] {
    samples[..N].try_into().expect("the slice has this length")
}

/// Strides are far below this. The compiler then knows that the positions of the rows do not overflow.
pub const MAX_STRIDE: usize = 1 << 24;

/// The first `W` samples of `H` rows. This only checks the bounds once.
#[inline(always)]
pub fn load_rows<const W: usize, const H: usize>(samples: &[u8], stride: usize) -> [u8x16; H] {
    assert!((W..=MAX_STRIDE).contains(&stride), "invalid stride");
    // The last row can be shorter than the stride. The compiler sees that the others are not.
    let (first, last) = samples[..(H - 1) * stride + W].split_at((H - 1) * stride);
    let mut rows = [u8x16::ZERO; H];
    for (row, samples) in rows.iter_mut().zip(first.chunks_exact(stride)) {
        *row = load::<W>(samples);
    }
    rows[H - 1] = load::<W>(last);
    rows
}

/// Stores the first `W` samples of `H` rows. This only checks the bounds once.
#[inline(always)]
pub fn store_rows<const W: usize, const H: usize>(rows: [u8x16; H], out: &mut [u8], stride: usize) {
    for_each_row::<W, H>(out, stride, |y, out| store::<W>(rows[y], out));
}

/// Copies whole rows. This only checks the bounds once.
#[inline(always)]
pub fn copy_rows<const W: usize, const H: usize>(rows: &[[u8; W]; H], out: &mut [u8], stride: usize) {
    for_each_row::<W, H>(out, stride, |y, out| out[..W].copy_from_slice(&rows[y]));
}

/// Calls a function with the number of each row, and at least its first `W` samples. This only checks the bounds once.
#[inline(always)]
pub fn for_each_row<const W: usize, const H: usize>(
    out: &mut [u8],
    stride: usize,
    mut each: impl FnMut(usize, &mut [u8]),
) {
    assert!((W..=MAX_STRIDE).contains(&stride), "invalid stride");
    let (first, last) = out[..(H - 1) * stride + W].split_at_mut((H - 1) * stride);
    for (y, out) in (0..H - 1).zip(first.chunks_exact_mut(stride)) {
        each(y, out);
    }
    each(H - 1, last);
}

/// Stores the first `W` samples, up to 16.
#[inline(always)]
pub fn store<const W: usize>(samples: u8x16, out: &mut [u8]) {
    match W {
        8 => out[..8].copy_from_slice(&cast::<u8x16, [u64; 2]>(samples)[0].to_le_bytes()),
        4 => out[..4].copy_from_slice(&cast::<u8x16, [u32; 4]>(samples)[0].to_le_bytes()),
        _ => out[..W].copy_from_slice(&samples.as_array_ref()[..W]),
    }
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

/// The samples of the even columns, with 16 bits.
#[inline(always)]
pub fn even_columns(samples: u8x16) -> i16x8 {
    cast::<u8x16, i16x8>(samples) & i16x8::splat(0xFF)
}

/// The samples of the odd columns, with 16 bits.
#[inline(always)]
pub fn odd_columns(samples: u8x16) -> i16x8 {
    cast(cast::<u8x16, u16x8>(samples) >> 8)
}

/// A row, from its eight even columns and then its eight odd ones.
#[inline(always)]
pub fn join_even_and_odd(samples: u8x16) -> u8x16 {
    u8x16::unpack_low(samples, last_half(samples))
}

/// The first halves of two vectors.
#[inline(always)]
pub fn join_halves(a: u8x16, b: u8x16) -> u8x16 {
    cast(join_first(cast(a), cast(b)))
}

/// The last half of a vector, twice.
#[inline(always)]
pub fn last_half(samples: u8x16) -> u8x16 {
    cast(join_last(cast(samples), cast(samples)))
}

/// Limits the values to those of samples, and joins them.
#[inline(always)]
pub fn narrow(first: i16x8, last: i16x8) -> u8x16 {
    u8x16::narrow_i16x8(first, last)
}

/// The first four lanes of two vectors.
#[inline(always)]
pub fn join_first(a: i16x8, b: i16x8) -> i16x8 {
    #[cfg(target_feature = "sse2")]
    let joined = cast(safe_arch::unpack_low_i64_m128i(cast(a), cast(b)));
    #[cfg(target_feature = "simd128")]
    let joined = simd128::join_first(a, b);
    #[cfg(not(any(target_feature = "sse2", target_feature = "simd128")))]
    let joined = {
        let ([a, _], [b, _]) = (cast::<i16x8, [u64; 2]>(a), cast::<i16x8, [u64; 2]>(b));
        cast([a, b])
    };
    joined
}

/// The last four lanes of two vectors.
#[inline(always)]
pub fn join_last(a: i16x8, b: i16x8) -> i16x8 {
    #[cfg(target_feature = "sse2")]
    let joined = cast(safe_arch::unpack_high_i64_m128i(cast(a), cast(b)));
    #[cfg(target_feature = "simd128")]
    let joined = simd128::join_last(a, b);
    #[cfg(not(any(target_feature = "sse2", target_feature = "simd128")))]
    let joined = {
        let ([_, a], [_, b]) = (cast::<i16x8, [u64; 2]>(a), cast::<i16x8, [u64; 2]>(b));
        cast([a, b])
    };
    joined
}

/// Limits the values to 16 bits, and joins them.
#[inline(always)]
pub fn narrow_i32(first: i32x4, last: i32x4) -> i16x8 {
    #[cfg(target_feature = "sse2")]
    let joined = cast(safe_arch::pack_i32_to_i16_m128i(cast(first), cast(last)));
    #[cfg(target_feature = "simd128")]
    let joined = simd128::narrow_i32(first, last);
    #[cfg(not(any(target_feature = "sse2", target_feature = "simd128")))]
    let joined = portable_narrow_i32(first, last);
    joined
}

#[cfg(any(test, not(any(target_feature = "sse2", target_feature = "simd128"))))]
#[inline(always)]
fn portable_narrow_i32(first: i32x4, last: i32x4) -> i16x8 {
    let values: [i32; 8] = cast([first, last]);
    i16x8::new(values.map(|value| value.clamp(i16::MIN.into(), i16::MAX.into()) as i16))
}

/// Adds lanes that are next to each other. All the values must fit in 16 bits.
#[inline(always)]
pub fn add_pairs(first: i32x4, last: i32x4) -> i32x4 {
    narrow_i32(first, last).dot(i16x8::splat(1))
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

#[cfg(any(test, not(any(target_feature = "sse2", target_feature = "simd128"))))]
#[inline(always)]
fn portable_average_up(a: u8x16, b: u8x16) -> u8x16 {
    let halves: wide::u64x2 = cast((a ^ b) & u8x16::splat(0xFE));
    (a | b) - cast::<wide::u64x2, u8x16>(halves >> 1)
}

/// Averages of two samples, rounded down.
#[inline(always)]
pub fn average_down(a: u8x16, b: u8x16) -> u8x16 {
    average_up(a, b) - ((a ^ b) & u8x16::splat(1))
}

/// 255 where the difference between two samples is less than `limit`, which is not zero, and 0 elsewhere.
#[inline(always)]
pub fn is_near(a: u8x16, b: u8x16, limit: u8) -> u8x16 {
    let difference = a.saturating_sub(b) | b.saturating_sub(a);
    difference.saturating_sub(u8x16::splat(limit - 1)).cmp_eq(u8x16::ZERO)
}

/// Whether no lane is set.
#[inline(always)]
pub fn is_empty(mask: u8x16) -> bool {
    cast::<u8x16, u128>(mask) == 0
}

/// Interleaves the bytes of the first half of the lines with those of the last half.
///
/// This rotates the bits of the position of each byte. So it swaps rows and columns after enough steps: with `N` columns
/// of 16 samples, as many steps as `N` has bits.
#[inline(always)]
pub fn interleave<const N: usize>(lines: [u8x16; N]) -> [u8x16; N] {
    std::array::from_fn(|i| {
        let (a, b) = (lines[i / 2], lines[i / 2 + N / 2]);
        if i % 2 == 0 {
            u8x16::unpack_low(a, b)
        } else {
            u8x16::unpack_high(a, b)
        }
    })
}

/// Swaps the rows and the columns of two blocks of 4x4 values, in the first and in the last lanes.
#[inline(always)]
pub fn swap_4x4_pair(rows: [i16x8; 4]) -> [i16x8; 4] {
    #[cfg(target_feature = "sse2")]
    let columns = {
        use safe_arch::{
            unpack_high_i16_m128i as last_values, unpack_high_i32_m128i as last_pairs,
            unpack_low_i16_m128i as first_values, unpack_low_i32_m128i as first_pairs,
        };
        let [a, b, c, d] = rows.map(cast::<i16x8, safe_arch::m128i>);
        // The first block, then the last one.
        let (ab, cd) = (first_values(a, b), first_values(c, d));
        let first = [first_pairs(ab, cd), last_pairs(ab, cd)].map(cast);
        let (ab, cd) = (last_values(a, b), last_values(c, d));
        let last = [first_pairs(ab, cd), last_pairs(ab, cd)].map(cast);
        [
            join_first(first[0], last[0]),
            join_last(first[0], last[0]),
            join_first(first[1], last[1]),
            join_last(first[1], last[1]),
        ]
    };
    #[cfg(target_feature = "simd128")]
    let columns = simd128::swap_4x4_pair(rows);
    #[cfg(not(any(target_feature = "sse2", target_feature = "simd128")))]
    let columns = portable_swap_4x4_pair(rows);
    columns
}

#[cfg(any(test, not(any(target_feature = "sse2", target_feature = "simd128"))))]
#[inline(always)]
fn portable_swap_4x4_pair(rows: [i16x8; 4]) -> [i16x8; 4] {
    let [a, b, c, d] = rows.map(cast::<i16x8, [u16; 8]>);
    let row = |i: usize| -> i16x8 { cast([a[i], b[i], c[i], d[i], a[i + 4], b[i + 4], c[i + 4], d[i + 4]]) };
    [row(0), row(1), row(2), row(3)]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// All the pairs of samples.
    #[test]
    fn averages_and_differences_are_those_of_the_samples() {
        for (a, start) in (0..=255).flat_map(|a| (0..=240).step_by(16).map(move |start| (a, start))) {
            let others: [u8; 16] = std::array::from_fn(|i| start + i as u8);
            let average = |round: u16| others.map(|b| ((u16::from(a) + u16::from(b) + round) / 2) as u8);
            let (vector, vectors) = (u8x16::splat(a), u8x16::new(others));
            assert_eq!(average_up(vector, vectors).to_array(), average(1));
            assert_eq!(average_down(vector, vectors).to_array(), average(0));
            assert_eq!(portable_average_up(vector, vectors).to_array(), average(1));
            let [first, last] = [cast(vector), cast(vectors)];
            assert_eq!(portable_narrow_i32(first, last), narrow_i32(first, last));
            for limit in [1, 7, 255] {
                let near = others.map(|b| if a.abs_diff(b) < limit { 255 } else { 0 });
                assert_eq!(is_near(vector, vectors, limit).to_array(), near);
            }
        }
    }

    #[test]
    fn interleaving_swaps_rows_and_columns() {
        // The value of a sample is its position: row * 8 + column.
        let rows: [u8x16; 8] = std::array::from_fn(|i| u8x16::new(std::array::from_fn(|j| (i * 16 + j) as u8)));
        let columns = interleave(interleave(interleave(interleave(rows))));
        for (i, column) in columns.iter().enumerate() {
            assert_eq!(column.to_array(), std::array::from_fn(|row| (row * 8 + i) as u8));
        }
        assert_eq!(interleave(interleave(interleave(columns))), rows);
    }

    #[test]
    fn swaps_two_blocks() {
        let rows: [i16x8; 4] = std::array::from_fn(|i| i16x8::new(std::array::from_fn(|j| (i * 8 + j) as i16)));
        assert_eq!(portable_swap_4x4_pair(rows), swap_4x4_pair(rows));
        let columns = swap_4x4_pair(rows).map(i16x8::to_array);
        for (i, column) in columns.into_iter().enumerate() {
            let expected = std::array::from_fn(|j| (j % 4 * 8 + i + j / 4 * 4) as i16);
            assert_eq!(column, expected);
        }
    }
}
