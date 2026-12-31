//! Differences between pixels and their predictions, four pixels at a time.

use wide::{i16x8, u8x16, CmpGt};

use super::simd::load;
use super::transform::sub_pixels;
use crate::lossless::predict::BLACK;
use crate::simd::average as average_up;

/// The neighbors of four pixels.
struct Neighbors {
    left: u8x16,
    above_left: u8x16,
    above: u8x16,
    above_right: u8x16,
}

/// Writes the differences between pixels of a row, from `x`, and their predictions.
pub(super) fn write_residuals(mode: u32, argb: &[u32], width: usize, x: usize, y: usize, residuals: &mut [u32]) {
    let start = y * width + x;
    let (skipped, mode) = match (x, y) {
        (0, 0) => {
            residuals[0] = sub_pixels(argb[0], BLACK);
            (1, 1)
        }
        // The first pixel of a row is predicted from the one above.
        (0, _) => {
            residuals[0] = sub_pixels(argb[start], argb[start - width]);
            (1, mode)
        }
        (_, 0) => (0, 1),
        _ => (0, mode),
    };
    let residuals = &mut residuals[skipped..];
    if residuals.is_empty() {
        return;
    }
    let start = start + skipped;
    let row = &argb[start - 1..start + residuals.len()];
    if mode == 1 {
        for (residual, pair) in residuals.iter_mut().zip(row.windows(2)) {
            *residual = sub_pixels(pair[1], pair[0]);
        }
        return;
    }
    let above = &argb[start - width - 1..];
    match mode {
        2 => write(row, above, residuals, |n| n.above),
        3 => write(row, above, residuals, |n| n.above_right),
        4 => write(row, above, residuals, |n| n.above_left),
        5 => write(row, above, residuals, |n| {
            average(average(n.left, n.above_right), n.above)
        }),
        6 => write(row, above, residuals, |n| average(n.left, n.above_left)),
        7 => write(row, above, residuals, |n| average(n.left, n.above)),
        8 => write(row, above, residuals, |n| average(n.above_left, n.above)),
        9 => write(row, above, residuals, |n| average(n.above, n.above_right)),
        10 => write(row, above, residuals, |n| {
            average(average(n.left, n.above_left), average(n.above, n.above_right))
        }),
        11 => write(row, above, residuals, select),
        12 => write(row, above, residuals, |n| {
            in_halves([n.left, n.above, n.above_left], |[left, above, above_left]| {
                left + (above - above_left)
            })
        }),
        13 => write(row, above, residuals, |n| {
            in_halves(
                [average(n.left, n.above), n.above_left, n.left],
                |[mean, above_left, _]| {
                    // Half of the difference, rounded to zero.
                    mean + ((mean - above_left - above_left.cmp_gt(mean)) >> 1)
                },
            )
        }),
        _ => write(row, above, residuals, |_| bytemuck::cast([BLACK; 4])),
    }
}

/// `row` and `above` start one pixel before the first residual. `above` can end before its last neighbor.
#[inline(always)]
fn write(row: &[u32], above: &[u32], residuals: &mut [u32], predict: impl Fn(Neighbors) -> u8x16) {
    let len = residuals.len();
    let whole = len / 4 * 4;
    let write_four = |row: [&[u32]; 2], above: [&[u32]; 3]| {
        let prediction = predict(Neighbors {
            left: load(row[0]),
            above_left: load(above[0]),
            above: load(above[1]),
            above_right: load(above[2]),
        });
        bytemuck::cast::<_, [u32; 4]>(load(row[1]) - prediction)
    };
    if whole > 0 {
        let row = row[..whole].chunks_exact(4).zip(row[1..=whole].chunks_exact(4));
        let above_parts = above[..whole].chunks_exact(4).zip(above[1..=whole].chunks_exact(4));
        let above_parts = above_parts.zip(above[2..].chunks_exact(4));
        for ((to, (left, pixels)), ((above_left, above), above_right)) in
            residuals.chunks_exact_mut(4).zip(row).zip(above_parts)
        {
            to.copy_from_slice(&write_four([left, pixels], [above_left, above, above_right]));
        }
    }
    let rest = &mut residuals[whole..];
    if !rest.is_empty() {
        let mut last_row = [0; 5];
        let mut last_above = [0; 6];
        last_row[..=rest.len()].copy_from_slice(&row[whole..]);
        let above = &above[whole..];
        let above = &above[..above.len().min(rest.len() + 2)];
        last_above[..above.len()].copy_from_slice(above);
        let last = write_four(
            [&last_row, &last_row[1..]],
            [&last_above, &last_above[1..], &last_above[2..]],
        );
        rest.copy_from_slice(&last[..rest.len()]);
    }
}

