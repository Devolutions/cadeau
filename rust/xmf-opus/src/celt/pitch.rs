//! Search of the period of a signal.

use super::lpc;
use super::vectors::{correlate, dual_inner_product, inner_product};

/// Samples of the longest signal at half the rate.
pub(super) const MAX_HALF_LEN: usize = 1024;

/// Changes a signal to half its rate, with a flatter spectrum. The channels are added.
pub(super) fn downsample(channels: &[&[f32]], out: &mut [f32]) {
    /// The order of the filter.
    const ORDER: usize = 5;

    out.fill(0.0);
    for (c, x) in channels.iter().enumerate() {
        let first = 0.25 * x[1] + 0.5 * x[0];
        if c == 0 {
            out[0] = first;
        } else {
            out[0] += first;
        }
        // `x[2 * i - 1]` and `x[2 * i]`, then `x[2 * i]` and `x[2 * i + 1]`
        let pairs = x[1..].chunks_exact(2).zip(x[2..].chunks_exact(2));
        for (out, (before, after)) in out[1..].iter_mut().zip(pairs) {
            let value = 0.25 * before[0] + 0.25 * after[1] + 0.5 * before[1];
            if c == 0 {
                *out = value;
            } else {
                *out += value;
            }
        }
    }
    let mut autocorrelation = [0.0; 5];
    lpc::autocorrelate(out, None, &mut autocorrelation);
    autocorrelation[0] *= 1.0001;
    for (i, value) in autocorrelation.iter_mut().enumerate().skip(1) {
        *value -= *value * (0.008 * i as f32) * (0.008 * i as f32);
    }
    let mut lpc: [f32; 4] = lpc::coefficients(&autocorrelation);
    let mut scale = 1.0;
    for value in &mut lpc {
        scale *= 0.9;
        *value *= scale;
    }
    let filter = [
        lpc[0] + 0.8,
        lpc[1] + 0.8 * lpc[0],
        lpc[2] + 0.8 * lpc[1],
        lpc[3] + 0.8 * lpc[2],
        0.8 * lpc[3],
    ];
    let mut input = [0.0; ORDER + MAX_HALF_LEN];
    let input = &mut input[..ORDER + out.len()];
    input[ORDER..].copy_from_slice(out);
    for (out, input) in out.iter_mut().zip(input.windows(ORDER + 1)) {
        *out = input[5]
            + filter[0] * input[4]
            + filter[1] * input[3]
            + filter[2] * input[2]
            + filter[3] * input[1]
            + filter[4] * input[0];
    }
}

/// The two best offsets.
fn best_offsets(correlations: &[f32], y: &[f32], len: usize) -> [usize; 2] {
    let mut energy = 1.0;
    for y in &y[..len] {
        energy += y * y;
    }
    let mut best = [0, 1];
    let mut best_num = [-1.0; 2];
    let mut best_den = [0.0; 2];
    for (i, &correlation) in correlations.iter().enumerate() {
        if correlation > 0.0 {
            let scaled = correlation * 1e-12;
            let num = scaled * scaled;
            if num * best_den[1] > best_num[1] * energy {
                if num * best_den[0] > best_num[0] * energy {
                    best = [i, best[0]];
                    best_num = [num, best_num[0]];
                    best_den = [energy, best_den[0]];
                } else {
                    best[1] = i;
                    best_num[1] = num;
                    best_den[1] = energy;
                }
            }
        }
        energy += y[i + len] * y[i + len] - y[i] * y[i];
        if !(energy > 1.0) {
            energy = 1.0;
        }
    }
    best
}

