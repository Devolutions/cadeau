//! Measures of the difference between blocks of samples.

use bytemuck::cast;
use wide::{i16x8, i32x4, u8x16};
use xmf_vp9_avx2::Avx2;

use super::distortion_avx2::Satd;
use crate::common::lanes::{average_up, load, load_rows, swap_4x4_pair, widen_first, widen_last};
#[cfg(target_feature = "simd128")]
use crate::common::simd128;

/// Sums of absolute differences: the first two lanes are for the first eight samples, and the others for the last ones.
#[inline(always)]
fn absolute_differences(a: u8x16, b: u8x16) -> i32x4 {
    // The compiler does not find this instruction in most loops.
    #[cfg(target_feature = "sse2")]
    let sums = cast(safe_arch::sum_of_u8_abs_diff_m128i(cast(a), cast(b)));
    #[cfg(target_feature = "simd128")]
    let sums = simd128::absolute_differences(a, b);
    #[cfg(not(any(target_feature = "sse2", target_feature = "simd128")))]
    let sums = portable_absolute_differences(a, b);
    sums
}

#[cfg(any(test, not(any(target_feature = "sse2", target_feature = "simd128"))))]
#[inline(always)]
fn portable_absolute_differences(a: u8x16, b: u8x16) -> i32x4 {
    let differences: wide::u16x8 = cast(a.saturating_sub(b) | b.saturating_sub(a));
    let pairs = (differences & wide::u16x8::splat(0xFF)) + (differences >> 8);
    cast::<wide::u16x8, i16x8>(pairs).dot(i16x8::splat(1))
}

#[inline(always)]
fn add_lanes(lanes: i32x4) -> i32 {
    #[cfg(target_feature = "simd128")]
    let sum = simd128::add_lanes(lanes);
    #[cfg(not(target_feature = "simd128"))]
    let sum = lanes.reduce_add();
    sum
}

/// Sum of the absolute differences between two blocks of `W` columns and `H` rows.
#[inline]
pub(super) fn sad<const W: usize, const H: usize>(a: &[u8], a_stride: usize, b: &[u8], b_stride: usize) -> i32 {
    sad_of_rows(load_rows::<W, H>(a, a_stride), load_rows::<W, H>(b, b_stride))
}

/// Sum of the absolute differences between each row of a block and the same other row.
#[inline]
pub(super) fn sad_with_row<const W: usize, const H: usize>(block: &[u8], stride: usize, row: &[u8]) -> i32 {
    sad_of_rows(load_rows::<W, H>(block, stride), [load::<W>(row); H])
}

/// Sum of the absolute differences between a block of `N` columns and rows without gaps, and these rows.
#[inline(always)]
pub(super) fn sad_of_lines<const N: usize>(block: &[u8], row: impl Fn(usize) -> u8x16) -> i32 {
    sad_of_rows::<N>(load_rows::<N, N>(block, N), std::array::from_fn(row))
}

#[inline(always)]
fn sad_of_rows<const H: usize>(a: [u8x16; H], b: [u8x16; H]) -> i32 {
    let mut sums = i32x4::ZERO;
    for y in 0..H {
        sums += absolute_differences(a[y], b[y]);
    }
    add_lanes(sums)
}

/// Sums of the absolute differences between two blocks of 8x8 next to each other, and two others.
#[inline]
pub(super) fn sad_of_two_8x8(a: &[u8], a_stride: usize, b: &[u8], b_stride: usize) -> [i32; 2] {
    let (a, b) = (load_rows::<16, 8>(a, a_stride), load_rows::<16, 8>(b, b_stride));
    let mut sums = i32x4::ZERO;
    for y in 0..8 {
        sums += absolute_differences(a[y], b[y]);
    }
    let [a, b, c, d] = sums.to_array();
    [a + b, c + d]
}

/// Differences of a block of 8x8.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct BlockDifferences {
    /// Sum of the absolute differences.
    pub(super) sad: i32,
    /// Sum of the differences with their signs.
    pub(super) sum: i32,
    /// Largest absolute difference.
    pub(super) largest: i32,
}

