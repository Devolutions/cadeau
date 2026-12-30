//! Functions that give the same results on all platforms, unlike those of the standard library.
//!
//! They are accurate to a few units in the last place of an `f64`. The codec rounds the results to `f32`.

use std::f64::consts::{FRAC_PI_2, FRAC_PI_8, LN_2, LOG2_E, PI, SQRT_2};

/// The high bits of ln(2), so that products with an exponent are exact.
const LN_2_HIGH: f64 = 0.693_147_180_369_123_8;
/// ln(2) - `LN_2_HIGH`
const LN_2_LOW: f64 = 1.908_214_929_270_587_7e-10;

/// `2^exponent`, for normal numbers.
fn power_of_two(exponent: i64) -> f64 {
    f64::from_bits(((exponent + 1023) as u64) << 52)
}

/// Natural logarithm of a positive number.
#[inline]
pub(crate) fn ln(x: f64) -> f64 {
    if x < f64::MIN_POSITIVE {
        return if x == 0.0 {
            f64::NEG_INFINITY
        } else if x > 0.0 {
            ln(x * power_of_two(54)) - 54.0 * LN_2
        } else {
            f64::NAN
        };
    }
    if !x.is_finite() {
        return x;
    }
    let bits = x.to_bits();
    let mut exponent = ((bits >> 52) as i64 - 1023) as f64;
    let mut m = f64::from_bits(bits & ((1 << 52) - 1) | 1023 << 52);
    if m > SQRT_2 {
        m *= 0.5;
        exponent += 1.0;
    }
    // ln(m) = 2 atanh((m - 1) / (m + 1))
    let f = m - 1.0;
    let s = f / (m + 1.0);
    let s2 = s * s;
    let mut sum = 0.0;
    for divisor in [23.0, 21.0, 19.0, 17.0, 15.0, 13.0, 11.0, 9.0, 7.0, 5.0, 3.0] {
        sum = (sum + 1.0 / divisor) * s2;
    }
    // 2s = f - s * f, which keeps the bits that the division loses.
    exponent * LN_2_HIGH + (f + (exponent * LN_2_LOW - s * (f - 2.0 * sum)))
}

/// `1 / n!` for `n` from 2 to 12, in steps of 2.
const EXP_EVEN: [f64; 6] = [
    1.0 / 2.0,
    1.0 / 24.0,
    1.0 / 720.0,
    1.0 / 40_320.0,
    1.0 / 3_628_800.0,
    1.0 / 479_001_600.0,
];

/// `1 / n!` for `n` from 3 to 13, in steps of 2.
const EXP_ODD: [f64; 6] = [
    1.0 / 6.0,
    1.0 / 120.0,
    1.0 / 5040.0,
    1.0 / 362_880.0,
    1.0 / 39_916_800.0,
    1.0 / 6_227_020_800.0,
];

/// Exponential.
#[inline]
pub(crate) fn exp(x: f64) -> f64 {
    if x > 709.7 {
        return if x > 709.782_712_893_384 {
            f64::INFINITY
        } else {
            exp(x - 1.0) * std::f64::consts::E
        };
    }
    if x < -700.0 {
        return if x < -745.2 {
            0.0
        } else {
            exp(x + 50.0) * 1.928_749_847_963_917_8e-22
        };
    }
    if x.is_nan() {
        return x;
    }
    let k = (x * LOG2_E + if x < 0.0 { -0.5 } else { 0.5 }) as i64;
    let r = (x - k as f64 * LN_2_HIGH) - k as f64 * LN_2_LOW;
    // Two chains, which the processor computes at the same time
    let r2 = r * r;
    let chain = |factors: &[f64; 6]| factors.iter().rev().fold(0.0, |sum, factor| sum * r2 + factor);
    (1.0 + (r + r2 * (chain(&EXP_EVEN) + r * chain(&EXP_ODD)))) * power_of_two(k)
}

/// `2^x`
#[inline]
pub(crate) fn exp2(x: f64) -> f64 {
    exp(LN_2 * x)
}

/// Base 10 logarithm of a positive number.
#[inline]
pub(crate) fn log10(x: f64) -> f64 {
    ln(x) * std::f64::consts::LOG10_E
}

/// `1 / n!` for `n` from 3 to 17, in steps of 2, with alternate signs.
const SINE: [f64; 8] = [
    -1.0 / 6.0,
    1.0 / 120.0,
    -1.0 / 5040.0,
    1.0 / 362_880.0,
    -1.0 / 39_916_800.0,
    1.0 / 6_227_020_800.0,
    -1.0 / 1_307_674_368_000.0,
    1.0 / 355_687_428_096_000.0,
];

/// `1 / n!` for `n` from 4 to 18, in steps of 2, with alternate signs.
const COSINE: [f64; 8] = [
    1.0 / 24.0,
    -1.0 / 720.0,
    1.0 / 40_320.0,
    -1.0 / 3_628_800.0,
    1.0 / 479_001_600.0,
    -1.0 / 87_178_291_200.0,
    1.0 / 20_922_789_888_000.0,
    -1.0 / 6_402_373_705_728_000.0,
];

fn polynomial(factors: &[f64; 8], x: f64) -> f64 {
    factors.iter().rev().fold(0.0, |sum, factor| sum * x + factor)
}

