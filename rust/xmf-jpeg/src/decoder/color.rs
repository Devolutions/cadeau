//! Pixels from the values of the components.

use wide::{i16x8, i32x4, u8x16};

use crate::decoder::markers::ColorSpace;
use crate::pixels::PIXEL_LEN;
use crate::simd::{load, narrow_i32, unpack_i16, unpack_u8};

/// Number of pixels that are converted at once. The rows of the components must have a multiple of it.
pub(super) const GROUP: usize = 16;

// Factors with 16 bits after the point.
const F_0_228: i16 = 14942;
const F_0_285: i16 = 18734;
const F_0_344: i16 = 22554;
const F_0_402: i16 = 26345;

/// Writes a row of blue, green, red and alpha bytes.
pub(super) fn convert(space: ColorSpace, rows: [&[u8]; 4], out: &mut [u8]) {
    let [a, b, c, d] = rows;
    match space {
        ColorSpace::Gray => convert_groups(out, |start| {
            let gray = load(a, start);
            [gray; 3]
        }),
        ColorSpace::Rgb => convert_groups(out, |start| [load(c, start), load(b, start), load(a, start)]),
        ColorSpace::YCbCr => convert_groups(out, |start| {
            ycbcr_to_bgr(load(a, start), load(b, start), load(c, start))
        }),
        ColorSpace::Cmyk => convert_groups(out, |start| {
            let black = load(d, start);
            [c, b, a].map(|row| multiply(load(row, start), black))
        }),
        ColorSpace::Ycck => convert_groups(out, |start| {
            let black = load(d, start);
            let white = u8x16::splat(255);
            ycbcr_to_bgr(load(a, start), load(b, start), load(c, start))
                .map(|value| multiply(white.saturating_sub(value), black))
        }),
    }
}

/// `convert` returns the blue, green and red of the pixels from a position.
#[inline(always)]
fn convert_groups(out: &mut [u8], convert: impl Fn(usize) -> [u8x16; 3]) {
    let mut groups = out.chunks_exact_mut(GROUP * PIXEL_LEN);
    let mut start = 0;
    for group in &mut groups {
        let pixels: &mut [[u8; 16]] = bytemuck::cast_slice_mut(group);
        for (out, pixels) in pixels.iter_mut().zip(interleave(convert(start))) {
            *out = pixels.to_array();
        }
        start += GROUP;
    }
    let rest = groups.into_remainder();
    if !rest.is_empty() {
        let pixels = interleave(convert(start));
        rest.copy_from_slice(&bytemuck::bytes_of(&pixels)[..rest.len()]);
    }
}

#[inline(always)]
fn interleave([blue, green, red]: [u8x16; 3]) -> [u8x16; 4] {
    let (a0, a1) = unpack_u8(blue, green);
    let (b0, b1) = unpack_u8(red, u8x16::splat(255));
    let (c0, c1) = unpack_i16(bytemuck::cast(a0), bytemuck::cast(b0));
    let (c2, c3) = unpack_i16(bytemuck::cast(a1), bytemuck::cast(b1));
    [c0, c1, c2, c3].map(bytemuck::cast)
}

/// Returns blue, green and red, exactly as the C code of libjpeg.
#[inline(always)]
fn ycbcr_to_bgr(y: u8x16, cb: u8x16, cr: u8x16) -> [u8x16; 3] {
    let zero = u8x16::default();
    let center = i16x8::splat(128);
    let half = |y: i16x8, cb: i16x8, cr: i16x8| {
        let (cb, cr) = (cb - center, cr - center);
        // The products are twice too large, for one more bit before the rounding.
        let one = i16x8::splat(1);
        let product =
            |value: i16x8, factor: i16| (i16x8::mul_keep_high(value + value, i16x8::splat(factor)) + one) >> 1;
        let blue = product(cb, -F_0_228) + cb + cb;
        let red = product(cr, F_0_402) + cr;
        let (low, high) = unpack_i16(cb, cr);
        let (x, z) = (-F_0_344, F_0_285);
        let factors = i16x8::new([x, z, x, z, x, z, x, z]);
        let round = |value: i32x4| (value + i32x4::splat(1 << 15)) >> 16;
        let green = narrow_i32(round(low.dot(factors)), round(high.dot(factors))) - cr;
        [y + blue, y + green, y + red]
    };
    let widen = |values: u8x16| {
        let (low, high) = unpack_u8(values, zero);
        (bytemuck::cast::<_, i16x8>(low), bytemuck::cast::<_, i16x8>(high))
    };
    let ((y0, y1), (cb0, cb1), (cr0, cr1)) = (widen(y), widen(cb), widen(cr));
    let ([b0, g0, r0], [b1, g1, r1]) = (half(y0, cb0, cr0), half(y1, cb1, cr1));
    [
        u8x16::narrow_i16x8(b0, b1),
        u8x16::narrow_i16x8(g0, g1),
        u8x16::narrow_i16x8(r0, r1),
    ]
}

