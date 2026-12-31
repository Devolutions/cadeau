//! The C functions of XPP for YCbCr, which both `xmf.dll` and the static library `xpp` export.
//!
//! A program that links `xmf.dll` before `xpp` takes them from there, and must not get them again with the other functions of
//! `xpp`. The linker takes whole object files, and there is one per crate, so they have their own.

use xmf_color::{bgra_row_to_luma, bgra_row_to_yuv444, bgra_rows_to_chroma, yuv420_row_to_bgra, yuv444_row_to_bgra};
use xpp_ffi_rows::{bgra_len, half_rounded_up, image_size, is_empty, read_planes, signed, status, Rows, XppStatus};

/// Converts YCbCr 4:2:0, full range BT.709, to BGRA with an alpha of 255. U and V have half the size, rounded up.
///
/// # Safety
///
/// `src` and `src_step` must be null, or point to three planes of these sizes that are readable, and to their steps. `dst`
/// must be null, or point to an image of this size that is writable. It must not overlap the planes.
#[no_mangle]
pub unsafe extern "C" fn Xpp_YCbCr420ToRGB_8u_P3AC4R(
    src: *const *const u8,
    src_step: *const u32,
    dst: *mut u8,
    dst_step: u32,
    width: u32,
    height: u32,
) -> XppStatus {
    status(|| {
        let size = image_size(width, height)?;
        if is_empty(size) {
            return Some(());
        }
        let chroma = half_rounded_up(size);
        // SAFETY: Same contract.
        let [luma, u, v] = unsafe { read_planes(src, src_step, [size, chroma, chroma]) }?;
        let bgra = Rows::new(dst, signed(dst_step), bgra_len(size)?, size.height)?;

        for y in 0..size.height {
            // SAFETY: The caller guarantees that the rows are readable.
            let [luma, u, v] = [(luma, y), (u, y / 2), (v, y / 2)].map(|(plane, y)| unsafe { plane.row(y) });
            // SAFETY: The caller guarantees that the row is writable, and overlaps no other one.
            let bgra = unsafe { bgra.row_mut(y) };
            yuv420_row_to_bgra(luma, u, v, bgra).ok()?;
        }
        Some(())
    })
}

/// Converts BGRA to YCbCr 4:2:0, full range BT.709. U and V have half the size, rounded up.
///
/// # Safety
///
/// `src` must be null, or point to an image of this size that is readable. `dst` and `dst_step` must be null, or point to
/// three planes of these sizes that are writable, and to their steps. They must not overlap the image.
#[no_mangle]
pub unsafe extern "C" fn Xpp_RGBToYCbCr420_8u_P3AC4R(
    src: *const u8,
    src_step: u32,
    dst: *const *mut u8,
    dst_step: *const u32,
    width: u32,
    height: u32,
) -> XppStatus {
    status(|| {
        let size = image_size(width, height)?;
        if is_empty(size) {
            return Some(());
        }
        let chroma = half_rounded_up(size);
        let bgra = Rows::new_const(src, signed(src_step), bgra_len(size)?, size.height)?;
        // SAFETY: Same contract.
        let [luma, u, v] = unsafe { read_planes(dst, dst_step, [size, chroma, chroma]) }?;

        for y in 0..chroma.height {
            // SAFETY: The caller guarantees that the row is readable.
            let top = unsafe { bgra.row(2 * y) };
            let bottom: &[u8] = if 2 * y + 1 < size.height {
                // SAFETY: Same as above.
                unsafe { bgra.row(2 * y + 1) }
            } else {
                &[]
            };
            for (y, bgra) in [(2 * y, top), (2 * y + 1, bottom)] {
                if !bgra.is_empty() {
                    // SAFETY: The caller guarantees that the row is writable, and does not overlap the image.
                    bgra_row_to_luma(bgra, unsafe { luma.row_mut(y) }).ok()?;
                }
            }
            // SAFETY: Same as above.
            unsafe { Rows::write_rows([u, v], y, |[u, v]| bgra_rows_to_chroma(top, bottom, u, v)) }.ok()?;
        }
        Some(())
    })
}

/// Converts YCbCr 4:4:4, full range BT.709, to BGRA with an alpha of 255.
///
/// # Safety
///
/// `src` and `src_step` must be null, or point to three planes of this size that are readable, and to their steps. `dst`
/// must be null, or point to an image of this size that is writable. It must not overlap the planes.
#[no_mangle]
pub unsafe extern "C" fn Xpp_YCbCr444ToRGB_8u_P3AC4R(
    src: *const *const u8,
    src_step: *const u32,
    dst: *mut u8,
    dst_step: u32,
    width: u32,
    height: u32,
) -> XppStatus {
    status(|| {
        let size = image_size(width, height)?;
        if is_empty(size) {
            return Some(());
        }
        // SAFETY: Same contract.
        let planes = unsafe { read_planes(src, src_step, [size; 3]) }?;
        let bgra = Rows::new(dst, signed(dst_step), bgra_len(size)?, size.height)?;

        for y in 0..size.height {
            // SAFETY: The caller guarantees that the rows are readable.
            let [luma, u, v] = planes.map(|plane| unsafe { plane.row(y) });
            // SAFETY: The caller guarantees that the row is writable, and overlaps no other one.
            let bgra = unsafe { bgra.row_mut(y) };
            yuv444_row_to_bgra(luma, u, v, bgra).ok()?;
        }
        Some(())
    })
}

/// Converts BGRA to YCbCr 4:4:4, full range BT.709.
///
/// # Safety
///
/// `src` must be null, or point to an image of this size that is readable. `dst` and `dst_step` must be null, or point to
/// three planes of this size that are writable, and to their steps. They must not overlap the image.
#[no_mangle]
pub unsafe extern "C" fn Xpp_RGBToYCbCr444_8u_P3AC4R(
    src: *const u8,
    src_step: u32,
    dst: *const *mut u8,
    dst_step: *const u32,
    width: u32,
    height: u32,
) -> XppStatus {
    status(|| {
        let size = image_size(width, height)?;
        if is_empty(size) {
            return Some(());
        }
        let bgra = Rows::new_const(src, signed(src_step), bgra_len(size)?, size.height)?;
        // SAFETY: Same contract.
        let planes = unsafe { read_planes(dst, dst_step, [size; 3]) }?;

        for y in 0..size.height {
            // SAFETY: The caller guarantees that the row is readable.
            let bgra = unsafe { bgra.row(y) };
            // SAFETY: The caller guarantees that the rows are writable, and do not overlap the image.
            unsafe { Rows::write_rows(planes, y, |[luma, u, v]| bgra_row_to_yuv444(bgra, luma, u, v)) }.ok()?;
        }
        Some(())
    })
}
