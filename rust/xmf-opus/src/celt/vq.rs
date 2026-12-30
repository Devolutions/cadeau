//! Vector quantization of the shape of the bands.

use super::coder::Spread;
use super::mode::MAX_BAND_LEN;
use super::pulses;
use super::vectors::inner_product;
use crate::math::cos;
use crate::range::{RangeDecoder, RangeEncoder};
use wide::{f32x4, f32x8, CmpGe};

const EPSILON: f32 = 1e-15;

/// Blocks of eight places.
const MAX_BLOCKS: usize = MAX_BAND_LEN.div_ceil(8);

/// Cosine of `x` quarters of a turn, divided by four.
#[inline]
pub(super) fn cos_norm(x: f32) -> f32 {
    cos(std::f64::consts::FRAC_PI_2 * f64::from(x)) as f32
}

fn rotate_pairs(x: &mut [f32], stride: usize, c: f32, s: f32) {
    if stride == 1 {
        rotate_neighbors(x, c, s);
        return;
    }
    // The pairs of `stride` places in a row are independent.
    let rotate = |first: &mut [f32], second: &mut [f32]| {
        for (x1, x2) in first.iter_mut().zip(second) {
            (*x1, *x2) = (c * *x1 - s * *x2, c * *x2 + s * *x1);
        }
    };
    let len = x.len();
    let mut start = 0;
    while start < len - stride {
        let (first, second) = x[start..len.min(start + 2 * stride)].split_at_mut(stride);
        rotate(first, second);
        start += stride;
    }
    let mut end = (len - stride).saturating_sub(stride);
    while end > 0 {
        let start = end.saturating_sub(stride);
        let (first, second) = x[start..end + stride].split_at_mut(stride);
        rotate(&mut first[..end - start], &mut second[..end - start]);
        end = start;
    }
}

/// [`rotate_pairs`] with a stride of 1.
fn rotate_neighbors(x: &mut [f32], c: f32, s: f32) {
    let Some(&first) = x.first() else { return };
    let len = x.len();
    // The value that both steps change stays in a register.
    let mut x1 = first;
    for i in 1..len {
        let x2 = x[i];
        x[i - 1] = c * x1 - s * x2;
        x1 = c * x2 + s * x1;
    }
    x[len - 1] = x1;
    if len < 3 {
        return;
    }
    let mut x2 = x[len - 2];
    for i in (1..len - 1).rev() {
        let x1 = x[i - 1];
        x[i] = c * x2 + s * x1;
        x2 = c * x1 - s * x2;
    }
    x[0] = x2;
}

/// Spreads the pulses over their neighbors, or puts them back together.
fn rotate(x: &mut [f32], back: bool, blocks: usize, pulses: usize, spread: Spread) {
    let factor = match spread {
        Spread::None => return,
        Spread::Light => 15,
        Spread::Normal => 10,
        Spread::Aggressive => 5,
    };
    let len = x.len();
    if 2 * pulses >= len {
        return;
    }
    let gain = len as f32 / (len + factor * pulses) as f32;
    let theta = 0.5 * (gain * gain);
    let c = cos_norm(theta);
    let s = cos_norm(1.0 - theta);
    let mut stride = 0;
    if len >= 8 * blocks {
        // About sqrt(len / blocks)
        stride = 1;
        while (stride * stride + stride) * blocks + (blocks >> 2) < len {
            stride += 1;
        }
    }
    let block_len = len / blocks;
    for block in x.chunks_exact_mut(block_len) {
        if back {
            if stride > 0 {
                rotate_pairs(block, stride, s, c);
            }
            rotate_pairs(block, 1, c, s);
        } else {
            rotate_pairs(block, 1, c, -s);
            if stride > 0 {
                rotate_pairs(block, stride, s, -c);
            }
        }
    }
}

/// Gives the values of the pulses an energy of `gain` squared.
fn scale_pulses(pulses: &[i32], x: &mut [f32], energy: f32, gain: f32) {
    let g = 1.0 / energy.sqrt() * gain;
    for (x, &pulse) in x.iter_mut().zip(pulses) {
        *x = pulse as f32 * g;
    }
}

/// Which short blocks have pulses.
fn collapse_mask(pulses: &[i32], blocks: usize) -> u32 {
    if blocks <= 1 {
        return 1;
    }
    let block_len = pulses.len() / blocks;
    pulses.chunks_exact(block_len).enumerate().fold(0, |mask, (i, block)| {
        mask | u32::from(block.iter().fold(0, |any, &pulse| any | pulse) != 0) << i
    })
}

