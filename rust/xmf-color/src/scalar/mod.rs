//! Plain versions of the conversions, one pixel at a time.
//!
//! They define the expected results, and follow the C code closely. The functions at the crate
//! root return the same bytes faster, so use these only to check them.

mod avc444;

pub use avc444::{avc444_to_bgra, bgra_to_avc444};

use crate::convert::{backward, forward, Kernels};
use crate::error::ConvertError;
use crate::plane::{Plane, PlaneMut, Rect, Size, Yuv420, Yuv420Mut, Yuv444, Yuv444Mut, BYTES_PER_PIXEL};
use crate::yuv444;

/// Row functions that work one pixel at a time.
pub(crate) struct Scalar;

impl Kernels for Scalar {
    fn luma_row(bgra: &[u8], y: &mut [u8]) {
        luma_row(bgra, y);
    }

    fn chroma_row(top: &[u8], bottom: &[u8], u: &mut [u8], v: &mut [u8]) {
        chroma_row(top, bottom, u, v);
    }

    fn bgra_row(y: &[u8], u: &[u8], v: &[u8], bgra: &mut [u8]) {
        bgra_row(y, u, v, bgra);
    }
}

/// Does the same as [`bgra_to_yuv420`](crate::bgra_to_yuv420), one pixel at a time.
///
/// # Errors
///
/// Fails without writing anything when a plane cannot hold a frame of this size.
pub fn bgra_to_yuv420(src: Plane<'_>, dst: &mut Yuv420Mut<'_>, size: Size) -> Result<(), ConvertError> {
    forward::<Scalar>(src, dst, size, Rect::whole(size))
}

/// Does the same as [`yuv420_to_bgra`](crate::yuv420_to_bgra), one pixel at a time.
///
/// # Errors
///
/// Fails without writing anything when a plane cannot hold a frame of this size.
pub fn yuv420_to_bgra(src: Yuv420<'_>, dst: &mut PlaneMut<'_>, size: Size) -> Result<(), ConvertError> {
    backward::<Scalar>(src, dst, size, Rect::whole(size))
}

/// Does the same as [`bgra_to_yuv444`](crate::bgra_to_yuv444), one pixel at a time.
///
/// # Errors
///
/// Fails without writing anything when a plane cannot hold a frame of this size.
pub fn bgra_to_yuv444(src: Plane<'_>, dst: &mut Yuv444Mut<'_>, size: Size) -> Result<(), ConvertError> {
    yuv444::forward(src, dst, size, |bgra, y, u, v| {
        luma_row(bgra, y);
        for ((pixel, u), v) in bgra.chunks_exact(BYTES_PER_PIXEL).zip(u).zip(v) {
            [*u, *v] = chroma([pixel[0], pixel[1], pixel[2]].map(i32::from));
        }
    })
}

/// Does the same as [`yuv444_to_bgra`](crate::yuv444_to_bgra), one pixel at a time.
///
/// # Errors
///
/// Fails without writing anything when a plane cannot hold a frame of this size.
pub fn yuv444_to_bgra(src: Yuv444<'_>, dst: &mut PlaneMut<'_>, size: Size) -> Result<(), ConvertError> {
    yuv444::backward(src, dst, size, |y, u, v, bgra| {
        for (((y, u), v), pixel) in y.iter().zip(u).zip(v).zip(bgra.chunks_exact_mut(BYTES_PER_PIXEL)) {
            pixel.copy_from_slice(&bgra_pixel(*y, *u, *v));
        }
    })
}

/// `Y = (54 R + 183 G + 18 B) >> 8`
///
/// The factors add up to 255, not 256, so white has a luma of 254.
#[inline]
pub(crate) fn luma_row(bgra: &[u8], y: &mut [u8]) {
    for (pixel, y) in bgra.chunks_exact(BYTES_PER_PIXEL).zip(y) {
        let [b, g, r] = [pixel[0], pixel[1], pixel[2]].map(i32::from);
        *y = clamp_to_u8((54 * r + 183 * g + 18 * b) >> 8);
    }
}

/// Computes a sample of U and V for the average color of each block.
///
/// It is the sums over the block divided by 4, rounded down. Blocks cut by an odd edge
/// only have 1 or 2 pixels, but C still divides by 4, which weakens their chroma. This is kept.
#[inline]
pub(crate) fn chroma_row(top: &[u8], bottom: &[u8], u: &mut [u8], v: &mut [u8]) {
    const BLOCK: usize = 2 * BYTES_PER_PIXEL;

    let mut bottom = bottom.chunks(BLOCK);

    for ((top, u), v) in top.chunks(BLOCK).zip(u).zip(v) {
        let bottom = bottom.next().unwrap_or_default();
        let (top, bottom) = (sum_pixels(top), sum_pixels(bottom));
        [*u, *v] = chroma([0, 1, 2].map(|channel| (top[channel] + bottom[channel]) >> 2));
    }
}

/// `U = ((-29 R - 99 G + 128 B) >> 8) + 128` and `V = ((128 R - 116 G - 12 B) >> 8) + 128`
#[inline]
fn chroma([b, g, r]: [i32; 3]) -> [u8; 2] {
    [
        clamp_to_u8(((-29 * r - 99 * g + 128 * b) >> 8) + 128),
        clamp_to_u8(((128 * r - 116 * g - 12 * b) >> 8) + 128),
    ]
}

/// Adds B, G and R of up to two pixels.
#[inline]
fn sum_pixels(pixels: &[u8]) -> [i32; 3] {
    match *pixels {
        [b0, g0, r0, _, b1, g1, r1, _] => [[b0, b1], [g0, g1], [r0, r1]].map(|[a, b]| i32::from(a) + i32::from(b)),
        [b, g, r, _] => [b, g, r].map(i32::from),
        _ => [0; 3],
    }
}

#[inline]
pub(crate) fn bgra_row(y: &[u8], u: &[u8], v: &[u8], bgra: &mut [u8]) {
    for (x, (y, pixel)) in y.iter().zip(bgra.chunks_exact_mut(BYTES_PER_PIXEL)).enumerate() {
        pixel.copy_from_slice(&bgra_pixel(*y, u[x / 2], v[x / 2]));
    }
}

/// `R = (256 Y + 403 V) >> 8`, `G = (256 Y - 48 U - 120 V) >> 8` and `B = (256 Y + 475 U) >> 8`
///
/// 128 is first subtracted from U and V.
#[inline]
fn bgra_pixel(y: u8, u: u8, v: u8) -> [u8; BYTES_PER_PIXEL] {
    let y = i32::from(y) << 8;
    let u = i32::from(u) - 128;
    let v = i32::from(v) - 128;

    let r = (y + 403 * v) >> 8;
    let g = (y - 48 * u - 120 * v) >> 8;
    let b = (y + 475 * u) >> 8;
    [clamp_to_u8(b), clamp_to_u8(g), clamp_to_u8(r), 0xFF]
}

#[inline]
fn clamp_to_u8(value: i32) -> u8 {
    value.clamp(0, 255).to_le_bytes()[0]
}
