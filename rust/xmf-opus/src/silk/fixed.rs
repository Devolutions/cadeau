//! Fixed point arithmetic. A suffix `_qN` means that a number has `N` fractional bits.
//!
//! Sums wrap where a damaged packet can make them too large.

use bytemuck::cast;
use wide::{i16x8, i32x4, u16x8};

/// Rounds a constant to `q` fractional bits.
#[inline]
pub(super) fn fix(value: f64, q: u32) -> i32 {
    (value * (1u64 << q) as f64 + 0.5) as i32
}

/// `a * b >> 16`, with the low 16 bits of `b`.
#[inline]
pub(super) fn smulwb(a: i32, b: i32) -> i32 {
    ((i64::from(a) * i64::from(b as i16)) >> 16) as i32
}

/// A factor of 16 bits for four numbers of 32 bits.
#[derive(Clone, Copy, Debug)]
pub(super) struct Factor4 {
    /// The factor, for the high halves of the numbers.
    high: i16x8,
    /// The factor without sign, for the low halves.
    low: u16x8,
    /// The low halves, if the factor is negative.
    correction: i32x4,
}

impl Factor4 {
    /// Another factor for each number.
    pub(super) fn from_array(factors: [i16; 4]) -> Self {
        let factors = i32x4::new(factors.map(i32::from));
        Self {
            high: cast(factors << 16),
            low: cast(factors & i32x4::splat(0xFFFF)),
            correction: (factors >> 31) & i32x4::splat(0xFFFF),
        }
    }

    #[inline]
    pub(super) fn new(factor: i16) -> Self {
        Self {
            high: cast(i32x4::splat(i32::from(factor) << 16)),
            low: cast(i32x4::splat(i32::from(factor as u16))),
            correction: i32x4::splat(if factor < 0 { 0xFFFF } else { 0 }),
        }
    }

    /// [`smulwb`] for each number.
    #[inline]
    pub(super) fn smulwb(&self, numbers: i32x4) -> i32x4 {
        let high = cast::<_, i16x8>(numbers).dot(self.high);
        let low: i32x4 = cast(cast::<_, u16x8>(numbers).mul_keep_high(self.low));
        // Without its sign, a negative factor is 65536 too large.
        high + low - (numbers & self.correction)
    }
}

/// `a + (b * c >> 16)`, with the low 16 bits of `c`.
#[inline]
pub(crate) fn smlawb(a: i32, b: i32, c: i32) -> i32 {
    a.wrapping_add(smulwb(b, c))
}

/// Product of the low 16 bits of both numbers.
#[inline]
pub(super) fn smulbb(a: i32, b: i32) -> i32 {
    i32::from(a as i16) * i32::from(b as i16)
}

/// `a + b * c`, with the low 16 bits of `b` and `c`.
#[inline]
pub(super) fn smlabb(a: i32, b: i32, c: i32) -> i32 {
    a.wrapping_add(smulbb(b, c))
}

/// Product of the high 16 bits of both numbers.
#[inline]
pub(super) fn smultt(a: i32, b: i32) -> i32 {
    (a >> 16) * (b >> 16)
}

/// `a * b >> 16`
#[inline]
pub(crate) fn smulww(a: i32, b: i32) -> i32 {
    ((i64::from(a) * i64::from(b)) >> 16) as i32
}

/// `a + (b * c >> 16)`
#[inline]
pub(super) fn smlaww(a: i32, b: i32, c: i32) -> i32 {
    a.wrapping_add(smulww(b, c))
}

/// `a * b >> 32`
#[inline]
pub(super) fn smmul(a: i32, b: i32) -> i32 {
    ((i64::from(a) * i64::from(b)) >> 32) as i32
}

/// `value >> shift`, rounded. The shift is at least 1.
#[inline]
pub(super) fn rshift_round(value: i32, shift: u32) -> i32 {
    if shift == 1 {
        (value >> 1) + (value & 1)
    } else {
        ((value >> (shift - 1)) + 1) >> 1
    }
}

/// `value >> shift`, rounded. The shift is at least 2.
#[inline]
pub(super) fn rshift_round64(value: i64, shift: u32) -> i64 {
    ((value >> (shift - 1)) + 1) >> 1
}

#[inline]
pub(super) fn lshift_sat32(value: i32, shift: u32) -> i32 {
    value.clamp(i32::MIN >> shift, i32::MAX >> shift) << shift
}

#[inline]
pub(super) fn sat16(value: i32) -> i16 {
    value.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
}

/// Puts a value between two limits, in any order.
#[inline]
pub(super) fn limit(value: i32, limit1: i32, limit2: i32) -> i32 {
    value.clamp(limit1.min(limit2), limit1.max(limit2))
}

#[inline]
pub(super) fn clz32(value: i32) -> i32 {
    value.leading_zeros() as i32
}

/// The next number of the pseudo-random generator.
#[inline]
pub(super) fn rand(seed: i32) -> i32 {
    seed.wrapping_mul(196_314_165).wrapping_add(907_633_515)
}

/// The number of leading zeros, and the 7 bits after the first one that is set.
#[inline]
fn clz_frac(value: i32) -> (i32, i32) {
    let zeros = clz32(value);
    let rotated = (value as u32).rotate_right((24 - zeros).rem_euclid(32) as u32);
    (zeros, (rotated & 0x7F) as i32)
}

