use crate::error::{ConvertError, PlaneName};
use crate::plane::{check_planes, Chroma, Plane, PlaneMut, Rect, Size, Yuv420, Yuv420Mut, BYTES_PER_PIXEL};
use crate::simd::Simd;

/// The row functions that do the work, so that both versions share the same loops.
pub(crate) trait Kernels {
    /// Converts a row of BGRA to luma.
    fn luma_row(bgra: &[u8], y: &mut [u8]);

    /// Converts two rows of BGRA to a row of U and a row of V.
    ///
    /// `bottom` is empty when the blocks only have one row.
    fn chroma_row(top: &[u8], bottom: &[u8], u: &mut [u8], v: &mut [u8]);

    /// Converts a row of luma and its chroma to BGRA.
    fn bgra_row(y: &[u8], u: &[u8], v: &[u8], bgra: &mut [u8]);
}

/// Converts a BGRA frame to YCbCr 4:2:0.
///
/// An empty frame is accepted and does nothing.
///
/// # Errors
///
/// Fails without writing anything when a plane cannot hold a frame of this size.
pub fn bgra_to_yuv420(src: Plane<'_>, dst: &mut Yuv420Mut<'_>, size: Size) -> Result<(), ConvertError> {
    forward::<Simd>(src, dst, size, Rect::whole(size))
}

/// Converts part of a BGRA frame to the same part of a YCbCr 4:2:0 frame.
///
/// `src` and `dst` both start at the top left corner of the frame, not of the rectangle.
///
/// Chroma is shared by 2x2 blocks of pixels, so a rectangle with odd edges is first grown to
/// whole blocks. The result is always what [`bgra_to_yuv420`] would write there, and `src` must
/// be valid for up to one pixel around the rectangle.
///
/// # Errors
///
/// Fails without writing anything when a plane cannot hold a frame of this size, or when the
/// rectangle is not inside the frame.
pub fn bgra_to_yuv420_rect(
    src: Plane<'_>,
    dst: &mut Yuv420Mut<'_>,
    size: Size,
    rect: Rect,
) -> Result<(), ConvertError> {
    forward::<Simd>(src, dst, size, rect)
}

/// Converts a YCbCr 4:2:0 frame to BGRA, with an alpha of 255.
///
/// An empty frame is accepted and does nothing.
///
/// # Errors
///
/// Fails without writing anything when a plane cannot hold a frame of this size.
pub fn yuv420_to_bgra(src: Yuv420<'_>, dst: &mut PlaneMut<'_>, size: Size) -> Result<(), ConvertError> {
    backward::<Simd>(src, dst, size, Rect::whole(size))
}

/// Converts part of a YCbCr 4:2:0 frame to the same part of a BGRA frame.
///
/// `src` and `dst` both start at the top left corner of the frame, not of the rectangle. As in
/// [`bgra_to_yuv420_rect`], a rectangle with odd edges is first grown to whole 2x2 blocks.
///
/// # Errors
///
/// Fails without writing anything when a plane cannot hold a frame of this size, or when the
/// rectangle is not inside the frame.
pub fn yuv420_to_bgra_rect(
    src: Yuv420<'_>,
    dst: &mut PlaneMut<'_>,
    size: Size,
    rect: Rect,
) -> Result<(), ConvertError> {
    backward::<Simd>(src, dst, size, rect)
}

/// Converts one row of BGRA to luma, for images that are not a single slice. The length of `y` is the width.
///
/// # Errors
///
/// Fails without writing anything when `bgra` is too short.
#[inline]
pub fn bgra_row_to_luma(bgra: &[u8], y: &mut [u8]) -> Result<(), ConvertError> {
    let bgra = row_start(PlaneName::Bgra, bgra, y.len().saturating_mul(BYTES_PER_PIXEL))?;
    Simd::luma_row(bgra, y);
    Ok(())
}

/// Converts two rows of BGRA to a row of U and a row of V, for images that are not a single slice.
///
/// The length of `top` gives the width. `bottom` is empty for the last row of an odd height.
///
/// # Errors
///
/// Fails without writing anything when a row is too short.
#[inline]
pub fn bgra_rows_to_chroma(top: &[u8], bottom: &[u8], u: &mut [u8], v: &mut [u8]) -> Result<(), ConvertError> {
    let width = top.len() / BYTES_PER_PIXEL;
    let (row_len, chroma_width) = (width * BYTES_PER_PIXEL, width.div_ceil(2));
    let bottom = if bottom.is_empty() {
        bottom
    } else {
        row_start(PlaneName::Bgra, bottom, row_len)?
    };
    row_start(PlaneName::U, u, chroma_width)?;
    row_start(PlaneName::V, v, chroma_width)?;
    Simd::chroma_row(&top[..row_len], bottom, &mut u[..chroma_width], &mut v[..chroma_width]);
    Ok(())
}