/// The place `i` with the largest `(xy + x[i])^2 / (yy + y[i])`, as if each one was compared with the best one before it.
///
/// `estimates` is a buffer as long as `x`.
#[inline]
fn best_place(x: &[f32x8], y: &[f32x8], xy: f32, yy: f32, estimates: &mut [f32x8]) -> usize {
    /// More than twice the error of the estimates.
    const MARGIN: f32 = 0.002;
    /// Below this, the squares have less precision.
    const SMALLEST: f32 = 1e-15;

    // Most of the places are much worse than the best one, which estimates can tell.
    let (xy8, yy8) = (f32x8::splat(xy), f32x8::splat(yy));
    let mut highest = f32x8::ZERO;
    for ((&x, &y), estimate) in x.iter().zip(y).zip(&mut *estimates) {
        *estimate = (xy8 + x) * (yy8 + y).recip_sqrt();
        highest = estimate.fast_max(highest);
    }
    let [low, high]: [f32x4; 2] = bytemuck::cast(highest);
    let [a, b, c, d] = low.fast_max(high).to_array();
    let larger = |a: f32, b: f32| if a > b { a } else { b };
    let highest = larger(larger(a, b), larger(c, d));
    let is_first_valid = !x[0].as_array_ref()[0].is_nan();
    if !(highest > SMALLEST && highest < 1.0 / SMALLEST && is_first_valid) {
        return best_place_one_by_one(bytemuck::cast_slice(x), bytemuck::cast_slice(y), xy, yy);
    }
    let threshold = f32x8::splat(highest * (1.0 - MARGIN));

    let (x, y): (&[f32], &[f32]) = (bytemuck::cast_slice(x), bytemuck::cast_slice(y));
    let mut best = 0;
    let mut best_num = -1.0;
    let mut best_den = 1.0;
    // Usually, only one is close, but its place cannot be foreseen. That is why the test is for 64 places at once.
    for (group, estimates) in estimates.chunks(8).enumerate() {
        let mut close = 0u64;
        for (block, estimate) in estimates.iter().enumerate() {
            close |= (estimate.cmp_ge(threshold).move_mask() as u64) << (8 * block);
        }
        while close != 0 {
            let i = 64 * group + close.trailing_zeros() as usize;
            close &= close - 1;
            let num = (xy + x[i]) * (xy + x[i]);
            let den = yy + y[i];
            if best_den * num > den * best_num {
                best_den = den;
                best_num = num;
                best = i;
            }
        }
    }
    best
}

fn best_place_one_by_one(x: &[f32], y: &[f32], xy: f32, yy: f32) -> usize {
    let mut best = 0;
    let mut best_num = (xy + x[0]) * (xy + x[0]);
    let mut best_den = yy + y[0];
    for (i, (x, y)) in x.iter().zip(y).enumerate().skip(1) {
        let num = (xy + x) * (xy + x);
        let den = yy + y;
        if best_den * num > den * best_num {
            best_den = den;
            best_num = num;
            best = i;
        }
    }
    best
}

/// Finds the vector of `count` pulses that is the closest to the direction of `x`.
///
/// Returns the sum of the squares of the pulses.
pub(super) fn search(x: &[f32], pulses: &mut [i32], count: usize) -> f32 {
    let len = x.len();
    let pulses = &mut pulses[..len];
    let blocks = len.div_ceil(8);
    let mut magnitudes = [f32x8::ZERO; MAX_BLOCKS];
    let magnitudes = &mut magnitudes[..blocks];
    // Twice the pulses. After the end, they are so many that these places are never the best.
    let mut y = [f32x8::ZERO; MAX_BLOCKS];
    let y = &mut y[..blocks];
    bytemuck::cast_slice_mut::<_, f32>(y)[len..].fill(1e30);
    for (magnitude, x) in bytemuck::cast_slice_mut(magnitudes).iter_mut().zip(x) {
        *magnitude = x.abs();
    }
    let mut xy = 0.0f32;
    let mut yy = 0.0f32;
    let mut left = count as i32;

    // Starts with a projection.
    if count > len >> 1 {
        let magnitudes: &mut [f32] = &mut bytemuck::cast_slice_mut(magnitudes)[..len];
        let y: &mut [f32] = bytemuck::cast_slice_mut(y);
        let mut sum = 0.0;
        for &x in &*magnitudes {
            sum += x;
        }
        if !(sum > EPSILON && sum < 64.0) {
            magnitudes.fill(0.0);
            magnitudes[0] = 1.0;
            sum = 1.0;
        }
        let factor = (count as f32 + 0.8) * (1.0 / sum);
        for ((&x, pulse), y) in magnitudes.iter().zip(&mut *pulses).zip(y) {
            *pulse = (factor * x) as i32; // Not negative
            *y = *pulse as f32;
            yy += *y * *y;
            xy += x * *y;
            *y *= 2.0;
            left -= *pulse;
        }
    } else {
        pulses.fill(0);
    }

    // Only with values that are not numbers.
    if left > len as i32 + 3 {
        let extra = left as f32;
        yy += extra * extra;
        yy += extra * y[0].as_array_ref()[0];
        pulses[0] += left;
        left = 0;
    }

    let mut estimates = [f32x8::ZERO; MAX_BLOCKS];
    let estimates = &mut estimates[..blocks];
    for _ in 0..left {
        yy += 1.0;
        let best = best_place(magnitudes, y, xy, yy, estimates);
        let y: &mut f32 = &mut bytemuck::cast_slice_mut::<_, f32>(y)[best];
        xy += bytemuck::cast_slice::<_, f32>(magnitudes)[best];
        yy += *y;
        *y += 2.0;
        pulses[best] += 1;
    }

    for (pulse, &x) in pulses.iter_mut().zip(x) {
        // Without a branch, because signs cannot be foreseen
        let sign = -i32::from(x < 0.0);
        *pulse = (*pulse ^ sign) - sign;
    }
    yy
}

