use crate::error::{PlaneError, PlaneName};
use crate::plane::{pixel_row_len, row_start, Plane, PlaneMut, BYTES_PER_PIXEL};
use crate::Size;

/// Multiplies the colors of each pixel by its alpha, and rounds down.
///
/// # Errors
///
/// Fails without writing anything when a plane cannot hold an image of this size.
pub fn multiply_alpha(src: Plane<'_, u8>, dst: &mut PlaneMut<'_, u8>, size: Size) -> Result<(), PlaneError> {
    convert(src, dst, size, multiply)
}

/// Does the same as [`multiply_alpha`], but replaces the image.
///
/// # Errors
///
/// Fails without writing anything when the plane cannot hold an image of this size.
pub fn multiply_alpha_in_place(image: &mut PlaneMut<'_, u8>, size: Size) -> Result<(), PlaneError> {
    convert_in_place(image, size, multiply)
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
    convert(src, dst, size, unmultiply)
}

/// Does the same as [`unmultiply_alpha`], but replaces the image.
///
/// # Errors
///
/// Fails without writing anything when the plane cannot hold an image of this size.
pub fn unmultiply_alpha_in_place(image: &mut PlaneMut<'_, u8>, size: Size) -> Result<(), PlaneError> {
    convert_in_place(image, size, unmultiply)
}

/// Does the same as [`multiply_alpha`](crate::multiply_alpha) for one row. The length of `dst` gives the width.
///
/// # Errors
///
/// Fails without writing anything when `src` is too short.
#[inline]
pub fn multiply_alpha_row(src: &[u8], dst: &mut [u8]) -> Result<(), PlaneError> {
    convert_row(row_start(PlaneName::Source, src, dst.len())?, dst, multiply);
    Ok(())
}

/// Does the same as [`multiply_alpha_in_place`](crate::multiply_alpha_in_place) for one row.
#[inline]
pub fn multiply_alpha_row_in_place(row: &mut [u8]) {
    convert_row_in_place(row, multiply);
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
fn multiply([b, g, r, a]: Pixel) -> Pixel {
    let [b, g, r] = [b, g, r].map(|color| low_byte(u32::from(color) * u32::from(a) / 255));
    [b, g, r, a]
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
    convert_pixel: impl Fn(Pixel) -> Pixel,
) -> Result<(), PlaneError> {
    let row_len = pixel_row_len(size.width);
    src.check(PlaneName::Source, row_len, size.height)?;
    dst.check(PlaneName::Destination, row_len, size.height)?;

    if row_len == 0 {
        return Ok(());
    }
    for y in 0..size.height {
        convert_row(src.row(y, row_len), dst.row_mut(y, row_len), &convert_pixel);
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
    convert_pixel: impl Fn(Pixel) -> Pixel,
) -> Result<(), PlaneError> {
    let row_len = pixel_row_len(size.width);
    image.check(PlaneName::Destination, row_len, size.height)?;

    if row_len == 0 {
        return Ok(());
    }
    for y in 0..size.height {
        convert_row_in_place(image.row_mut(y, row_len), &convert_pixel);
    }
    Ok(())
}

#[inline]
fn convert_row_in_place(row: &mut [u8], convert_pixel: impl Fn(Pixel) -> Pixel) {
    for pixel in row.chunks_exact_mut(BYTES_PER_PIXEL) {
        pixel.copy_from_slice(&convert_pixel([pixel[0], pixel[1], pixel[2], pixel[3]]));
    }
}
