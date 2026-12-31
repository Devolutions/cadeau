//! Floating point signal processing. The order of the operations matters for the exact results.

use crate::math;
use crate::silk::fixed::sat16;
use crate::silk::MAX_LPC_ORDER;
use wide::f64x4;

/// The highest order of the noise shaping filters.
pub(super) const MAX_SHAPING_ORDER: usize = 24;

/// Rounds to the nearest integer, and to an even one in the middle of two integers.
#[inline]
pub(super) fn round(x: f32) -> i32 {
    // After this addition, the lowest bit has the value 1.
    const OFFSET: f64 = 6_755_399_441_055_744.0; // 1.5 * 2^52
    (f64::from(x) + OFFSET).to_bits() as i32
}

pub(super) fn to_i16(out: &mut [i16], input: &[f32]) {
    for (out, &x) in out.iter_mut().zip(input) {
        *out = sat16(round(x));
    }
}

pub(super) fn to_f32(out: &mut [f32], input: &[i16]) {
    for (out, &x) in out.iter_mut().zip(input) {
        *out = f32::from(x);
    }
}

/// The product of two signals, added in groups of 4.
pub(super) fn inner_product(a: &[f32], b: &[f32]) -> f64 {
    add_products(0.0, a, b)
}

/// Adds [`inner_product`] to `sum`.
fn add_products(mut sum: f64, a: &[f32], b: &[f32]) -> f64 {
    let b = &b[..a.len()];
    let (a_groups, b_groups) = (a.chunks_exact(4), b.chunks_exact(4));
    let rest = a_groups.remainder().iter().zip(b_groups.remainder());
    for (a, b) in a_groups.zip(b_groups) {
        sum += f64::from(a[0]) * f64::from(b[0])
            + f64::from(a[1]) * f64::from(b[1])
            + f64::from(a[2]) * f64::from(b[2])
            + f64::from(a[3]) * f64::from(b[3]);
    }
    for (&a, &b) in rest {
        sum += f64::from(a) * f64::from(b);
    }
    sum
}

/// [`inner_product`] of `x` with `y`, `y[1..]`, `y[2..]` and so on, each one up to the end of one of the signals.
pub(super) fn inner_products(out: &mut [f64], x: &[f32], y: &[f32]) {
    let mut groups = out.chunks_exact_mut(4);
    let mut offset = 0;
    for out in &mut groups {
        let y = &y[offset..];
        // What all four have
        let common = x.len().min(y.len() - 3) & !3;
        let mut sums = f64x4::ZERO;
        for (x, y) in x[..common].chunks_exact(4).zip(y.windows(7).step_by(4)) {
            let product = |i: usize| {
                let y = [y[i], y[i + 1], y[i + 2], y[i + 3]];
                f64x4::splat(f64::from(x[i])) * f64x4::new(y.map(f64::from))
            };
            sums += product(0) + product(1) + product(2) + product(3);
        }
        for ((k, out), sum) in out.iter_mut().enumerate().zip(sums.to_array()) {
            let y = &y[k..];
            let len = x.len().min(y.len());
            *out = add_products(sum, &x[common..len], &y[common..len]);
        }
        offset += 4;
    }
    for out in groups.into_remainder() {
        let y = &y[offset..];
        let len = x.len().min(y.len());
        *out = inner_product(&x[..len], &y[..len]);
        offset += 1;
    }
}

pub(super) fn energy(x: &[f32]) -> f64 {
    inner_product(x, x)
}

/// The products of `x` and `y`, for each delay of `y`, with less precision than [`inner_product`].
///
/// The order of the additions is the one of the SSE code of libopus. The length of `x` is a multiple of 4.
pub(super) fn cross_correlation(out: &mut [f32], x: &[f32], y: &[f32]) {
    debug_assert!(x.len() % 4 == 0);
    let mut start = 0;
    let mut groups = out.chunks_exact_mut(4);
    for out in &mut groups {
        let mut even = [0.0f32; 4];
        let mut odd = [0.0f32; 4];
        for (x, y) in x.chunks_exact(2).zip(y[start..].windows(5).step_by(2)) {
            for lane in 0..4 {
                even[lane] += x[0] * y[lane];
                odd[lane] += x[1] * y[lane + 1];
            }
        }
        for lane in 0..4 {
            out[lane] = even[lane] + odd[lane];
        }
        start += 4;
    }
    for out in groups.into_remainder() {
        let mut sums = [0.0f32; 4];
        for (x, y) in x.chunks_exact(4).zip(y[start..].chunks_exact(4)) {
            for lane in 0..4 {
                sums[lane] += x[lane] * y[lane];
            }
        }
        *out = (sums[0] + sums[2]) + (sums[1] + sums[3]);
        start += 1;
    }
}

