use core::ops::Range;
use core::ptr;

use xmf_xpp::Size;
use xpp_ffi_rows::{image_size, is_empty, status, Rows, XppStatus, BYTES_PER_PIXEL};

use crate::large::{for_all_rows, Limits};
use crate::simd;
use crate::uncached::{Writer, Writes};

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
    simd::init();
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
                        Writes::Ordinary => unsafe { ptr::copy(src.address(y), dst.address(y), row_len) },
                        Writes::Uncached => {
                            // SAFETY: The caller guarantees that the row is readable.
                            let from = unsafe { src.row(y) };
                            let copy_part = |columns: Range<usize>, to: &mut [u8]| {
                                to.copy_from_slice(&from[columns.start * BYTES_PER_PIXEL..][..to.len()]);
                                Some(())
                            };
                            // SAFETY: The caller guarantees that the row is writable. Only this part has it, and it overlaps no other.
                            unsafe { writer.write_parts(y, [(from.as_ptr(), BYTES_PER_PIXEL)], copy_part) };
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
    simd::init();
    status(|| {
        let Some((row_len, height)) = rectangle_size(width, height)? else {
            return Some(());
        };
        let step = if step < 0 { i32::try_from(row_len).ok()? } else { step };
        let dst = rectangle(data, step, (dst_x, dst_y), row_len, height)?;
        let src = rectangle(data, step, (src_x, src_y), row_len, height)?;

        let step = isize::try_from(step).ok()?;
        // Reads each row before it is overwritten.
        let (first, step) = if src.address(0) > dst.address(0) {
            (0, step)
        } else {
            (height - 1, -step)
        };
        let (from, to) = (src.address(first).cast_const(), dst.address(first));
        // SAFETY: The caller guarantees that both rectangles are in the image.
        unsafe { copy_rows(from, to, step, row_len, height) };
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

/// Copies rows of `len` bytes to another place of the same image. Each one can overlap its copy.
///
/// # Safety
///
/// `height` rows must be readable from `from` and writable from `to`. `len` is a multiple of 4.
unsafe fn copy_rows(from: *const u8, to: *mut u8, step: isize, len: usize, height: usize) {
    /// From this length, the time to call `memmove` does not matter.
    const LONG: usize = 2048;

    // All rows have the same distance.
    let distance = (to as usize).wrapping_sub(from as usize);
    if len >= LONG {
        // SAFETY: Same contract.
        for_each_row((from, to), step, len, height, |from, to, len| unsafe {
            ptr::copy(from, to, len)
        });
    } else if distance >= len {
        // SAFETY: Same contract.
        for_each_row((from, to), step, len, height, |from, to, len| unsafe {
            copy_forward(from, to, len)
        });
    } else {
        // SAFETY: Same contract.
        for_each_row((from, to), step, len, height, |from, to, len| unsafe {
            copy_backward(from, to, len)
        });
    }
}

/// Calls `copy_row` with the addresses of each row, and its length.
///
/// It is not inlined, which leaves more registers for each of the three loops.
#[inline(never)]
fn for_each_row(
    (mut from, mut to): (*const u8, *mut u8),
    step: isize,
    len: usize,
    height: usize,
    copy_row: impl Fn(*const u8, *mut u8, usize),
) {
    for _ in 0..height {
        copy_row(from, to, len);
        (from, to) = (from.wrapping_offset(step), to.wrapping_offset(step));
    }
}

/// Copies a row from its start. Each byte is read before it is replaced, unless `to` is after `from` in the row.
///
/// # Safety
///
/// `from` must be readable and `to` writable for `len` bytes, a multiple of 4.
#[inline]
unsafe fn copy_forward(from: *const u8, to: *mut u8, len: usize) {
    let mut start = 0;
    while len - start >= 128 {
        // SAFETY: There are at least 128 bytes after `start`.
        unsafe { copy_upward::<8>(from.wrapping_add(start), to.wrapping_add(start)) };
        start += 128;
    }
    macro_rules! copy_rest {
        ($($size:literal $copy:expr;)*) => {
            $(if len & $size != 0 {
                // SAFETY: What is left is `len % 128`, and the larger parts of it are done.
                unsafe { $copy(from.wrapping_add(start), to.wrapping_add(start)) };
                start += $size;
            })*
        };
    }
    copy_rest! {
        64 copy_upward::<4>;
        32 copy_upward::<2>;
        16 copy_upward::<1>;
        8 copy_block::<8>;
        4 copy_block::<4>;
    }
    debug_assert_eq!(start, len);
}

/// Copies a row from its end, for when `to` is after `from` in the row.
///
/// # Safety
///
/// Same as [`copy_forward`].
#[inline]
unsafe fn copy_backward(from: *const u8, to: *mut u8, len: usize) {
    let mut end = len;
    while end >= 128 {
        end -= 128;
        // SAFETY: There were at least 128 bytes before `end`.
        unsafe { copy_block::<128>(from.wrapping_add(end), to.wrapping_add(end)) };
    }
    macro_rules! copy_rest {
        ($($size:literal)*) => {
            $(if len & $size != 0 {
                end -= $size;
                // SAFETY: What is left is `len % 128`, and the larger parts of it are done.
                unsafe { copy_block::<$size>(from.wrapping_add(end), to.wrapping_add(end)) };
            })*
        };
    }
    copy_rest!(64 32 16 8 4);
    debug_assert_eq!(end, 0);
}

/// Copies `N` bytes. All are read before any is written, so both places can overlap.
///
/// # Safety
///
/// `from` must be readable and `to` writable for these bytes.
#[inline]
unsafe fn copy_block<const N: usize>(from: *const u8, to: *mut u8) {
    // SAFETY: Same contract. An array of bytes has no alignment.
    let block = unsafe { from.cast::<[u8; N]>().read() };
    // SAFETY: Same as above.
    unsafe { to.cast::<[u8; N]>().write(block) };
}

/// Copies `N` vectors of 16 bytes. All are read before any is written.
///
/// The compiler writes the vectors of a block in descending order. Processors are up to 20% faster in ascending order when
/// the next block comes after this one.
///
/// # Safety
///
/// `from` must be readable and `to` writable for these bytes.
#[cfg(target_arch = "x86_64")]
#[allow(clippy::cast_ptr_alignment)] // The functions for vectors accept any address.
#[inline]
unsafe fn copy_upward<const N: usize>(from: *const u8, to: *mut u8) {
    use core::arch::x86_64::{__m128i, _mm_loadu_si128, _mm_storeu_si128};

    let (from, to) = (from.cast::<__m128i>(), to.cast::<__m128i>());
    // SAFETY: Same contract.
    let vectors: [__m128i; N] = core::array::from_fn(|index| unsafe { _mm_loadu_si128(from.wrapping_add(index)) });
    for (index, vector) in vectors.into_iter().enumerate() {
        // SAFETY: Same contract.
        unsafe { _mm_storeu_si128(to.wrapping_add(index), vector) };
    }
}

/// Copies `N` vectors of 16 bytes. All are read before any is written.
///
/// # Safety
///
/// `from` must be readable and `to` writable for these bytes.
#[cfg(not(target_arch = "x86_64"))]
#[inline]
unsafe fn copy_upward<const N: usize>(from: *const u8, to: *mut u8) {
    // SAFETY: Same contract.
    let vectors = unsafe { from.cast::<[[u8; 16]; N]>().read() };
    // SAFETY: Same contract.
    unsafe { to.cast::<[[u8; 16]; N]>().write(vectors) };
}