/// Means of the components, rounded down.
#[inline(always)]
fn average(a: u8x16, b: u8x16) -> u8x16 {
    average_up(a, b) - ((a ^ b) & u8x16::splat(1))
}

/// Computes with 16 bits.
#[inline(always)]
fn in_halves(pixels: [u8x16; 3], compute: impl Fn([i16x8; 3]) -> i16x8) -> u8x16 {
    let low = compute(pixels.map(|pixels| bytemuck::cast(u8x16::unpack_low(pixels, u8x16::ZERO))));
    let high = compute(pixels.map(|pixels| bytemuck::cast(u8x16::unpack_high(pixels, u8x16::ZERO))));
    u8x16::narrow_i16x8(low, high)
}

/// The pixel above or the one on the left, whichever is nearer to what a plane would give.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[inline(always)]
fn select(n: Neighbors) -> u8x16 {
    use safe_arch::{
        cmp_gt_mask_i32_m128i, m128i, pack_i32_to_i16_m128i, sum_of_u8_abs_diff_m128i, unpack_high_i32_m128i,
        unpack_low_i32_m128i,
    };

    let [left, above_left, above] = [n.left, n.above_left, n.above].map(bytemuck::cast::<u8x16, m128i>);
    // The other half of each sum is zero, because it has the same pixels.
    let distances = |pixels: m128i| {
        let sum = |unpack: fn(m128i, m128i) -> m128i| {
            sum_of_u8_abs_diff_m128i(unpack(pixels, pixels), unpack(above_left, pixels))
        };
        pack_i32_to_i16_m128i(sum(unpack_low_i32_m128i), sum(unpack_high_i32_m128i))
    };
    let use_left: u8x16 = bytemuck::cast(cmp_gt_mask_i32_m128i(distances(left), distances(above)));
    n.above ^ ((n.above ^ n.left) & use_left)
}

/// The pixel above or the one on the left, whichever is nearer to what a plane would give.
#[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
#[inline(always)]
fn select(n: Neighbors) -> u8x16 {
    let [left, above_left, above] =
        [n.left, n.above_left, n.above].map(|pixels| bytemuck::cast::<_, [[u8; 4]; 4]>(pixels));
    let selected: [[u8; 4]; 4] = core::array::from_fn(|i| {
        let distance = |pixel: [u8; 4]| {
            let differences = pixel.iter().zip(above_left[i]).map(|(&a, b)| u32::from(a.abs_diff(b)));
            differences.sum::<u32>()
        };
        if distance(left[i]) > distance(above[i]) {
            left[i]
        } else {
            above[i]
        }
    });
    bytemuck::cast(selected)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lossless::predict::add_prediction;

    #[test]
    fn predictions_give_the_pixels_back() {
        let mut seed = 1u32;
        for width in [1, 2, 3, 4, 5, 9, 31] {
            let argb: Vec<u32> = (0..width * 3)
                .map(|_| {
                    seed = seed.wrapping_mul(0x915f_77f5).wrapping_add(1);
                    seed ^ seed >> 15
                })
                .collect();
            for mode in 0..14 {
                let mut row = vec![0; width];
                write_residuals(mode, &argb, width, 0, 2, &mut row);
                let expected = &argb[2 * width..];
                if width > 1 {
                    assert_eq!(crate::lossless::predict::add_pixels(row[0], argb[width]), expected[0]);
                    add_prediction(mode, expected[0], &argb[width..], &mut row[1..]);
                    assert_eq!(row[1..], expected[1..], "mode {mode}, width {width}");
                }
            }
        }
    }
}
