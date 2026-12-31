//! Linear prediction filters.

use super::fixed::{
    clz32, inverse32_var_q, lshift_sat32, rshift_round, rshift_round64, sat16, smlabb, smlawb, smmul, smulbb, smulww,
};
use super::MAX_LPC_ORDER;

/// The highest order of any filter. The noise shaping filters have more taps than [`MAX_LPC_ORDER`].
pub(super) const MAX_FILTER_ORDER: usize = 24;

/// Moves the poles of a filter towards the origin.
pub(super) fn expand_bandwidth(a: &mut [i16], mut chirp_q16: i32) {
    let step_q16 = chirp_q16 - 65536;
    for a in a {
        *a = rshift_round(chirp_q16.wrapping_mul(i32::from(*a)), 16) as i16;
        chirp_q16 = chirp_q16.wrapping_add(rshift_round(chirp_q16.wrapping_mul(step_q16), 16));
    }
}

/// Moves the poles of a filter towards the origin.
pub(super) fn expand_bandwidth32(a: &mut [i32], mut chirp_q16: i32) {
    let step_q16 = chirp_q16 - 65536;
    for a in a {
        *a = smulww(chirp_q16, *a);
        chirp_q16 = chirp_q16.wrapping_add(rshift_round(chirp_q16.wrapping_mul(step_q16), 16));
    }
}

/// Converts coefficients from `q_in` to `q_out` fractional bits, so that they fit in 16 bits.
pub(super) fn fit(out: &mut [i16], a: &mut [i32], q_out: u32, q_in: u32) {
    let shift = q_in - q_out;
    let mut index = 0;
    for _ in 0..10 {
        let mut max = 0;
        for (k, a) in a.iter().enumerate() {
            let abs = a.wrapping_abs();
            if abs > max {
                max = abs;
                index = k;
            }
        }
        let max = rshift_round(max, shift);
        if max <= i32::from(i16::MAX) {
            for (out, &a) in out.iter_mut().zip(&*a) {
                *out = rshift_round(a, shift) as i16;
            }
            return;
        }
        let max = max.min(163_838);
        let chirp_q16 = 65470 - ((max - i32::from(i16::MAX)) << 14) / ((max * (index as i32 + 1)) >> 2);
        expand_bandwidth32(a, chirp_q16);
    }
    for (out, a) in out.iter_mut().zip(a) {
        *out = sat16(rshift_round(*a, shift));
        *a = i32::from(*out) << shift;
    }
}

/// Inverse of the prediction gain of a filter, or 0 if it is not stable.
pub(super) fn inverse_prediction_gain_q30(a_q12: &[i16]) -> i32 {
    const LIMIT_Q24: i32 = 16_773_022; // 0.99975
    const MIN_INVERSE_GAIN_Q30: i32 = 107_374; // 1 / 10000

    if a_q12.iter().map(|&a| i32::from(a)).sum::<i32>() >= 4096 {
        return 0;
    }
    let mut a_q24 = [0i32; MAX_FILTER_ORDER];
    let a_q24 = &mut a_q24[..a_q12.len()];
    for (out, &a) in a_q24.iter_mut().zip(a_q12) {
        *out = i32::from(a) << 12;
    }
    let mut inverse_gain_q30 = 1 << 30;
    for k in (0..a_q24.len()).rev() {
        if !(-LIMIT_Q24..=LIMIT_Q24).contains(&a_q24[k]) {
            return 0;
        }
        let rc_q31 = -(a_q24[k] << 7);
        let rc_mult1_q30 = (1 << 30) - smmul(rc_q31, rc_q31);
        inverse_gain_q30 = smmul(inverse_gain_q30, rc_mult1_q30) << 2;
        if inverse_gain_q30 < MIN_INVERSE_GAIN_Q30 {
            return 0;
        }
        if k == 0 {
            break;
        }
        let mult2_q = 32 - clz32(rc_mult1_q30.abs());
        let rc_mult2 = inverse32_var_q(rc_mult1_q30, mult2_q + 30);
        let step = |x: i32, y: i32| {
            let product = rshift_round64(i64::from(y) * i64::from(rc_q31), 31) as i32;
            let next = i64::from(x.saturating_sub(product)) * i64::from(rc_mult2);
            i32::try_from(rshift_round64(next, mult2_q as u32))
        };
        for n in 0..k.div_ceil(2) {
            let (x, y) = (a_q24[n], a_q24[k - n - 1]);
            let (Ok(new_x), Ok(new_y)) = (step(x, y), step(y, x)) else {
                return 0;
            };
            a_q24[n] = new_x;
            a_q24[k - n - 1] = new_y;
        }
    }
    inverse_gain_q30
}

