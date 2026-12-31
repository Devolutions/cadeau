//! YCbCr 4:4:4, where each pixel has its own chroma.

use bytemuck::cast;
use wide::{i16x8, i32x4, u8x16};

use crate::convert::{row_start, Kernels};
use crate::error::{ConvertError, PlaneName};
use crate::plane::{check_planes, Chroma, Plane, PlaneMut, Size, Yuv444, Yuv444Mut, BYTES_PER_PIXEL};
use crate::simd::{load, narrow, split_channels, weigh, Simd, BYTES, PIXELS};

/// Converts a BGRA frame to YCbCr 4:4:4.
///
/// The luma is the same as the one of [`bgra_to_yuv420`](crate::bgra_to_yuv420). An empty frame is accepted and does
/// nothing.
///
/// # Errors
///
/// Fails without writing anything when a plane cannot hold a frame of this size.
pub fn bgra_to_yuv444(src: Plane<'_>, dst: &mut Yuv444Mut<'_>, size: Size) -> Result<(), ConvertError> {
    forward(src, dst, size, Simd::luma_row, chroma_row)
}

/// Converts a YCbCr 4:4:4 frame to BGRA, with an alpha of 255.
///
/// An empty frame is accepted and does nothing.
///
/// # Errors
///
/// Fails without writing anything when a plane cannot hold a frame of this size.
pub fn yuv444_to_bgra(src: Yuv444<'_>, dst: &mut PlaneMut<'_>, size: Size) -> Result<(), ConvertError> {
    backward(src, dst, size, bgra_row)
}

/// Converts one row of BGRA to luma, U and V, for images that are not a single slice. The length of `y` is the width.
///
/// # Errors
///
/// Fails without writing anything when a row is too short.
#[inline]
pub fn bgra_row_to_yuv444(bgra: &[u8], y: &mut [u8], u: &mut [u8], v: &mut [u8]) -> Result<(), ConvertError> {
    let width = y.len();
    let bgra = row_start(PlaneName::Bgra, bgra, width.saturating_mul(BYTES_PER_PIXEL))?;
    row_start(PlaneName::U, u, width)?;
    row_start(PlaneName::V, v, width)?;
    Simd::luma_row(bgra, y);
    chroma_row(bgra, &mut u[..width], &mut v[..width]);
    Ok(())
}

/// Converts one row of luma, U and V to BGRA, for images that are not a single slice. The length of `y` is the width.
///
/// # Errors
///
/// Fails without writing anything when a row is too short.
#[inline]
pub fn yuv444_row_to_bgra(y: &[u8], u: &[u8], v: &[u8], bgra: &mut [u8]) -> Result<(), ConvertError> {
    let (width, row_len) = (y.len(), y.len().saturating_mul(BYTES_PER_PIXEL));
    let u = row_start(PlaneName::U, u, width)?;
    let v = row_start(PlaneName::V, v, width)?;
    row_start(PlaneName::Bgra, bgra, row_len)?;
    bgra_row(y, u, v, &mut bgra[..row_len]);
    Ok(())
}

/// Converts with these functions for a row of luma, and for a row of U and V.
pub(crate) fn forward(
    src: Plane<'_>,
    dst: &mut Yuv444Mut<'_>,
    size: Size,
    luma_row: impl Fn(&[u8], &mut [u8]),
    chroma_row: impl Fn(&[u8], &mut [u8], &mut [u8]),
) -> Result<(), ConvertError> {
    check_planes(
        size,
        Chroma::Full,
        (src.data.len(), src.stride),
        (dst.y.data.len(), dst.y.stride),
        (dst.u.data.len(), dst.u.stride),
        (dst.v.data.len(), dst.v.stride),
    )?;
    if size.width == 0 {
        return Ok(());
    }
    for line in 0..size.height {
        let bgra = &src.data[line * src.stride..][..size.width * BYTES_PER_PIXEL];
        let [y, u, v] =
            [&mut dst.y, &mut dst.u, &mut dst.v].map(|plane| &mut plane.data[line * plane.stride..][..size.width]);
        luma_row(bgra, y);
        chroma_row(bgra, u, v);
    }
    Ok(())
}

/// Converts with this function for a row.
pub(crate) fn backward(
    src: Yuv444<'_>,
    dst: &mut PlaneMut<'_>,
    size: Size,
    bgra_row: impl Fn(&[u8], &[u8], &[u8], &mut [u8]),
) -> Result<(), ConvertError> {
    check_planes(
        size,
        Chroma::Full,
        (dst.data.len(), dst.stride),
        (src.y.data.len(), src.y.stride),
        (src.u.data.len(), src.u.stride),
        (src.v.data.len(), src.v.stride),
    )?;
    if size.width == 0 {
        return Ok(());
    }
    for line in 0..size.height {
        let [y, u, v] = [src.y, src.u, src.v].map(|plane| &plane.data[line * plane.stride..][..size.width]);
        bgra_row(
            y,
            u,
            v,
            &mut dst.data[line * dst.stride..][..size.width * BYTES_PER_PIXEL],
        );
    }
    Ok(())
}