/// Approximate square root.
pub(super) fn sqrt_approx(value: i32) -> i32 {
    if value <= 0 {
        return 0;
    }
    let (zeros, frac_q7) = clz_frac(value);
    let y = if zeros & 1 != 0 { 32768 } else { 46214 } >> (zeros >> 1);
    smlawb(y, y, smulbb(213, frac_q7))
}

/// Approximate `a / b` with `q` fractional bits. `b` is not 0.
pub(super) fn div32_var_q(a: i32, b: i32, q: i32) -> i32 {
    let a_headroom = clz32(a.wrapping_abs()) - 1;
    let a_normalized = a.wrapping_shl(a_headroom as u32);
    let b_headroom = clz32(b.wrapping_abs()) - 1;
    let b_normalized = b.wrapping_shl(b_headroom as u32);
    let b_inverse = (i32::MAX >> 2) / (b_normalized >> 16);
    let result = smulwb(a_normalized, b_inverse);
    let rest = a_normalized.wrapping_sub(smmul(b_normalized, result) << 3);
    let result = smlawb(result, rest, b_inverse);
    let shift = 29 + a_headroom - b_headroom - q;
    if shift < 0 {
        lshift_sat32(result, -shift as u32)
    } else {
        result.checked_shr(shift as u32).unwrap_or(0)
    }
}

/// Approximate `1 / value` with `q` fractional bits. The value is not 0.
pub(super) fn inverse32_var_q(value: i32, q: i32) -> i32 {
    let headroom = clz32(value.wrapping_abs()) - 1;
    let normalized = value.wrapping_shl(headroom as u32);
    let inverse = (i32::MAX >> 2) / (normalized >> 16);
    let error_q32 = ((1 << 29) - smulwb(normalized, inverse)) << 3;
    let result = smlaww(inverse << 16, error_q32, inverse);
    let shift = 61 - headroom - q;
    if shift <= 0 {
        lshift_sat32(result, -shift as u32)
    } else {
        result.checked_shr(shift as u32).unwrap_or(0)
    }
}

/// Approximate `128 * log2(value)`.
pub(crate) fn lin2log(value: i32) -> i32 {
    let (zeros, frac_q7) = clz_frac(value);
    smlawb(frac_q7, frac_q7 * (128 - frac_q7), 179) + ((31 - zeros) << 7)
}

/// Approximate `2^(log_q7 / 128)`.
pub(crate) fn log2lin(log_q7: i32) -> i32 {
    if log_q7 < 0 {
        return 0;
    }
    if log_q7 >= 3967 {
        return i32::MAX;
    }
    let power = 1 << (log_q7 >> 7);
    let frac_q7 = log_q7 & 0x7F;
    let factor = smlawb(frac_q7, smulbb(frac_q7, 128 - frac_q7), -174);
    if log_q7 < 2048 {
        power + ((power * factor) >> 7)
    } else {
        power + (power >> 7) * factor
    }
}

/// The energy of a signal, and the shift that keeps it below 30 bits.
pub(super) fn sum_sqr_shift(x: &[i16]) -> (i32, i32) {
    let sum = |start: i32, shift: i32| {
        let pairs = x.chunks_exact(2);
        let last = pairs.remainder();
        let square = |v: i16| (i32::from(v) * i32::from(v)) as u32;
        let mut energy = start as u32;
        for pair in pairs {
            energy = energy.wrapping_add(square(pair[0]).wrapping_add(square(pair[1])) >> shift);
        }
        if let Some(&v) = last.first() {
            energy = energy.wrapping_add(square(v) >> shift);
        }
        energy as i32
    };
    let shift = 31 - clz32(x.len() as i32);
    let energy = sum(x.len() as i32, shift);
    let shift = (shift + 3 - clz32(energy)).max(0);
    (sum(0, shift), shift)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn four_products() {
        let mut seed = 1;
        for _ in 0..100_000 {
            let mut next = || {
                seed = rand(seed);
                (seed ^ seed >> 16) >> (seed as u32 >> 27).min(24)
            };
            let values = [next(), next(), next() | 0xFFFF, next() & !0x7FFF];
            for factor in [next() as i16, i16::MIN, i16::MAX, -1, 0] {
                assert_eq!(
                    Factor4::new(factor).smulwb(i32x4::new(values)).to_array(),
                    values.map(|value| smulwb(value, i32::from(factor)))
                );
            }
        }
    }

    #[test]
    fn logarithm_and_power_are_inverse() {
        for value in [1, 2, 3, 100, 65536, 1_000_000, i32::MAX] {
            let back = log2lin(lin2log(value));
            assert!(
                (f64::from(back) / f64::from(value) - 1.0).abs() < 0.02,
                "{value} {back}"
            );
        }
    }

    #[test]
    fn divisions_are_close() {
        for (a, b) in [(1, 3), (-70000, 123), (65536, 65537), (i32::MAX, 1 << 20)] {
            let expected = f64::from(a) / f64::from(b) * 65536.0;
            let result = f64::from(div32_var_q(a, b, 16));
            assert!(
                (result - expected).abs() <= expected.abs() * 1e-4 + 1.0,
                "{a} / {b}: {result} {expected}"
            );
        }
        assert!((inverse32_var_q(65536, 46) - (1 << 30)).abs() < 1 << 10);
        assert_eq!(sqrt_approx(1 << 20) >> 5, 1 << 5);
    }
}
