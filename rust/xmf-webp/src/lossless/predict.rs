//! Prediction of a pixel from its neighbors, four components at a time.

use wide::{i16x8, u8x16, CmpGt};

/// Prediction of a row before the first one, and of modes that do not exist.
pub(super) const BLACK: u32 = 0xff00_0000;

/// The neighbors of a pixel. Each is in the first four bytes of its vector.
#[derive(Clone, Copy)]
struct Neighbors {
    left: u8x16,
    above_left: u8x16,
    above: u8x16,
    above_right: u8x16,
}

/// Replaces residuals by pixels.
///
/// `above` has the row above, from one pixel before the first one to one after the last one.
pub(super) fn add_prediction(mode: u32, left: u32, above: &[u32], row: &mut [u32]) {
    let above = &above[..row.len() + 2];
    match mode {
        1 => {
            let mut left = load(left);
            for pixel in row {
                left += load(*pixel);
                *pixel = store(left);
            }
        }
        2 => add_above(row, &above[1..], |[above, _]| above),
        3 => add_above(row, &above[1..], |[_, above_right]| above_right),
        4 => add_above(row, above, |[above_left, _]| above_left),
        5 => add_neighbors(left, above, row, |n| average(average(n.left, n.above_right), n.above)),
        6 => add_neighbors(left, above, row, |n| average(n.left, n.above_left)),
        7 => add_neighbors(left, above, row, |n| average(n.left, n.above)),
        8 => add_above(row, above, |[above_left, above]| average_pixels(above_left, above)),
        9 => add_above(row, &above[1..], |[above, above_right]| {
            average_pixels(above, above_right)
        }),
        10 => add_neighbors(left, above, row, |n| {
            average(average(n.left, n.above_left), average(n.above, n.above_right))
        }),
        11 => add_neighbors(left, above, row, select),
        12 => add_neighbors(left, above, row, |n| {
            let change = widen(n.above) - widen(n.above_left);
            narrow(widen(n.left) + change)
        }),
        13 => add_neighbors(left, above, row, |n| {
            let mean = widen(average(n.left, n.above));
            let above_left = widen(n.above_left);
            // Half of the difference, rounded to zero.
            let half = (mean - above_left - above_left.cmp_gt(mean)) >> 1;
            narrow(mean + half)
        }),
        _ => {
            for pixel in row {
                *pixel = add_pixels(*pixel, BLACK);
            }
        }
    }
}

/// Adds predictions that depend on two pixels of the row above. The compiler does it for many pixels at a time.
#[inline(always)]
fn add_above(row: &mut [u32], above: &[u32], predict: impl Fn([u32; 2]) -> u32) {
    let next = &above[1..];
    for ((pixel, &a), &b) in row.iter_mut().zip(above).zip(next) {
        *pixel = add_pixels(*pixel, predict([a, b]));
    }
}

/// Adds predictions that depend on the previous pixel.
#[inline(always)]
fn add_neighbors(left: u32, above: &[u32], row: &mut [u32], predict: impl Fn(Neighbors) -> u8x16) {
    let mut neighbors = Neighbors {
        left: load(left),
        above_left: load(above[0]),
        above: load(above[1]),
        above_right: load(above[1]),
    };
    for (pixel, &above_right) in row.iter_mut().zip(&above[2..]) {
        neighbors.above_right = load(above_right);
        neighbors.left = load(*pixel) + predict(neighbors);
        *pixel = store(neighbors.left);
        neighbors.above_left = neighbors.above;
        neighbors.above = neighbors.above_right;
    }
}

/// Adds the components, modulo 256.
#[inline(always)]
pub(super) fn add_pixels(a: u32, b: u32) -> u32 {
    let alpha_green = (a & 0xff00_ff00).wrapping_add(b & 0xff00_ff00);
    let red_blue = (a & 0x00ff_00ff) + (b & 0x00ff_00ff);
    alpha_green & 0xff00_ff00 | red_blue & 0x00ff_00ff
}

/// Means of the components, rounded down.
#[inline(always)]
fn average_pixels(a: u32, b: u32) -> u32 {
    (((a ^ b) & 0xfefe_fefe) >> 1) + (a & b)
}

#[inline(always)]
fn load(pixel: u32) -> u8x16 {
    bytemuck::cast([pixel, 0, 0, 0])
}

#[inline(always)]
fn store(pixel: u8x16) -> u32 {
    bytemuck::cast::<_, [u32; 4]>(pixel)[0]
}