pub(super) fn autocorrelation(out: &mut [f32], x: &[f32]) {
    let mut products = [0.0; MAX_SHAPING_ORDER + 1];
    let products = &mut products[..out.len()];
    inner_products(products, x, x);
    for (out, &product) in out.iter_mut().zip(&*products) {
        *out = product as f32;
    }
}

/// Autocorrelation of up to four signals on a frequency scale that is closer to hearing.
///
/// All have the same length. The order is even, and `out` gets one more value than the order. Each step waits for the one
/// before, so that four signals together take the time of one.
pub(super) fn warped_autocorrelation(
    out: &mut [[f32; MAX_SHAPING_ORDER + 1]],
    signals: &[&[f32]],
    order: usize,
    warping: f32,
) {
    let warping = f64x4::splat(f64::from(warping));
    let mut states = [f64x4::ZERO; MAX_SHAPING_ORDER + 1];
    let mut sums = [f64x4::ZERO; MAX_SHAPING_ORDER + 1];
    let states = &mut states[..=order];
    let sums = &mut sums[..=order];
    for i in 0..signals[0].len() {
        let mut x = [0.0; 4];
        for (x, signal) in x.iter_mut().zip(signals) {
            *x = f64::from(signal[i]);
        }
        let x = f64x4::new(x);
        let mut tmp = x;
        for j in 0..order {
            let next = states[j] + warping * states[j + 1] - warping * tmp;
            states[j] = tmp;
            sums[j] += x * tmp;
            tmp = next;
        }
        states[order] = tmp;
        sums[order] += x * tmp;
    }
    for (lane, out) in out.iter_mut().enumerate().take(signals.len()) {
        for (out, sum) in out.iter_mut().zip(&*sums) {
            *out = sum.as_array_ref()[lane] as f32;
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Slope {
    Rising,
    Falling,
}

/// Applies half of a sine window. The length is a multiple of 4.
pub(super) fn apply_sine_window(out: &mut [f32], input: &[f32], slope: Slope) {
    let frequency = std::f32::consts::PI / (input.len() + 1) as f32;
    let c = 2.0 - frequency * frequency;
    let (mut s0, mut s1) = match slope {
        Slope::Rising => (0.0, frequency),
        Slope::Falling => (1.0, 0.5 * c),
    };
    for (out, x) in out.chunks_exact_mut(4).zip(input.chunks_exact(4)) {
        out[0] = x[0] * 0.5 * (s0 + s1);
        out[1] = x[1] * s1;
        s0 = c * s1 - s0;
        out[2] = x[2] * 0.5 * (s1 + s0);
        out[3] = x[3] * s0;
        s1 = c * s0 - s1;
    }
}

/// Computes reflection coefficients from an autocorrelation, and gives the energy of the residual.
pub(super) fn schur(reflection: &mut [f32], correlation: &[f32]) -> f32 {
    let order = reflection.len();
    let mut forward = [0.0f64; MAX_SHAPING_ORDER + 1];
    for (out, &c) in forward.iter_mut().zip(correlation) {
        *out = f64::from(c);
    }
    let mut backward = forward;
    for k in 0..order {
        let floor = f64::from(1e-9f32);
        let energy = if backward[0] > floor { backward[0] } else { floor };
        let rc = -forward[k + 1] / energy;
        reflection[k] = rc as f32;
        for (f, b) in forward[k + 1..=order].iter_mut().zip(&mut backward) {
            let (tmp1, tmp2) = (*f, *b);
            *f = tmp1 + tmp2 * rc;
            *b = tmp2 + tmp1 * rc;
        }
    }
    backward[0] as f32
}

/// Converts reflection coefficients to the taps of a prediction filter.
pub(super) fn reflection_to_taps(a: &mut [f32], reflection: &[f32]) {
    for (k, &rc) in reflection.iter().enumerate() {
        for n in 0..k.div_ceil(2) {
            let (tmp1, tmp2) = (a[n], a[k - n - 1]);
            a[n] = tmp1 + tmp2 * rc;
            a[k - n - 1] = tmp2 + tmp1 * rc;
        }
        a[k] = -rc;
    }
}

/// Moves the poles of a filter towards the origin.
pub(super) fn expand_bandwidth(a: &mut [f32], chirp: f32) {
    let mut factor = chirp;
    for a in a {
        *a *= factor;
        factor *= chirp;
    }
}

/// Computes the residual of a prediction. The first samples of `out`, as many as `a` has, are zeros.
pub(super) fn prediction_residual(out: &mut [f32], input: &[f32], a: &[f32]) {
    match a.len() {
        6 => prediction_residual_of_order::<6>(out, input, a),
        8 => prediction_residual_of_order::<8>(out, input, a),
        10 => prediction_residual_of_order::<10>(out, input, a),
        12 => prediction_residual_of_order::<12>(out, input, a),
        16 => prediction_residual_of_order::<16>(out, input, a),
        order => debug_assert!(false, "unexpected order {order}"),
    }
}

fn prediction_residual_of_order<const ORDER: usize>(out: &mut [f32], input: &[f32], a: &[f32]) {
    let a: &[f32; ORDER] = a.try_into().expect("the caller checked the length");
    let (start, out) = out.split_at_mut(ORDER);
    start.fill(0.0);
    for ((out, history), &x) in out.iter_mut().zip(input.windows(ORDER)).zip(&input[ORDER..]) {
        let history: &[f32; ORDER] = history.try_into().expect("a window has this length");
        let mut prediction = history[ORDER - 1] * a[0];
        for j in 1..ORDER {
            prediction += history[ORDER - 1 - j] * a[j];
        }
        *out = x - prediction;
    }
}

/// The part of the energy that is added to make the computation of a filter stable.
const CONDITIONING: f32 = 1e-5;

/// Computes the prediction filter for several blocks of the same length, and gives the energy of the residual.
pub(super) fn burg(a: &mut [f32], x: &[f32], block_length: usize, min_inverse_gain: f32) -> f32 {
    const MAX: usize = MAX_LPC_ORDER;
    let order = a.len();
    let conditioning = f64::from(CONDITIONING);
    let min_inverse_gain = f64::from(min_inverse_gain);
    let mut c0 = energy(x);
    let mut first_row = [0.0f64; MAX];
    for x in x.chunks_exact(block_length) {
        let mut products = [0.0; MAX];
        inner_products(&mut products[..order], x, &x[1..]);
        for (c, product) in first_row.iter_mut().zip(products) {
            *c += product;
        }
    }
    let mut last_row = first_row;
    let mut forward = [0.0f64; MAX + 1];
    forward[0] = c0 + conditioning * c0 + f64::from(1e-9f32);
    let mut backward = forward;
    let mut taps = [0.0f64; MAX];
    let mut inverse_gain = 1.0;
    let mut reached_max_gain = false;

    for n in 0..order {
        // Remove the products at the edges of the blocks.
        for x in x.chunks_exact(block_length) {
            let (start, end) = (&x[..=n], &x[block_length - n - 1..]);
            let mut tmp1 = f64::from(start[n]);
            let mut tmp2 = f64::from(end[0]);
            for k in 0..n {
                first_row[k] -= f64::from(start[n] * start[n - k - 1]);
                last_row[k] -= f64::from(end[0] * end[k + 1]);
                tmp1 += f64::from(start[n - k - 1]) * taps[k];
                tmp2 += f64::from(end[k + 1]) * taps[k];
            }
            for k in 0..=n {
                forward[k] -= tmp1 * f64::from(start[n - k]);
                backward[k] -= tmp2 * f64::from(end[k]);
            }
        }
        let mut tmp1 = first_row[n];
        let mut tmp2 = last_row[n];
        for k in 0..n {
            tmp1 += last_row[n - k - 1] * taps[k];
            tmp2 += first_row[n - k - 1] * taps[k];
        }
        forward[n + 1] = tmp1;
        backward[n + 1] = tmp2;

        // The reflection coefficient that minimizes the energy.
        let mut numerator = backward[n + 1];
        let mut backward_energy = backward[0];
        let mut forward_energy = forward[0];
        for k in 0..n {
            numerator += backward[n - k] * taps[k];
            backward_energy += backward[k + 1] * taps[k];
            forward_energy += forward[k + 1] * taps[k];
        }
        let mut rc = -2.0 * numerator / (forward_energy + backward_energy);
        let next_inverse_gain = inverse_gain * (1.0 - rc * rc);
        if next_inverse_gain <= min_inverse_gain {
            rc = (1.0 - min_inverse_gain / inverse_gain).sqrt();
            if numerator > 0.0 {
                rc = -rc;
            }
            inverse_gain = min_inverse_gain;
            reached_max_gain = true;
        } else {
            inverse_gain = next_inverse_gain;
        }

        for k in 0..n.div_ceil(2) {
            let (tmp1, tmp2) = (taps[k], taps[n - k - 1]);
            taps[k] = tmp1 + rc * tmp2;
            taps[n - k - 1] = tmp2 + rc * tmp1;
        }
        taps[n] = rc;
        if reached_max_gain {
            break;
        }
        for k in 0..=n + 1 {
            let tmp = forward[k];
            forward[k] += rc * backward[n + 1 - k];
            backward[n + 1 - k] += rc * tmp;
        }
    }

    for (a, &tap) in a.iter_mut().zip(&taps) {
        *a = -tap as f32;
    }
    if reached_max_gain {
        for x in x.chunks_exact(block_length) {
            c0 -= energy(&x[..order]);
        }
        (c0 * inverse_gain) as f32
    } else {
        let mut residual = forward[0];
        let mut sum = 1.0;
        for (&tap, &f) in taps[..order].iter().zip(&forward[1..]) {
            residual += f * tap;
            sum += tap * tap;
        }
        residual -= conditioning * c0 * sum;
        residual as f32
    }
}

pub(super) fn sigmoid(x: f32) -> f32 {
    (1.0 / (1.0 + math::exp(f64::from(-x)))) as f32
}

pub(super) fn log2(x: f32) -> f32 {
    // libopus does not use the closest number.
    #[allow(clippy::approx_constant)]
    const LOG2_10: f64 = 3.321_928_094_887_36;
    (LOG2_10 * math::log10(f64::from(x))) as f32
}

/// `2^x`
pub(super) fn power_of_2(x: f32) -> f64 {
    math::exp2(f64::from(x))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounding() {
        let values = [
            (0.5, 0),
            (1.5, 2),
            (2.5, 2),
            (-0.5, 0),
            (-1.5, -2),
            (0.499_999_97, 0),
            (-32768.3, -32768),
            (2_147_483_500.0, 2_147_483_520),
            (-2_147_483_600.0, i32::MIN),
        ];
        for (x, expected) in values {
            assert_eq!(round(x), expected, "{x}");
        }
    }

    #[test]
    fn burg_finds_a_known_filter() {
        // Noise with a resonance.
        let expected = [1.6, -0.81];
        let mut x = vec![0.0f32; 2];
        let mut seed = 1u32;
        for n in 2..2002 {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let noise = (seed >> 16) as f32 / 65536.0 - 0.5;
            x.push(expected[0] * x[n - 1] + expected[1] * x[n - 2] + noise);
        }
        let mut a = [0.0; 2];
        let residual = burg(&mut a, &x[2..], 500, 1e-6);
        assert!(
            (a[0] - expected[0]).abs() < 0.05 && (a[1] - expected[1]).abs() < 0.05,
            "{a:?}"
        );
        assert!(residual < 0.2 * energy(&x) as f32);
    }

    #[test]
    #[allow(clippy::float_cmp)]
    fn products_together_are_the_same() {
        let signal: Vec<f32> = (0..60).map(|i| ((i * i % 37) as f32).sin()).collect();
        for len in 20..40 {
            let (x, y) = (&signal[..len], &signal[3..40]);
            let mut out = [0.0; 11];
            inner_products(&mut out, x, y);
            for (offset, &out) in out.iter().enumerate() {
                let len = len.min(y.len() - offset);
                assert_eq!(out, inner_product(&x[..len], &y[offset..][..len]));
            }
        }
    }

    #[test]
    #[allow(clippy::float_cmp)]
    fn cross_correlation_is_an_inner_product() {
        let x: Vec<f32> = (0..20).map(|i| (i * i % 7) as f32).collect();
        let y: Vec<f32> = (0..30).map(|i| (i * 5 % 11) as f32).collect();
        let mut out = [0.0; 7];
        cross_correlation(&mut out, &x, &y);
        for (delay, &out) in out.iter().enumerate() {
            assert_eq!(f64::from(out), inner_product(&x, &y[delay..]));
        }
    }
}