fn chroma_row(bgra: &[u8], u: &mut [u8], v: &mut [u8]) {
    let mut bgra = bgra.chunks_exact(BYTES);
    let mut u = u.chunks_exact_mut(PIXELS);
    let mut v = v.chunks_exact_mut(PIXELS);
    for ((bgra, u), v) in bgra.by_ref().zip(u.by_ref()).zip(v.by_ref()) {
        let [new_u, new_v] = chroma_block(bgra);
        u.copy_from_slice(&new_u);
        v.copy_from_slice(&new_v);
    }

    let (rest, u, v) = (bgra.remainder(), u.into_remainder(), v.into_remainder());
    if !rest.is_empty() {
        let mut block = [0; BYTES];
        block[..rest.len()].copy_from_slice(rest);
        let [new_u, new_v] = chroma_block(&block);
        u.copy_from_slice(&new_u[..u.len()]);
        v.copy_from_slice(&new_v[..v.len()]);
    }
}

/// Computes U and V for 16 pixels.
#[inline]
fn chroma_block(bgra: &[u8]) -> [[u8; PIXELS]; 2] {
    // 128, scaled like the weights. Adding it before the shift is the same as adding 128 after.
    let offset = i32x4::splat(128 << 8);
    let pixels = load(bgra).map(split_channels);
    [([128, -29], -99), ([-12, 128], -116)].map(|(br_weights, g_weight)| {
        narrow(pixels.map(|(br, ga)| (weigh(br, ga, br_weights, g_weight) + offset) >> 8)).to_array()
    })
}

fn bgra_row(y: &[u8], u: &[u8], v: &[u8], bgra: &mut [u8]) {
    let mut planes = [y, u, v].map(|plane| plane.chunks_exact(PIXELS));
    let mut bgra = bgra.chunks_exact_mut(BYTES);
    let [y, u, v] = &mut planes;
    for (((y, u), v), bgra) in y.zip(u).zip(v).zip(bgra.by_ref()) {
        bgra.copy_from_slice(&bgra_block([y, u, v]));
    }

    let bgra = bgra.into_remainder();
    if !bgra.is_empty() {
        let mut rest = [[0; PIXELS]; 3];
        for (rest, plane) in rest.iter_mut().zip(&planes) {
            let plane = plane.remainder();
            rest[..plane.len()].copy_from_slice(plane);
        }
        let [y, u, v] = &rest;
        bgra.copy_from_slice(&bgra_block([y, u, v])[..bgra.len()]);
    }
}

/// Converts 16 pixels, with the formulas of the vector version for 4:2:0.
#[inline]
fn bgra_block(planes: [&[u8]; 3]) -> [u8; BYTES] {
    let [y, u, v] = planes.map(|plane| {
        let mut samples = [0; PIXELS];
        samples.copy_from_slice(plane);
        let samples = u8x16::new(samples);
        [
            u8x16::unpack_low(samples, u8x16::ZERO),
            u8x16::unpack_high(samples, u8x16::ZERO),
        ]
        .map(cast::<u8x16, i16x8>)
    });
    let half = |i: usize| {
        let (y, u, v) = (y[i], u[i] - i16x8::splat(128), v[i] - i16x8::splat(128));
        let b: i16x8 = y + u + ((u * i16x8::splat(219)) >> 8);
        let g: i16x8 = y + ((u * i16x8::splat(-48) - v * i16x8::splat(120)) >> 8);
        let r: i16x8 = y + v + ((v * i16x8::splat(147)) >> 8);
        (b, g, r)
    };
    let (low, high) = (half(0), half(1));
    let b = u8x16::narrow_i16x8(low.0, high.0);
    let g = u8x16::narrow_i16x8(low.1, high.1);
    let r = u8x16::narrow_i16x8(low.2, high.2);

    let (br_low, br_high) = (u8x16::unpack_low(b, r), u8x16::unpack_high(b, r));
    let (g_low, g_high) = (u8x16::unpack_low(g, u8x16::ZERO), u8x16::unpack_high(g, u8x16::ZERO));
    // As for 4:2:0, the alpha is set last.
    let opaque: u8x16 = cast([[0u8, 0, 0, 0xFF]; 4]);
    cast([
        u8x16::unpack_low(br_low, g_low) | opaque,
        u8x16::unpack_high(br_low, g_low) | opaque,
        u8x16::unpack_low(br_high, g_high) | opaque,
        u8x16::unpack_high(br_high, g_high) | opaque,
    ])
}
