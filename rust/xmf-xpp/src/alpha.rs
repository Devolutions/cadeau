use bytemuck::cast;
use wide::{u16x8, u32x4};

use crate::error::{PlaneError, PlaneName};
use crate::plane::{pixel_row_len, row_start, Plane, PlaneMut, BYTES_PER_PIXEL};
use crate::Size;

/// Multiplies the colors of each pixel by its alpha, and rounds down.
///
/// # Errors
///
/// Fails without writing anything when a plane cannot hold an image of this size.
pub fn multiply_alpha(src: Plane<'_, u8>, dst: &mut PlaneMut<'_, u8>, size: Size) -> Result<(), PlaneError> {
    convert(src, dst, size, multiply_row)
}

/// Does the same as [`multiply_alpha`], but replaces the image.
///
/// # Errors
///
/// Fails without writing anything when the plane cannot hold an image of this size.
pub fn multiply_alpha_in_place(image: &mut PlaneMut<'_, u8>, size: Size) -> Result<(), PlaneError> {
    convert_in_place(image, size, multiply_row_in_place)
}

/// Divides the colors of each pixel by its alpha, and rounds down.
///
/// The colors become 0 where the alpha is 0. A color above its alpha is not valid here: its result
/// does not fit in a byte, and wraps around.
///
/// # Errors
///
/// Fails without writing anything when a plane cannot hold an image of this size.
pub fn unmultiply_alpha(src: Plane<'_, u8>, dst: &mut PlaneMut<'_, u8>, size: Size) -> Result<(), PlaneError> {
    convert(src, dst, size, |src, dst| convert_row(src, dst, unmultiply))
}

/// Does the same as [`unmultiply_alpha`], but replaces the image.
///
/// # Errors
///
/// Fails without writing anything when the plane cannot hold an image of this size.
pub fn unmultiply_alpha_in_place(image: &mut PlaneMut<'_, u8>, size: Size) -> Result<(), PlaneError> {
    convert_in_place(image, size, |row| convert_row_in_place(row, unmultiply))
}

/// Does the same as [`multiply_alpha`](crate::multiply_alpha) for one row. The length of `dst` gives the width.
///
/// # Errors
///
/// Fails without writing anything when `src` is too short.
#[inline]
pub fn multiply_alpha_row(src: &[u8], dst: &mut [u8]) -> Result<(), PlaneError> {
    multiply_row(row_start(PlaneName::Source, src, dst.len())?, dst);
    Ok(())
}

/// Does the same as [`multiply_alpha_in_place`](crate::multiply_alpha_in_place) for one row.
#[inline]
pub fn multiply_alpha_row_in_place(row: &mut [u8]) {
    multiply_row_in_place(row);
}

/// Does the same as [`unmultiply_alpha`](crate::unmultiply_alpha) for one row. The length of `dst` gives the width.
///
/// # Errors
///
/// Fails without writing anything when `src` is too short.
#[inline]
pub fn unmultiply_alpha_row(src: &[u8], dst: &mut [u8]) -> Result<(), PlaneError> {
    convert_row(row_start(PlaneName::Source, src, dst.len())?, dst, unmultiply);
    Ok(())
}

/// Does the same as [`unmultiply_alpha_in_place`](crate::unmultiply_alpha_in_place) for one row.
#[inline]
pub fn unmultiply_alpha_row_in_place(row: &mut [u8]) {
    convert_row_in_place(row, unmultiply);
}

type Pixel = [u8; BYTES_PER_PIXEL];

#[inline]
fn multiply_row(src: &[u8], dst: &mut [u8]) {
    let (mut blocks, mut dst_blocks) = (src.chunks_exact(BLOCK), dst.chunks_exact_mut(BLOCK));
    for (src, dst) in blocks.by_ref().zip(dst_blocks.by_ref()) {
        dst.copy_from_slice(&multiply_block(src));
    }
    convert_row(blocks.remainder(), dst_blocks.into_remainder(), multiply);
}

#[inline]
fn multiply_row_in_place(row: &mut [u8]) {
    let mut blocks = row.chunks_exact_mut(BLOCK);
    for block in blocks.by_ref() {
        let result = multiply_block(block);
        block.copy_from_slice(&result);
    }
    convert_row_in_place(blocks.into_remainder(), multiply);
}

/// Size of the pixels in a vector.
const BLOCK: usize = 4 * BYTES_PER_PIXEL;

/// Does the same as [`multiply`] for 4 pixels.
///
/// The compiler does not find this by itself: some versions make vectors of 32-bit values, and others none.
#[inline]
fn multiply_block(pixels: &[u8]) -> [u8; BLOCK] {
    let mut bytes = [0; BLOCK];
    bytes.copy_from_slice(pixels);
    let pixels: u16x8 = cast(bytes);
    let low_bytes = u16x8::splat(0xFF);

    let alpha = cast::<u16x8, u32x4>(pixels) >> 24;
    let alpha: u16x8 = cast(alpha | (alpha << 16));
    // The alpha itself is multiplied by 255, so it does not change.
    let alpha_or_255 = (alpha & cast::<_, u16x8>([0xFFFFu32; 4])) | cast::<_, u16x8>([0x00FF_0000u32; 4]);

    // For any product of two bytes, `x / 255` is the high byte of this.
    let divide = |product: u16x8| {
        let next = product + u16x8::splat(1);
        next + (next >> 8)
    };
    let (blue_red, green_alpha) = (pixels & low_bytes, pixels >> 8);
    let blue_red = divide(blue_red * alpha) >> 8;
    let green_alpha = divide(green_alpha * alpha_or_255) & u16x8::splat(0xFF00);
    cast(blue_red | green_alpha)
}