/// The series of the sine, up to pi/4.
fn sin_series(x: f64) -> f64 {
    let x2 = x * x;
    x + x * x2 * polynomial(&SINE, x2)
}

/// The series of the cosine, up to pi/4.
fn cos_series(x: f64) -> f64 {
    let x2 = x * x;
    1.0 - (0.5 * x2 - x2 * x2 * polynomial(&COSINE, x2))
}

/// Sine of an angle that is not very large.
pub(crate) fn sin(x: f64) -> f64 {
    let quarter = (x / FRAC_PI_2 + if x < 0.0 { -0.5 } else { 0.5 }) as i64;
    let r = (x - quarter as f64 * FRAC_PI_2) - quarter as f64 * 6.123_233_995_736_766e-17;
    match quarter & 3 {
        0 => sin_series(r),
        1 => cos_series(r),
        2 => -sin_series(r),
        _ => -cos_series(r),
    }
}

/// Cosine of an angle that is not very large.
pub(crate) fn cos(x: f64) -> f64 {
    let quarter = (x / FRAC_PI_2 + if x < 0.0 { -0.5 } else { 0.5 }) as i64;
    let r = (x - quarter as f64 * FRAC_PI_2) - quarter as f64 * 6.123_233_995_736_766e-17;
    match quarter & 3 {
        0 => cos_series(r),
        1 => -sin_series(r),
        2 => -cos_series(r),
        _ => sin_series(r),
    }
}

/// Arc tangent of a number that is not negative.
fn atan(x: f64) -> f64 {
    if x > 1.0 {
        return FRAC_PI_2 - atan(1.0 / x);
    }
    // Twice, atan(x) = pi/8 + atan((x - tan(pi/8)) / (1 + x tan(pi/8))).
    const TAN: f64 = SQRT_2 - 1.0;
    let (offset, y) = if x > TAN / 2.0 {
        (FRAC_PI_8, (x - TAN) / (1.0 + x * TAN))
    } else {
        (0.0, x)
    };
    let (offset, y) = if y > TAN / 2.0 {
        (offset + FRAC_PI_8, (y - TAN) / (1.0 + y * TAN))
    } else {
        (offset, y)
    };
    let y2 = y * y;
    let mut sum = 0.0;
    for divisor in (3..=27).rev().step_by(2) {
        sum = (1.0 / f64::from(divisor) - sum) * y2;
    }
    offset + (y - y * sum)
}

/// Arc cosine.
pub(crate) fn acos(x: f64) -> f64 {
    if x <= -1.0 {
        PI
    } else {
        2.0 * atan(((1.0 - x) / (1.0 + x)).sqrt())
    }
}

/// `log2(x)` as in libopus.
#[inline]
pub(crate) fn log2f(x: f32) -> f32 {
    (LOG2_E * ln(f64::from(x))) as f32
}

/// `2^x` as in libopus.
#[inline]
pub(crate) fn exp2f(x: f32) -> f32 {
    exp(LN_2 * f64::from(x)) as f32
}

#[cfg(test)]
#[allow(clippy::float_cmp)] // Exact results
mod tests {
    use super::*;

    fn check(name: &str, ours: f64, expected: f64) {
        let error = (ours - expected).abs();
        // The standard library may itself be wrong by one unit in the last place.
        assert!(
            error <= expected.abs() * 5e-16 + 1e-18,
            "{name}: {ours:e} instead of {expected:e}"
        );
    }

    #[test]
    fn close_to_the_standard_library() {
        for i in 1..200_000 {
            let x = f64::from(i) * 0.000_517;
            check("ln", ln(x), x.ln());
            check("ln", ln(x * 1e-12), (x * 1e-12).ln());
            check("log10", log10(x), x.log10());
            check("exp", exp(x), x.exp());
            check("exp", exp(-x), (-x).exp());
            let angle = f64::from(i) * 0.000_061;
            // Close to a zero, the error is that of the reduction of the angle.
            assert!((sin(angle) - angle.sin()).abs() < 3e-16, "sin {angle}");
            assert!((cos(angle) - angle.cos()).abs() < 3e-16, "cos {angle}");
            let c = f64::from(i) / 100_001.0 - 1.0;
            assert!((acos(c) - c.acos()).abs() < 2e-15, "acos {c}");
            assert!((atan(x) - x.atan()).abs() < 1e-15, "atan {x}");
        }
        assert_eq!(exp(-1000.0), 0.0);
        assert_eq!(exp(1000.0), f64::INFINITY);
        assert_eq!(ln(0.0), f64::NEG_INFINITY);
        assert_eq!(ln(1.0), 0.0);
        assert_eq!(exp(0.0), 1.0);
    }

    #[test]
    fn rounded_results_are_those_of_the_standard_library() {
        for bits in (0x0080_0000u32..0x7F80_0000).step_by(99_991) {
            let x = f32::from_bits(bits);
            assert_eq!(log2f(x), (LOG2_E * f64::from(x).ln()) as f32);
        }
        for i in -300_000..300_000 {
            let x = i as f32 * 0.000_123;
            assert_eq!(exp2f(x), (LN_2 * f64::from(x)).exp() as f32);
        }
    }
}