#[inline(always)]
fn widen(pixel: u8x16) -> i16x8 {
    bytemuck::cast(u8x16::unpack_low(pixel, u8x16::ZERO))
}

#[inline(always)]
fn narrow(pixel: i16x8) -> u8x16 {
    u8x16::narrow_i16x8(pixel, pixel)
}

/// Means of the components, rounded down.
#[inline(always)]
fn average(a: u8x16, b: u8x16) -> u8x16 {
    crate::simd::average(a, b) - ((a ^ b) & u8x16::splat(1))
}

/// The pixel above or the one on the left, whichever is nearer to what a plane would give.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[inline(always)]
fn select(n: Neighbors) -> u8x16 {
    use safe_arch::{bitand_m128i, bitandnot_m128i, bitor_m128i, cmp_gt_mask_i32_m128i, sum_of_u8_abs_diff_m128i};

    let [left, above_left, above] = [n.left, n.above_left, n.above].map(bytemuck::cast::<u8x16, safe_arch::m128i>);
    let use_left = cmp_gt_mask_i32_m128i(
        sum_of_u8_abs_diff_m128i(left, above_left),
        sum_of_u8_abs_diff_m128i(above, above_left),
    );
    bytemuck::cast(bitor_m128i(
        bitand_m128i(use_left, left),
        bitandnot_m128i(use_left, above),
    ))
}

/// The pixel above or the one on the left, whichever is nearer to what a plane would give.
#[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
#[inline(always)]
fn select(n: Neighbors) -> u8x16 {
    let distance = |pixel: u8x16| {
        let (pixel, above_left) = (store(pixel).to_le_bytes(), store(n.above_left).to_le_bytes());
        let differences = pixel.iter().zip(above_left).map(|(&a, b)| u32::from(a.abs_diff(b)));
        differences.sum::<u32>()
    };
    if distance(n.left) > distance(n.above) {
        n.left
    } else {
        n.above
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The predictions, as the specification describes them.
    fn predict(mode: u32, left: u32, above_left: u32, above: u32, above_right: u32) -> u32 {
        let [l, tl, t, tr] = [left, above_left, above, above_right].map(|pixel| pixel.to_le_bytes().map(i32::from));
        let each = |f: &dyn Fn(usize) -> i32| {
            u32::from_le_bytes([0, 1, 2, 3].map(|i| u8::try_from(f(i).clamp(0, 255)).expect("a byte")))
        };
        match mode {
            1 => left,
            2 => above,
            3 => above_right,
            4 => above_left,
            5 => each(&|i| ((l[i] + tr[i]) / 2 + t[i]) / 2),
            6 => each(&|i| (l[i] + tl[i]) / 2),
            7 => each(&|i| (l[i] + t[i]) / 2),
            8 => each(&|i| (tl[i] + t[i]) / 2),
            9 => each(&|i| (t[i] + tr[i]) / 2),
            10 => each(&|i| ((l[i] + tl[i]) / 2 + (t[i] + tr[i]) / 2) / 2),
            11 => {
                let distance = |to: [i32; 4]| (0..4).map(|i| (l[i] + t[i] - tl[i] - to[i]).abs()).sum::<i32>();
                if distance(l) < distance(t) {
                    left
                } else {
                    above
                }
            }
            12 => each(&|i| l[i] + t[i] - tl[i]),
            13 => each(&|i| {
                let mean = (l[i] + t[i]) / 2;
                mean + (mean - tl[i]) / 2
            }),
            _ => BLACK,
        }
    }

    #[test]
    fn predictions_are_those_of_the_specification() {
        let mut seed = 1u32;
        let mut random = || {
            seed = seed.wrapping_mul(0x915f_77f5).wrapping_add(1);
            // Some equal components.
            let pixel = seed ^ seed >> 15;
            if pixel & 0x300 == 0 {
                pixel & 0x0101_0101
            } else {
                pixel
            }
        };
        for mode in 0..16 {
            for len in [1, 2, 7, 64, 333] {
                let above: Vec<u32> = (0..len + 2).map(|_| random()).collect();
                let residuals: Vec<u32> = (0..len).map(|_| random()).collect();
                let first_left = random();
                let mut row = residuals.clone();
                add_prediction(mode, first_left, &above, &mut row);
                let mut left = first_left;
                for x in 0..len {
                    let prediction = predict(mode, left, above[x], above[x + 1], above[x + 2]);
                    left = add_pixels(residuals[x], prediction);
                    assert_eq!(row[x], left, "mode {mode}, pixel {x}");
                }
            }
        }
    }
}
