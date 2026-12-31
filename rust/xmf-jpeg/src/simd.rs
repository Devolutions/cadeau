//! What `wide` does not have.

use wide::{i16x8, i32x4, i32x8, u8x16};

/// Interleaves the numbers of two vectors.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[inline(always)]
pub(crate) fn unpack_i16(a: i16x8, b: i16x8) -> (i16x8, i16x8) {
    use safe_arch::{unpack_high_i16_m128i, unpack_low_i16_m128i};

    let (a, b) = (bytemuck::cast(a), bytemuck::cast(b));
    (
        bytemuck::cast(unpack_low_i16_m128i(a, b)),
        bytemuck::cast(unpack_high_i16_m128i(a, b)),
    )
}

/// Interleaves the numbers of two vectors.
#[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
#[inline(always)]
pub(crate) fn unpack_i16(a: i16x8, b: i16x8) -> (i16x8, i16x8) {
    let (a, b) = (a.to_array(), b.to_array());
    (
        i16x8::new([a[0], b[0], a[1], b[1], a[2], b[2], a[3], b[3]]),
        i16x8::new([a[4], b[4], a[5], b[5], a[6], b[6], a[7], b[7]]),
    )
}

/// Interleaves the numbers of 32 bits of two vectors.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[inline(always)]
pub(crate) fn unpack_i32(a: i16x8, b: i16x8) -> (i16x8, i16x8) {
    use safe_arch::{unpack_high_i32_m128i, unpack_low_i32_m128i};

    let (a, b) = (bytemuck::cast(a), bytemuck::cast(b));
    (
        bytemuck::cast(unpack_low_i32_m128i(a, b)),
        bytemuck::cast(unpack_high_i32_m128i(a, b)),
    )
}

/// Interleaves the numbers of 32 bits of two vectors.
#[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
#[inline(always)]
pub(crate) fn unpack_i32(a: i16x8, b: i16x8) -> (i16x8, i16x8) {
    let (a, b): ([i32; 4], [i32; 4]) = (bytemuck::cast(a), bytemuck::cast(b));
    (
        bytemuck::cast([a[0], b[0], a[1], b[1]]),
        bytemuck::cast([a[2], b[2], a[3], b[3]]),
    )
}

/// Interleaves the bytes of two vectors.
#[inline(always)]
pub(crate) fn unpack_u8(a: u8x16, b: u8x16) -> (u8x16, u8x16) {
    (u8x16::unpack_low(a, b), u8x16::unpack_high(a, b))
}

/// Makes numbers of 16 bits, which are the nearest ones when the values are too large.
#[inline(always)]
pub(crate) fn narrow_i32(low: i32x4, high: i32x4) -> i16x8 {
    i16x8::from_i32x8_saturate(bytemuck::cast::<[i32x4; 2], i32x8>([low, high]))
}

/// Loads the bytes from `start`.
#[inline(always)]
pub(crate) fn load(bytes: &[u8], start: usize) -> u8x16 {
    let bytes: &[u8] = &bytes[start..start + 16];
    u8x16::new(<[u8; 16]>::try_from(bytes).unwrap_or_default())
}
