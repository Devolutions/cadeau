use core::num::NonZeroI16;

/// Multiplies each value by a factor. Results that do not fit wrap around.
pub fn mul_c(values: &mut [i16], factor: i16) {
    for value in values {
        *value = value.wrapping_mul(factor);
    }
}

/// Divides each value by a divisor, rounding toward zero.
///
/// The only result that does not fit is -32768 / -1. It wraps around to -32768.
pub fn div_c(values: &mut [i16], divisor: NonZeroI16) {
    let magnitude = divisor.get().unsigned_abs();
    // All bits are 1 to change the sign, or 0.
    let sign = divisor.get() >> 15;
    if magnitude.is_power_of_two() {
        let shift = magnitude.trailing_zeros();
        let below_one = low_bits(u32::from(magnitude) - 1);
        for value in values {
            // Adding this to a negative value rounds it toward zero.
            let quotient = value.wrapping_add((*value >> 15) & below_one) >> (shift & 15);
            *value = if shift == 15 {
                // Only -32768 is large enough. The magnitude is not a positive value.
                i16::from(*value == i16::MIN)
            } else {
                (quotient ^ sign).wrapping_sub(sign)
            };
        }
        return;
    }

    // `value / magnitude` is the high half of `value * factor`, shifted, with
    // `factor = 2^(16 + shift) / magnitude`, rounded up. See `all_divisions_are_exact`.
    let shift = magnitude.ilog2();
    let factor = (1u32 << (16 + shift)) / u32::from(magnitude) + 1;
    // It is between 2^15 and 2^16, so it is negative as an `i16`. Adding the value makes up for the difference.
    let factor = low_bits(factor);
    for value in values {
        let quotient = high_half(*value, factor).wrapping_add(*value) >> (shift & 15);
        let quotient = quotient.wrapping_sub(*value >> 15);
        *value = (quotient ^ sign).wrapping_sub(sign);
    }
}

fn high_half(value: i16, factor: i16) -> i16 {
    let [_, _, low, high] = (i32::from(value) * i32::from(factor)).to_le_bytes();
    i16::from_le_bytes([low, high])
}

fn low_bits(value: u32) -> i16 {
    let [low, high, ..] = value.to_le_bytes();
    i16::from_le_bytes([low, high])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Compares all the values with the division of the processor.
    fn check(divisors: impl Iterator<Item = i16>) {
        let values: Vec<i16> = (i16::MIN..=i16::MAX).collect();
        for divisor in divisors.filter_map(NonZeroI16::new) {
            let mut quotients = values.clone();
            div_c(&mut quotients, divisor);
            let is_right = |(value, quotient): (&i16, &i16)| *quotient == value.wrapping_div(divisor.get());
            assert!(values.iter().zip(&quotients).all(is_right), "{divisor}");
        }
    }

    #[test]
    fn divisions_are_exact() {
        let powers = (0..15).flat_map(|shift| [1 << shift, -1 << shift]);
        check((-10..=10).chain(powers).chain([i16::MIN, i16::MIN + 1, i16::MAX]));
        check((i16::MIN..=i16::MAX).step_by(397));
    }

    #[test]
    #[ignore = "takes 20 seconds, and much longer in debug builds"]
    fn all_divisions_are_exact() {
        check(i16::MIN..=i16::MAX);
    }
}