/// Computes `color * alpha / 255` for each color, two at a time.
#[inline]
fn multiply(pixel: Pixel) -> Pixel {
    const LOW_BYTES: u32 = 0x00FF_00FF;
    let pixel = u32::from_le_bytes(pixel);
    let alpha = pixel >> 24;
    let divide = |products: u32| {
        let next = products + 0x0001_0001;
        next + ((next >> 8) & LOW_BYTES)
    };
    let blue_red = divide((pixel & LOW_BYTES) * alpha);
    // The alpha itself is multiplied by 255, so it does not change.
    let green_alpha = divide(((pixel >> 8) & 0xFF | 0x00FF_0000) * alpha);
    ((blue_red >> 8) & LOW_BYTES | green_alpha & !LOW_BYTES).to_le_bytes()
}

/// `255 / alpha` for each alpha, times 65536 and rounded up. The value for an alpha of 0 is 0.
///
/// Rounding up adds less than 1 to each value, so less than `255 / 65536` to the quotient of a color.
/// This is less than `1 / 255`, the least that would change a quotient once rounded down.
const INVERSES: [u32; 256] = {
    let mut inverses = [0; 256];
    let mut alpha = 1;
    let mut index = 1;
    while index < inverses.len() {
        inverses[index] = (255u32 << 16).div_ceil(alpha);
        alpha += 1;
        index += 1;
    }
    inverses
};

/// Computes `color * 255 / alpha` without a division, which is slow.
#[inline]
fn unmultiply([b, g, r, a]: Pixel) -> Pixel {
    let inverse = INVERSES[usize::from(a)];
    let [b, g, r] = [b, g, r].map(|color| low_byte((u32::from(color) * inverse) >> 16));
    [b, g, r, a]
}

#[inline]
fn low_byte(value: u32) -> u8 {
    value.to_le_bytes()[0]
}

fn convert(
    src: Plane<'_, u8>,
    dst: &mut PlaneMut<'_, u8>,
    size: Size,
    convert_row: impl Fn(&[u8], &mut [u8]),
) -> Result<(), PlaneError> {
    let row_len = pixel_row_len(size.width);
    src.check(PlaneName::Source, row_len, size.height)?;
    dst.check(PlaneName::Destination, row_len, size.height)?;

    if row_len == 0 {
        return Ok(());
    }
    for y in 0..size.height {
        convert_row(src.row(y, row_len), dst.row_mut(y, row_len));
    }
    Ok(())
}

#[inline]
fn convert_row(src: &[u8], dst: &mut [u8], convert_pixel: impl Fn(Pixel) -> Pixel) {
    let pixels = src
        .chunks_exact(BYTES_PER_PIXEL)
        .zip(dst.chunks_exact_mut(BYTES_PER_PIXEL));
    for (src, dst) in pixels {
        dst.copy_from_slice(&convert_pixel([src[0], src[1], src[2], src[3]]));
    }
}

fn convert_in_place(
    image: &mut PlaneMut<'_, u8>,
    size: Size,
    convert_row: impl Fn(&mut [u8]),
) -> Result<(), PlaneError> {
    let row_len = pixel_row_len(size.width);
    image.check(PlaneName::Destination, row_len, size.height)?;

    if row_len == 0 {
        return Ok(());
    }
    for y in 0..size.height {
        convert_row(image.row_mut(y, row_len));
    }
    Ok(())
}

#[inline]
fn convert_row_in_place(row: &mut [u8], convert_pixel: impl Fn(Pixel) -> Pixel) {
    for pixel in row.chunks_exact_mut(BYTES_PER_PIXEL) {
        pixel.copy_from_slice(&convert_pixel([pixel[0], pixel[1], pixel[2], pixel[3]]));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_products_are_exact() {
        for color in 0..=u8::MAX {
            for alpha in 0..=u8::MAX {
                let [first, second] = [[color, 0, 255, alpha], [255, color, color, alpha]];
                let pixels: [u8; BLOCK] = cast([first, second, second, first]);
                let result: [Pixel; 4] = cast(multiply_block(&pixels));
                for (pixel, result) in [first, second, second, first].into_iter().zip(result) {
                    let product = |color: u8| (u32::from(color) * u32::from(alpha) / 255).to_le_bytes()[0];
                    let expected = [product(pixel[0]), product(pixel[1]), product(pixel[2]), alpha];
                    assert_eq!(result, expected, "{pixel:?}");
                    assert_eq!(multiply(pixel), expected, "{pixel:?}");
                }
            }
        }
    }
}