/// Computes the residual of a prediction. The first samples of `out`, as many as `a_q12` has, are zeros.
pub(super) fn analysis_filter(out: &mut [i16], input: &[i16], a_q12: &[i16]) {
    match a_q12.len() {
        10 => analysis_filter_of_order::<10>(out, input, a_q12),
        16 => analysis_filter_of_order::<16>(out, input, a_q12),
        order => debug_assert!(false, "unexpected order {order}"),
    }
}

fn analysis_filter_of_order<const ORDER: usize>(out: &mut [i16], input: &[i16], a_q12: &[i16]) {
    let a_q12: &[i16; ORDER] = a_q12.try_into().expect("the caller checked the length");
    let (start, out) = out.split_at_mut(ORDER);
    start.fill(0);
    for ((out, history), &x) in out.iter_mut().zip(input.windows(ORDER)).zip(&input[ORDER..]) {
        let mut sum_q12 = 0;
        for (&x, &a) in history.iter().rev().zip(a_q12) {
            sum_q12 = smlabb(sum_q12, i32::from(x), i32::from(a));
        }
        *out = sat16(rshift_round((i32::from(x) << 12).wrapping_sub(sum_q12), 12));
    }
}

/// Runs a prediction filter over an excitation.
///
/// `signal` starts with [`MAX_LPC_ORDER`] samples of the past, and then has the excitation, which the output replaces.
/// `emit` gets the index and the value of each output sample.
#[inline]
pub(super) fn synthesis_filter(signal_q14: &mut [i32], a_q12: &[i16], emit: impl FnMut(usize, i32)) {
    if a_q12.len() == 10 {
        synthesis_filter_of_order::<10>(signal_q14, a_q12, emit);
    } else {
        synthesis_filter_of_order::<MAX_LPC_ORDER>(signal_q14, a_q12, emit);
    }
}

#[inline]
fn synthesis_filter_of_order<const ORDER: usize>(
    signal_q14: &mut [i32],
    a_q12: &[i16],
    mut emit: impl FnMut(usize, i32),
) {
    let a_q12: &[i16; ORDER] = a_q12.try_into().expect("a filter has 10 or 16 taps");
    for i in 0..signal_q14.len() - MAX_LPC_ORDER {
        let (history, signal) = signal_q14[i + MAX_LPC_ORDER - ORDER..].split_at_mut(ORDER);
        let mut prediction_q10 = ORDER as i32 / 2;
        // The last sample comes last, because it is not ready before.
        for (&s, &a) in history.iter().zip(a_q12.iter().rev()) {
            prediction_q10 = smlawb(prediction_q10, s, i32::from(a));
        }
        signal[0] = signal[0].saturating_add(lshift_sat32(prediction_q10, 4));
        emit(i, signal[0]);
    }
}

/// Multiplies a sample that has 14 fractional bits by a gain, and converts it to 16 bits.
#[inline]
pub(super) fn scale_q14(sample_q14: i32, gain_q10: i32) -> i16 {
    sat16(rshift_round(smulww(sample_q14, gain_q10), 8))
}

/// The product of the 5 taps of a long-term predictor and the samples before `end`, plus a rounding term.
#[inline]
pub(super) fn long_term_prediction(taps_q14: &[i16; 5], samples: &[i32]) -> i32 {
    let mut sum = 2;
    for (&b, &s) in taps_q14.iter().zip(samples[..5].iter().rev()) {
        sum = smlawb(sum, s, i32::from(b));
    }
    sum
}

/// Scales the taps of a long-term predictor.
pub(super) fn scale_taps(taps: &mut [i16; 5], scale: i32, shift: u32) {
    for b in taps {
        *b = (smulbb(i32::from(*b), scale) >> shift) as i16;
    }
}
