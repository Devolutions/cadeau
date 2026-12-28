use core::num::{NonZeroI16, NonZeroI32};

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
    // 32-bit divisions are much faster than 16-bit ones on some processors.
    let divisor = NonZeroI32::from(divisor).get();
    for value in values {
        let [low, high, ..] = (i32::from(*value) / divisor).to_le_bytes();
        *value = i16::from_le_bytes([low, high]);
    }
}