/// Converts one row of luma, U and V to BGRA, for images that are not a single slice. The length of `y` is the width.
///
/// # Errors
///
/// Fails without writing anything when a row is too short.
#[inline]
pub fn yuv420_row_to_bgra(y: &[u8], u: &[u8], v: &[u8], bgra: &mut [u8]) -> Result<(), ConvertError> {
    let (row_len, chroma_width) = (y.len().saturating_mul(BYTES_PER_PIXEL), y.len().div_ceil(2));
    let u = row_start(PlaneName::U, u, chroma_width)?;
    let v = row_start(PlaneName::V, v, chroma_width)?;
    row_start(PlaneName::Bgra, bgra, row_len)?;
    Simd::bgra_row(y, u, v, &mut bgra[..row_len]);
    Ok(())
}

pub(crate) fn row_start(plane: PlaneName, row: &[u8], required: usize) -> Result<&[u8], ConvertError> {
    let len = row.len();
    row.get(..required)
        .ok_or(ConvertError::BufferTooSmall { plane, len, required })
}

pub(crate) fn forward<K: Kernels>(
    src: Plane<'_>,
    dst: &mut Yuv420Mut<'_>,
    size: Size,
    rect: Rect,
) -> Result<(), ConvertError> {
    check_planes(
        size,
        Chroma::Subsampled,
        (src.data.len(), src.stride),
        (dst.y.data.len(), dst.y.stride),
        (dst.u.data.len(), dst.u.stride),
        (dst.v.data.len(), dst.v.stride),
    )?;
    rect.check(size)?;
    forward_part::<K>(src, dst, 0, rect.grow([2, 2], size));
    Ok(())
}

/// Converts whole blocks, which can only end with half a block at the edges of the frame.
///
/// `dst` starts at the row `first_row` of the frame, which is even.
pub(crate) fn forward_part<K: Kernels>(src: Plane<'_>, dst: &mut Yuv420Mut<'_>, first_row: usize, rect: Rect) {
    let end = rect.y + rect.height;

    for top in (rect.y..end).step_by(2) {
        let top_row = bgra_row(src, rect, top);
        let bottom_row = if top + 1 < end {
            bgra_row(src, rect, top + 1)
        } else {
            &[]
        };

        let line = top - first_row;
        K::luma_row(top_row, row_mut(&mut dst.y, rect.x, line, rect.width));

        if !bottom_row.is_empty() {
            K::luma_row(bottom_row, row_mut(&mut dst.y, rect.x, line + 1, rect.width));
        }

        let (x, y, width) = (rect.x / 2, line / 2, rect.width.div_ceil(2));
        let u = row_mut(&mut dst.u, x, y, width);
        let v = row_mut(&mut dst.v, x, y, width);
        K::chroma_row(top_row, bottom_row, u, v);
    }
}

pub(crate) fn backward<K: Kernels>(
    src: Yuv420<'_>,
    dst: &mut PlaneMut<'_>,
    size: Size,
    rect: Rect,
) -> Result<(), ConvertError> {
    check_planes(
        size,
        Chroma::Subsampled,
        (dst.data.len(), dst.stride),
        (src.y.data.len(), src.y.stride),
        (src.u.data.len(), src.u.stride),
        (src.v.data.len(), src.v.stride),
    )?;
    rect.check(size)?;
    let rect = rect.grow([2, 2], size);
    let (chroma_x, chroma_width) = (rect.x / 2, rect.width.div_ceil(2));

    for line in rect.y..rect.y + rect.height {
        K::bgra_row(
            row(src.y, rect.x, line, rect.width),
            row(src.u, chroma_x, line / 2, chroma_width),
            row(src.v, chroma_x, line / 2, chroma_width),
            row_mut(dst, rect.x * BYTES_PER_PIXEL, line, rect.width * BYTES_PER_PIXEL),
        );
    }

    Ok(())
}

fn bgra_row(plane: Plane<'_>, rect: Rect, y: usize) -> &[u8] {
    row(plane, rect.x * BYTES_PER_PIXEL, y, rect.width * BYTES_PER_PIXEL)
}

/// Returns `len` bytes of row `y`, starting at byte `x`.
fn row(plane: Plane<'_>, x: usize, y: usize, len: usize) -> &[u8] {
    &plane.data[y * plane.stride + x..][..len]
}

fn row_mut<'a>(plane: &'a mut PlaneMut<'_>, x: usize, y: usize, len: usize) -> &'a mut [u8] {
    &mut plane.data[y * plane.stride + x..][..len]
}
