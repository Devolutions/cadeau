//! Vectors of samples.

use bytemuck::cast;
use wide::{i16x8, u8x16};

/// The first `W` samples, up to 16. The other lanes are zeros.
#[inline(always)]
pub fn load<const W: usize>(samples: &[u8]) -> u8x16 {
    let mut bytes = [0; 16];
    bytes[..W].copy_from_slice(&samples[..W]);
    u8x16::new(bytes)
}

/// Stores the first `W` samples, up to 16.
#[inline(always)]
pub fn store<const W: usize>(samples: u8x16, out: &mut [u8]) {
    out[..W].copy_from_slice(&samples.as_array_ref()[..W]);
}

/// The first eight samples, with 16 bits.
#[inline(always)]
pub fn widen_first(samples: u8x16) -> i16x8 {
    i16x8::from_u8x16_low(samples)
}

/// The last eight samples, with 16 bits.
#[inline(always)]
pub fn widen_last(samples: u8x16) -> i16x8 {
    i16x8::from_u8x16_high(samples)
}

/// Limits the values to those of samples, and joins them.
#[inline(always)]
pub fn narrow(first: i16x8, last: i16x8) -> u8x16 {
    u8x16::narrow_i16x8(first, last)
}

/// Averages of two samples, rounded up.
#[inline(always)]
pub fn average_up(a: u8x16, b: u8x16) -> u8x16 {
    // Not all the versions of the compiler find this instruction.
    #[cfg(target_feature = "sse2")]
    let average = cast(safe_arch::average_u8_m128i(cast(a), cast(b)));
    #[cfg(not(target_feature = "sse2"))]
    let average = portable_average_up(a, b);
    average
}

#[cfg(any(test, not(target_feature = "sse2")))]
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
pub fn swap_4x4_pair(x: [i16x8; 4]) -> [i16x8; 4] {
    let [a, b, c, d] = x.map(cast::<i16x8, [u16; 8]>);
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
        let columns = swap_4x4_pair(rows).map(i16x8::to_array);
        for (i, column) in columns.into_iter().enumerate() {
            let expected = std::array::from_fn(|j| (j % 4 * 8 + i + j / 4 * 4) as i16);
            assert_eq!(column, expected);
        }
    }
}