/// Writes `x` as `count` pulses. With `resynth`, `x` becomes what the decoder gets, and otherwise its values are
/// lost.
pub(super) fn quantize(
    x: &mut [f32],
    count: usize,
    spread: Spread,
    blocks: usize,
    range: &mut RangeEncoder,
    gain: f32,
    resynth: bool,
) -> u32 {
    let mut pulses = [0; MAX_BAND_LEN];
    let pulses = &mut pulses[..x.len()];
    rotate(x, false, blocks, count, spread);
    let energy = search(x, pulses, count);
    let mask = collapse_mask(pulses, blocks);
    pulses::encode(pulses, count, range);
    if resynth {
        scale_pulses(pulses, x, energy, gain);
        rotate(x, true, blocks, count, spread);
    }
    mask
}

pub(super) fn dequantize(
    x: &mut [f32],
    count: usize,
    spread: Spread,
    blocks: usize,
    range: &mut RangeDecoder<'_>,
    gain: f32,
) -> u32 {
    let mut pulses = [0; MAX_BAND_LEN];
    let pulses = &mut pulses[..x.len()];
    let energy = pulses::decode(pulses, count, range);
    scale_pulses(pulses, x, energy, gain);
    rotate(x, true, blocks, count, spread);
    collapse_mask(pulses, blocks)
}

/// Gives `x` an energy of `gain` squared.
pub(super) fn renormalize(x: &mut [f32], gain: f32) {
    let energy = EPSILON + inner_product(x, x);
    let g = 1.0 / energy.sqrt() * gain;
    for x in x {
        *x *= g;
    }
}

/// Arc tangent of `y / x`, where 1 is a quarter of a turn. Both are positive.
fn angle(y: f32, x: f32) -> f32 {
    fn atan(x: f32) -> f32 {
        let x2 = x * x;
        let mut sum = -4.355_406e-3f32;
        for factor in [
            2.304_013_6e-2,
            -5.777_359e-2,
            9.794_234_5e-2,
            -1.397_658_3e-1,
            1.996_270_4e-1,
            -3.333_166e-1,
        ] {
            sum = factor + x2 * sum;
        }
        std::f32::consts::FRAC_2_PI * (x + x * x2 * sum)
    }
    if x * x + y * y < 1e-18 {
        0.0
    } else if y < x {
        atan(y / x)
    } else {
        1.0 - atan(x / y)
    }
}

/// How the energy is shared by two halves, or by the middle and the side of two channels: 0 is all in the first one,
/// and 16384 is all in the second one.
pub(super) fn energy_angle(x: &[f32], y: &[f32], stereo: bool) -> i32 {
    let (first, second) = if stereo {
        let mut sums = (0.0, 0.0);
        for (x, y) in x.iter().zip(y) {
            let (middle, side) = (x + y, x - y);
            sums.0 += middle * middle;
            sums.1 += side * side;
        }
        sums
    } else {
        (inner_product(x, x), inner_product(y, y))
    };
    (0.5 + 1_073_741_824.0 * angle(second.sqrt(), first.sqrt())).floor() as i32 >> 16
}