/// The offset of `y` where it is the most like `x`, both at half the rate. The result is at the full rate.
pub(super) fn search(x: &[f32], y: &[f32], len: usize, max_offset: usize) -> usize {
    let mut x4 = [0.0; MAX_HALF_LEN / 2];
    let mut y4 = [0.0; MAX_HALF_LEN / 2];
    let mut correlations = [0.0; MAX_HALF_LEN];
    let x4 = &mut x4[..len >> 2];
    let y4 = &mut y4[..(len + max_offset) >> 2];
    for (x4, x) in x4.iter_mut().zip(x.iter().step_by(2)) {
        *x4 = *x;
    }
    for (y4, y) in y4.iter_mut().zip(y.iter().step_by(2)) {
        *y4 = *y;
    }
    let coarse = &mut correlations[..max_offset >> 2];
    correlate(x4, y4, coarse);
    let best = best_offsets(coarse, y4, len >> 2);

    let fine = &mut correlations[..max_offset >> 1];
    for (i, value) in fine.iter_mut().enumerate() {
        *value = if best.iter().any(|&best| i.abs_diff(2 * best) <= 2) {
            let sum = inner_product(&x[..len >> 1], &y[i..]);
            if -1.0 > sum {
                -1.0
            } else {
                sum
            }
        } else {
            0.0
        };
    }
    let [best, _] = best_offsets(fine, y, len >> 1);
    if best > 0 && best < (max_offset >> 1) - 1 {
        let (a, b, c) = (fine[best - 1], fine[best], fine[best + 1]);
        if c - a > 0.7 * (b - a) {
            return 2 * best - 1;
        } else if a - c > 0.7 * (b - c) {
            return 2 * best + 1;
        }
    }
    2 * best
}

fn gain(xy: f32, xx: f32, yy: f32) -> f32 {
    xy / (1.0 + xx * yy).sqrt()
}

fn max(a: f32, b: f32) -> f32 {
    if a > b {
        a
    } else {
        b
    }
}

/// Looks for a period that divides `period`. `x` is at half the rate, and has `max_period / 2` samples of history.
///
/// Returns the period and its gain.
pub(super) fn remove_doubling(
    x: &[f32],
    max_period: usize,
    min_period: usize,
    len: usize,
    period: usize,
    previous_period: usize,
    previous_gain: f32,
) -> (usize, f32) {
    const SECOND_CHECK: [usize; 16] = [0, 0, 3, 2, 3, 2, 5, 2, 3, 2, 3, 2, 5, 2, 3, 2];
    let start = max_period / 2;
    let half_min = min_period / 2;
    let previous_period = previous_period / 2;
    let len = len / 2;
    let period = (period / 2).min(start - 1);
    let current = &x[start..start + len];
    let past = |period: usize| &x[start - period..start - period + len];
    let (xx, mut best_xy) = dual_inner_product(current, current, past(period));
    let mut energies = [0.0; MAX_HALF_LEN + 1];
    energies[0] = xx;
    let mut yy = xx;
    for i in 1..=start {
        let (new, old) = (x[start - i], x[start + len - i]);
        yy = yy + new * new - old * old;
        energies[i] = max(0.0, yy);
    }
    let mut best_yy = energies[period];
    let first_gain = gain(best_xy, xx, best_yy);
    let mut best_gain = first_gain;
    let mut best = period;
    for k in 2..=15 {
        let shorter = (2 * period + k) / (2 * k);
        if shorter < half_min {
            break;
        }
        let other = if k == 2 {
            if shorter + period > start {
                period
            } else {
                period + shorter
            }
        } else {
            (2 * SECOND_CHECK[k] * period + k) / (2 * k)
        };
        let (xy, xy2) = dual_inner_product(current, past(shorter), past(other));
        let xy = 0.5 * (xy + xy2);
        let yy = 0.5 * (energies[shorter] + energies[other]);
        let new_gain = gain(xy, xx, yy);
        let distance = shorter.abs_diff(previous_period);
        let continuity = if distance <= 1 {
            previous_gain
        } else if distance <= 2 && 5 * k * k < period {
            0.5 * previous_gain
        } else {
            0.0
        };
        // Short periods need a higher gain.
        let threshold = if shorter < 3 * half_min {
            max(0.4, 0.85 * first_gain - continuity)
        } else {
            max(0.3, 0.7 * first_gain - continuity)
        };
        if new_gain > threshold {
            best_xy = xy;
            best_yy = yy;
            best = shorter;
            best_gain = new_gain;
        }
    }
    best_xy = max(0.0, best_xy);
    let mut result_gain = if best_yy <= best_xy {
        1.0
    } else {
        best_xy / (best_yy + 1.0)
    };
    let [a, b, c] = [1, 0, -1isize].map(|offset| {
        let from = (start - best) as isize + offset;
        inner_product(current, &x[from as usize..][..len])
    });
    if result_gain > best_gain {
        result_gain = best_gain;
    }
    let result = if c - a > 0.7 * (b - a) {
        2 * best + 1
    } else if a - c > 0.7 * (b - c) {
        2 * best - 1
    } else {
        2 * best
    };
    (result.max(min_period), result_gain)
}