/// The differences of the same blocks as [`sad_of_two_8x8`].
#[inline]
pub(super) fn signed_differences(a: &[u8], a_stride: usize, b: &[u8], b_stride: usize) -> [BlockDifferences; 2] {
    let (a, b) = (load_rows::<16, 8>(a, a_stride), load_rows::<16, 8>(b, b_stride));
    let (mut sads, mut sums) = (i32x4::ZERO, i32x4::ZERO);
    let mut largest = u8x16::ZERO;
    for (a, b) in a.into_iter().zip(b) {
        sads += absolute_differences(a, b);
        sums += absolute_differences(a, u8x16::ZERO) - absolute_differences(b, u8x16::ZERO);
        largest = largest.max(a.saturating_sub(b) | b.saturating_sub(a));
    }
    let (sads, sums) = (sads.to_array(), sums.to_array());
    let largest = [widen_first(largest), widen_last(largest)].map(|largest| largest.reduce_max());
    [0, 1].map(|i| BlockDifferences {
        sad: sads[2 * i] + sads[2 * i + 1],
        sum: sums[2 * i] + sums[2 * i + 1],
        largest: largest[i].into(),
    })
}

/// Half of the sum of the absolute values of the Hadamard transforms of the 4x4 blocks of the differences.
#[inline]
pub(super) fn satd<const W: usize, const H: usize>(a: &[u8], a_stride: usize, b: &[u8], b_stride: usize) -> i32 {
    if let Some(avx2) = Avx2::detect().filter(|_| W >= 8) {
        return avx2.run(Satd::<_, W, H>((a, a_stride), (b, b_stride)));
    }
    satd_of_rows::<W, H>(load_rows::<W, H>(a, a_stride), load_rows::<W, H>(b, b_stride))
}

/// [`satd`] between a block, and the average of two others, rounded up.
#[inline]
pub(super) fn satd_of_average<const W: usize, const H: usize>(
    block: &[u8],
    stride: usize,
    (a, a_stride): (&[u8], usize),
    (b, b_stride): (&[u8], usize),
) -> i32 {
    if let Some(avx2) = Avx2::detect().filter(|_| W >= 8) {
        return avx2.run(Satd::<_, W, H>((block, stride), [(a, a_stride), (b, b_stride)]));
    }
    let mut average = load_rows::<W, H>(a, a_stride);
    for (a, b) in average.iter_mut().zip(load_rows::<W, H>(b, b_stride)) {
        *a = average_up(*a, b);
    }
    satd_of_rows::<W, H>(load_rows::<W, H>(block, stride), average)
}

#[inline(always)]
fn satd_of_rows<const W: usize, const H: usize>(a: [u8x16; H], b: [u8x16; H]) -> i32 {
    let mut sum = i32x4::ZERO;
    for (a, b) in a.chunks_exact(4).zip(b.chunks_exact(4)) {
        let first = |i: usize| widen_first(a[i]) - widen_first(b[i]);
        sum += satd_of_pair([first(0), first(1), first(2), first(3)]);
        if W > 8 {
            let last = |i: usize| widen_last(a[i]) - widen_last(b[i]);
            sum += satd_of_pair([last(0), last(1), last(2), last(3)]);
        }
    }
    add_lanes(sum)
}

/// The same for two blocks of 4x4 differences next to each other. The sum of a block is always even, because all its
/// values have the same parity, so there is nothing to round.
#[inline(always)]
fn satd_of_pair(rows: [i16x8; 4]) -> i32x4 {
    let sums_and_differences = |[a, b, c, d]: [i16x8; 4]| [a + c, b + d, a - c, b - d];
    let [a, b, c, d] = sums_and_differences(rows);
    let [a, b, c, d] = sums_and_differences(swap_4x4_pair([a + b, a - b, c + d, c - d]));
    // `|a + b| + |a - b|` is twice the largest of `|a|` and `|b|`. This is faster than two absolute values.
    let largest = |a: i16x8, b: i16x8| a.max(b).max(-a.min(b));
    (largest(a, b) + largest(c, d)).dot(i16x8::splat(1))
}

/// Sum of the absolute differences between two blocks of 4x4.
#[inline(always)]
pub(super) fn sad_of_4x4(a: [[u8; 4]; 4], b: [[u8; 4]; 4]) -> i32 {
    add_lanes(absolute_differences(cast(a), cast(b)))
}

/// The rows of a block of 4x4, each one twice.
#[inline(always)]
pub(super) fn widen_4x4(block: &[[u8; 4]; 4]) -> [i16x8; 4] {
    widen_two_4x4(block, block)
}

#[inline(always)]
fn widen_two_4x4(a: &[[u8; 4]; 4], b: &[[u8; 4]; 4]) -> [i16x8; 4] {
    let row = |y: usize| {
        let row = u64::from(u32::from_le_bytes(a[y])) | u64::from(u32::from_le_bytes(b[y])) << 32;
        widen_first(cast([row, 0]))
    };
    [row(0), row(1), row(2), row(3)]
}