/// Returns the products, divided by 255 and rounded.
#[inline(always)]
fn multiply(a: u8x16, b: u8x16) -> u8x16 {
    let zero = u8x16::default();
    let ((a0, a1), (b0, b1)) = (unpack_u8(a, zero), unpack_u8(b, zero));
    let half = |a: u8x16, b: u8x16| {
        let product = bytemuck::cast::<_, i16x8>(a) * bytemuck::cast::<_, i16x8>(b) + i16x8::splat(128);
        let mask = i16x8::splat(0xff);
        // The numbers have no sign.
        let high = |value: i16x8| (value >> 8) & mask;
        high(product + high(product))
    };
    u8x16::narrow_i16x8(half(a0, b0), half(a1, b1))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [u8; 256] = {
        let mut all = [0; 256];
        let mut i = 0;
        while i < 256 {
            all[i] = i as u8;
            i += 1;
        }
        all
    };

    fn converted(space: ColorSpace, rows: [&[u8]; 4], width: usize) -> Vec<u8> {
        let mut out = vec![1; width * PIXEL_LEN];
        convert(space, rows, &mut out);
        out
    }

    fn fixed(value: f64) -> i32 {
        (value * 65536.0 + 0.5) as i32
    }

    /// The tables of libjpeg.
    fn expected(y: u8, cb: u8, cr: u8) -> [u8; 4] {
        let (y, cb, cr) = (i32::from(y), i32::from(cb) - 128, i32::from(cr) - 128);
        let half = 1 << 15;
        let red = y + ((fixed(1.402) * cr + half) >> 16);
        let green = y + ((-fixed(0.34414) * cb - fixed(0.71414) * cr + half) >> 16);
        let blue = y + ((fixed(1.772) * cb + half) >> 16);
        [blue, green, red, 255].map(|value| value.clamp(0, 255) as u8)
    }

    #[test]
    fn all_colors_are_those_of_the_reference() {
        for y in (0..=255).step_by(5) {
            for cb in 0..=255 {
                let pixels = converted(ColorSpace::YCbCr, [&[y; 256], &[cb; 256], &ALL, &[]], 256);
                for (cr, pixel) in (0..=255).zip(pixels.chunks_exact(4)) {
                    assert_eq!(pixel, expected(y, cb, cr), "{y} {cb} {cr}");
                }
            }
        }
    }

    #[test]
    fn all_cmyk_products_are_rounded() {
        for black in 0..=255 {
            let pixels = converted(ColorSpace::Cmyk, [&ALL, &[black; 256], &[255; 256], &[black; 256]], 256);
            for (cyan, pixel) in ALL.iter().zip(pixels.chunks_exact(4)) {
                let product = |a: u8| (f64::from(a) * f64::from(black) / 255.0 + 0.5) as u8;
                assert_eq!(pixel, [black, product(black), product(*cyan), 255]);
            }
        }
    }

    #[test]
    fn rows_can_have_any_width() {
        for width in 1..40 {
            let row = &ALL[..48];
            let gray = converted(ColorSpace::Gray, [row, &[], &[], &[]], width);
            let rgb = converted(ColorSpace::Rgb, [row, &[7; 48], &[9; 48], &[]], width);
            let ycck = converted(ColorSpace::Ycck, [row, &[90; 48], &[30; 48], &[200; 48]], width);
            for x in 0..width {
                let value = ALL[x];
                assert_eq!(gray[x * 4..][..4], [value, value, value, 255]);
                assert_eq!(rgb[x * 4..][..4], [9, 7, value, 255]);
                let [blue, green, red, _] = expected(value, 90, 30);
                let ink = |color: u8| (f64::from(255 - color) * 200.0 / 255.0 + 0.5) as u8;
                assert_eq!(ycck[x * 4..][..4], [ink(blue), ink(green), ink(red), 255]);
            }
        }
    }
}
