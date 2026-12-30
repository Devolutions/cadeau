//! Measures of the difference between blocks of samples.

use bytemuck::cast;
use wide::{i16x8, i32x4, u8x16};

use crate::common::lanes::{load, swap_4x4_pair, widen_first, widen_last};

/// Sums of absolute differences: the sum of the lanes is the total.
#[inline(always)]
fn absolute_differences(a: u8x16, b: u8x16) -> i32x4 {
    // The compiler does not find this instruction in most loops.
    #[cfg(target_feature = "sse2")]
    let sums = cast(safe_arch::sum_of_u8_abs_diff_m128i(cast(a), cast(b)));
    #[cfg(not(target_feature = "sse2"))]
    let sums = portable_absolute_differences(a, b);
    sums
}

#[cfg(any(test, not(target_feature = "sse2")))]
#[inline(always)]
fn portable_absolute_differences(a: u8x16, b: u8x16) -> i32x4 {
    let differences = a.saturating_sub(b) | b.saturating_sub(a);
    (widen_first(differences) + widen_last(differences)).dot(i16x8::splat(1))
}

/// Sum of the absolute differences between two blocks of `W` columns and `H` rows.
#[inline]
pub(super) fn sad<const W: usize, const H: usize>(a: &[u8], a_stride: usize, b: &[u8], b_stride: usize) -> i32 {
    // One check is then enough for all the rows.
    let a = &a[..(H - 1) * a_stride + W];
    let b = &b[..(H - 1) * b_stride + W];
    let mut sums = i32x4::ZERO;
    for y in 0..H {
        sums += absolute_differences(load::<W>(&a[y * a_stride..]), load::<W>(&b[y * b_stride..]));
    }
    sums.reduce_add()
}

/// Half of the sum of the absolute values of the Hadamard transforms of the 4x4 blocks of the differences.
#[inline]
pub(super) fn satd<const W: usize, const H: usize>(a: &[u8], a_stride: usize, b: &[u8], b_stride: usize) -> i32 {
    let a = &a[..(H - 1) * a_stride + W];
    let b = &b[..(H - 1) * b_stride + W];
    let mut sum = i32x4::ZERO;
    for y in (0..H).step_by(4) {
        let rows: [[i16x8; 2]; 4] = std::array::from_fn(|i| {
            let a = load::<W>(&a[(y + i) * a_stride..]);
            let b = load::<W>(&b[(y + i) * b_stride..]);
            [
                widen_first(a) - widen_first(b),
                if W > 8 {
                    widen_last(a) - widen_last(b)
                } else {
                    i16x8::ZERO
                },
            ]
        });
        sum += satd_of_pair(rows.map(|row| row[0]));
        if W > 8 {
            sum += satd_of_pair(rows.map(|row| row[1]));
        }
    }
    sum.reduce_add()
}

/// The same for two blocks of 4x4 differences next to each other. The sum of a block is always even, because all its
/// values have the same parity, so there is nothing to round.
#[inline(always)]
fn satd_of_pair(rows: [i16x8; 4]) -> i32x4 {
    let sums_and_differences = |[a, b, c, d]: [i16x8; 4]| [a + c, b + d, a - c, b - d];
    let [a, b, c, d] = sums_and_differences(rows);
    let [a, b, c, d] = sums_and_differences(swap_4x4_pair([a + b, a - b, c + d, c - d]));
    // `|a + b| + |a - b|` is twice the largest of `|a|` and `|b|`.
    (a.abs().max(b.abs()) + c.abs().max(d.abs())).dot(i16x8::splat(1))
}

#[cfg(test)]
mod tests {
    use super::*;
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
        }
    }

    #[test]
    fn same_as_the_definitions() {
        check::<16, 16>();
        check::<16, 8>();
        check::<8, 16>();
        check::<8, 8>();
        check::<4, 4>();
        for samples in test_samples(32) {
            let [a, b] = [0, 16].map(|i| load::<16>(&samples[i..]));
            assert_eq!(
                portable_absolute_differences(a, b).reduce_add(),
                absolute_differences(a, b).reduce_add()
            );
        }
    }
}