/// [`satd`] between a block that [`widen_4x4`] returned, and each of two others.
#[inline(always)]
pub(super) fn satd_of_two_4x4(source: &[i16x8; 4], blocks: &[[[u8; 4]; 4]; 2]) -> [i32; 2] {
    let rows = widen_two_4x4(&blocks[0], &blocks[1]);
    let [a, b, c, d] = satd_of_pair([
        source[0] - rows[0],
        source[1] - rows[1],
        source[2] - rows[2],
        source[3] - rows[3],
    ])
    .to_array();
    [a + b, c + d]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::lanes::load;
    use crate::common::test_samples;

    fn plain_satd(a: &[u8], b: &[u8], [width, height]: [usize; 2], stride: usize) -> i32 {
        let mut total = 0;
        for (x, y) in (0..height)
            .step_by(4)
            .flat_map(|y| (0..width).step_by(4).map(move |x| (x, y)))
        {
            let difference = |i: usize| {
                let at = (y + i / 4) * stride + x + i % 4;
                i32::from(a[at]) - i32::from(b[at])
            };
            let sign = |i: usize, j: usize| if (i & j).count_ones() % 2 == 0 { 1 } else { -1 };
            let sum: i32 = (0..16)
                .map(|k| (0..16).map(|i| sign(i, k) * difference(i)).sum::<i32>().abs())
                .sum();
            total += (sum + 1) >> 1;
        }
        total
    }

    fn check<const W: usize, const H: usize>() {
        for samples in test_samples(3000) {
            let (a, b) = samples.split_at(1500);
            let plain: i32 = (0..W * H)
                .map(|i| i32::from(a[i / W * 40 + i % W].abs_diff(b[i / W * 40 + i % W])))
                .sum();
            assert_eq!(sad::<W, H>(a, 40, b, 40), plain);
            assert_eq!(satd::<W, H>(a, 40, b, 40), plain_satd(a, b, [W, H], 40));
            let average: Vec<u8> = (0..700)
                .map(|i| (u16::from(b[i]) + u16::from(b[i + 700])).div_ceil(2) as u8)
                .collect();
            let expected = satd::<W, H>(a, 40, &average, 40);
            assert_eq!(satd_of_average::<W, H>(a, 40, (b, 40), (&b[700..], 40)), expected);
        }
    }

    #[test]
    fn same_as_the_definitions() {
        for samples in test_samples(3000) {
            let (a, b) = samples.split_at(1500);
            let expected = [0, 8].map(|x| {
                let pairs = (0..64).map(|i| i / 8 * 40 + i % 8 + x).map(|at| (a[at], b[at]));
                BlockDifferences {
                    sad: pairs.clone().map(|(a, b)| i32::from(a.abs_diff(b))).sum(),
                    sum: pairs.clone().map(|(a, b)| i32::from(a) - i32::from(b)).sum(),
                    largest: pairs.map(|(a, b)| i32::from(a.abs_diff(b))).max().expect("not empty"),
                }
            });
            assert_eq!(signed_differences(a, 40, b, 40), expected);
            let sads = [0, 8].map(|x| sad::<8, 8>(&a[x..], 40, &b[x..], 40));
            assert_eq!(sad_of_two_8x8(a, 40, b, 40), sads);
        }
        check::<16, 16>();
        check::<16, 8>();
        check::<8, 16>();
        check::<8, 8>();
        check::<4, 4>();
        for samples in test_samples(48) {
            let [a, b, c]: [[[u8; 4]; 4]; 3] = [0, 16, 32].map(|i| cast(load::<16>(&samples[i..])));
            let flat = bytemuck::cast_slice::<[u8; 4], u8>;
            assert_eq!(sad_of_4x4(a, b), sad::<4, 4>(flat(&a), 4, flat(&b), 4));
            let expected = [b, c].map(|block| satd::<4, 4>(flat(&a), 4, flat(&block), 4));
            assert_eq!(satd_of_two_4x4(&widen_4x4(&a), &[b, c]), expected);
            let [a, b] = [0, 16].map(|i| load::<16>(&samples[i..]));
            let halves = [0..8, 8..16].map(|half| {
                let differences = half.map(|i| i32::from(a.as_array_ref()[i].abs_diff(b.as_array_ref()[i])));
                differences.sum::<i32>()
            });
            for sums in [absolute_differences(a, b), portable_absolute_differences(a, b)] {
                let [a, b, c, d] = sums.to_array();
                assert_eq!([a + b, c + d], halves);
            }
        }
    }
}
