//! What `wide` does not have.

use wide::{u16x8, u8x16};

/// Means of bytes, rounded up.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[inline(always)]
pub(crate) fn average(a: u8x16, b: u8x16) -> u8x16 {
    bytemuck::cast(safe_arch::average_u8_m128i(bytemuck::cast(a), bytemuck::cast(b)))
}

/// Means of bytes, rounded up.
#[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
#[inline(always)]
pub(crate) fn average(a: u8x16, b: u8x16) -> u8x16 {
    // Compilers know this one: it is `urhadd` on ARM64, and `u8x16.avgr_u` on WebAssembly.
    let (a, b) = (a.to_array(), b.to_array());
    u8x16::new(core::array::from_fn(|i| {
        ((u16::from(a[i]) + u16::from(b[i]) + 1) >> 1) as u8
    }))
}

/// Interleaves the pairs of bytes of two vectors.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[inline(always)]
pub(crate) fn unpack_u16(a: u8x16, b: u8x16) -> (u8x16, u8x16) {
    use safe_arch::{unpack_high_i16_m128i, unpack_low_i16_m128i};

    let (a, b) = (bytemuck::cast(a), bytemuck::cast(b));
    (
        bytemuck::cast(unpack_low_i16_m128i(a, b)),
        bytemuck::cast(unpack_high_i16_m128i(a, b)),
    )
}

/// Interleaves the pairs of bytes of two vectors.
#[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
#[inline(always)]
pub(crate) fn unpack_u16(a: u8x16, b: u8x16) -> (u8x16, u8x16) {
    let (a, b): ([u16; 8], [u16; 8]) = (bytemuck::cast(a), bytemuck::cast(b));
    (
        bytemuck::cast([a[0], b[0], a[1], b[1], a[2], b[2], a[3], b[3]]),
        bytemuck::cast([a[4], b[4], a[5], b[5], a[6], b[6], a[7], b[7]]),
    )
}

/// Divides by 64.
#[inline(always)]
pub(crate) fn shift_right_6(values: u16x8) -> u16x8 {
    // `wide` only shifts unsigned numbers of 16 bits as numbers of 32 bits, of which the high ones go down.
    let shifted = bytemuck::cast::<u16x8, wide::u32x4>(values) >> 6;
    bytemuck::cast::<_, u16x8>(shifted) & u16x8::splat(0x3ff)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn means_are_rounded_up() {
        for a in 0..=255u8 {
            for b in 0..=255u8 {
                let mean = u8::try_from((u16::from(a) + u16::from(b)).div_ceil(2)).expect("a byte");
                assert_eq!(average(u8x16::splat(a), u8x16::splat(b)), u8x16::splat(mean));
            }
        }
    }
}
