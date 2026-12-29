use core::ptr;

use xmf_xpp::Size;
use xpp_ffi_rows::{image_size, is_empty, status, Rows, XppStatus, BYTES_PER_PIXEL};

use crate::large::{for_all_rows, Limits};
use crate::uncached::{Writer, Writes};
use crate::Xpp_SimdInit;

/// Copies a rectangle of 4-byte pixels from an image to another one, or to another place of the same image.
///
/// The rows are copied from top to bottom. If the rectangles overlap, use [`Xpp_Move`]. A negative step is for rows that go
/// up in memory, so different signs flip the image.
///
/// # Safety
///
/// `dst` and `src` must be null, or point to images that are writable and readable for these rectangles.
#[no_mangle]
pub unsafe extern "C" fn Xpp_Copy(
    dst: *mut u8,
    dst_step: i32,
    dst_x: i32,
    dst_y: i32,
    width: i32,
    height: i32,
    src: *const u8,
    src_step: i32,
    src_x: i32,
    src_y: i32,
) -> XppStatus {
    Xpp_SimdInit();
    status(|| {
        let Some((row_len, height)) = rectangle_size(width, height)? else {
            return Some(());
        };
        let dst = rectangle(dst, dst_step, (dst_x, dst_y), row_len, height)?;
        let src = rectangle(src.cast_mut(), src_step, (src_x, src_y), row_len, height)?;
        let size = Size {
            width: row_len / BYTES_PER_PIXEL,
            height,
        };
        let limits = Limits::THREADS_AND_UNCACHED;
        for_all_rows(
            size,
            limits,
            &[src.span(height)],
            &[dst.span(height)],
            |part, writes| {
                let mut writer = Writer::new([dst], writes);
                for y in part {
                    match writes {
                        // SAFETY: The caller guarantees that both rows are in their images. If they overlap, there is one part.
                        Writes::Ordinary => unsafe { copy_row(src, dst, y, row_len) },
                        Writes::Uncached => {
                            // SAFETY: The caller guarantees that the row is readable.
                            let from = unsafe { src.row(y) };
                            // SAFETY: The caller guarantees that the row is writable. Only this part has it, and it overlaps no other.
                            unsafe { writer.write(y, |[to]| to.copy_from_slice(from)) };
                        }
                    }
                }
                Some(())
            },
        )
    })
}

/// Copies a rectangle of 4-byte pixels to another place of the same image, even if they overlap.
///
/// A negative step is replaced by the length of a row, as in the C code.
///
/// # Safety
///
/// `data` must be null, or point to an image that is readable and writable for both rectangles.
#[no_mangle]
pub unsafe extern "C" fn Xpp_Move(
    data: *mut u8,
    step: i32,
    dst_x: i32,
    dst_y: i32,
    width: i32,
    height: i32,
    src_x: i32,
    src_y: i32,
) -> XppStatus {
    Xpp_SimdInit();
    status(|| {
        let Some((row_len, height)) = rectangle_size(width, height)? else {
            return Some(());
        };
        let step = if step < 0 { i32::try_from(row_len).ok()? } else { step };
        let dst = rectangle(data, step, (dst_x, dst_y), row_len, height)?;
        let src = rectangle(data, step, (src_x, src_y), row_len, height)?;

        // Reads each row before it is overwritten.
        let from_top = src.address(0) > dst.address(0);
        for index in 0..height {
            let y = if from_top { index } else { height - 1 - index };
            // SAFETY: The caller guarantees that both rows are in the image.
            unsafe { copy_row(src, dst, y, row_len) };
        }
        Some(())
    })
}

/// Returns the length of a row in bytes and the height, or `Some(None)` for an empty rectangle.
#[allow(clippy::option_option)] // `None` is an error, as in all the functions here.
fn rectangle_size(width: i32, height: i32) -> Option<Option<(usize, usize)>> {
    let size = image_size(width.max(0).unsigned_abs(), height.max(0).unsigned_abs())?;
    if is_empty(size) {
        return Some(None);
    }
    Some(Some((size.width.checked_mul(BYTES_PER_PIXEL)?, size.height)))
}

/// Finds a rectangle in an image. The coordinates can be negative, for an address that is not the one of the top left pixel.
fn rectangle(data: *mut u8, step: i32, (x, y): (i32, i32), row_len: usize, height: usize) -> Option<Rows<u8>> {
    if data.is_null() {
        return None;
    }
    let row = isize::try_from(y).ok()?.checked_mul(isize::try_from(step).ok()?)?;
    let column = isize::try_from(x).ok()?.checked_mul(4)?;
    let first = data.wrapping_offset(row.checked_add(column)?);
    Rows::new(first, step, row_len, height)
}

/// # Safety
///
/// Row `y` must be readable in `src` and writable in `dst`, for `len` bytes. The two rows can overlap.
unsafe fn copy_row(src: Rows<u8>, dst: Rows<u8>, y: usize, len: usize) {
    // SAFETY: Same contract.
    unsafe { ptr::copy(src.address(y).cast_const(), dst.address(y), len) };
}
