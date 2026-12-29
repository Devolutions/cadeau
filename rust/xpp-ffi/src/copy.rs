#![allow(clippy::inline_always)] // The callers have the instructions for the vectors, and a call would do without them.

use core::ops::Range;
use core::ptr;

use wide::u8x16;
use xmf_xpp::Size;
use xpp_ffi_rows::{image_size, is_empty, status, Rows, XppStatus, BYTES_PER_PIXEL};

use crate::large::{are_separate, for_all_rows, Limits};
use crate::simd;
use crate::uncached::{Writer, Writes};
#[cfg(target_arch = "x86_64")]
use crate::vectors::Bytes32;
use crate::vectors::{Instructions, Vector};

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
            || are_separate(&[src.span(height)], &[dst.span(height)]),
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
    /// Between these sizes, `memmove` for the whole image is slower than one row at a time.
    const SEPARATE: Range<usize> = 2_000_000..100_000_000;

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
        let (mut from, mut to) = (src.address(first).cast_const(), dst.address(first));
        let (mut row_len, mut height) = (row_len, height);
        let len = row_len.saturating_mul(height);
        if step.unsigned_abs() == row_len && !SEPARATE.contains(&len) {
            // The rows follow each other in memory, so they are copied as a single one.
            if step < 0 {
                (from, to) = (src.address(0).cast_const(), dst.address(0));
            }
            (row_len, height) = (len, 1);
        }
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
/// `height` rows must be readable from `from` and writable from `to`. `len` is at least 4.
unsafe fn copy_rows(from: *const u8, to: *mut u8, step: isize, len: usize, height: usize) {
    match Instructions::detect() {
        // SAFETY: Same contract.
        Instructions::Common => unsafe { copy_rows_common(from, to, step, len, height) },
        #[cfg(target_arch = "x86_64")]
        // SAFETY: Same contract, and the processor has these instructions.
        Instructions::Avx2(_) => unsafe { copy_rows_avx2(from, to, step, len, height) },
    }
}

/// # Safety
///
/// Same as [`copy_rows`].
#[inline(never)]
unsafe fn copy_rows_common(from: *const u8, to: *mut u8, step: isize, len: usize, height: usize) {
    // SAFETY: Same contract.
    unsafe { copy_rows_with::<u8x16, 8>(from, to, step, len, height) }
}

/// Does the same with vectors of 32 bytes.
///
/// # Safety
///
/// Same as [`copy_rows`], and the processor must have AVX2.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn copy_rows_avx2(from: *const u8, to: *mut u8, step: isize, len: usize, height: usize) {
    // SAFETY: Same contract.
    unsafe { copy_rows_with::<Bytes32, 4>(from, to, step, len, height) }
}

/// Does the same as [`copy_rows`], with blocks of `N` vectors. It becomes a part of its caller, which has the instructions.
///
/// # Safety
///
/// Same as [`copy_rows`], and the processor must have the instructions of `V`.
#[inline(always)]
unsafe fn copy_rows_with<V: Vector, const N: usize>(
    mut from: *const u8,
    mut to: *mut u8,
    step: isize,
    len: usize,
    height: usize,
) {
    /// From this length, the time to call `memmove` does not matter.
    const LONG: usize = 2048;
    /// When a row overlaps its copy, `memmove` is only faster than `copy_backward` for areas of these sizes.
    const MEDIUM: Range<usize> = 4_000_000..32_000_000;

    // All rows have the same distance.
    let distance = (to as usize).wrapping_sub(from as usize);
    // There is a loop for each kind, which leaves more registers for each one.
    macro_rules! for_each_row {
        ($copy:expr) => {
            for _ in 0..height {
                // SAFETY: Same contract.
                unsafe { $copy(from, to, len) };
                (from, to) = (from.wrapping_offset(step), to.wrapping_offset(step));
            }
        };
    }
    if len < V::LEN {
        for_each_row!(copy_short)
    } else if len <= 2 * V::LEN {
        for_each_row!(copy_two_vectors::<V>)
    } else if len >= LONG && (distance >= len || MEDIUM.contains(&len.saturating_mul(height))) {
        for_each_row!(ptr::copy)
    } else if distance < len {
        if len >= ALIGNED_FROM {
            for_each_row!(copy_backward::<V, N, true>)
        } else {
            for_each_row!(copy_backward::<V, N, false>)
        }
    } else if len >= ALIGNED_FROM {
        for_each_row!(copy_aligned::<V, N>)
    } else {
        for_each_row!(copy_forward::<V, N>)
    }
}

/// Copies less than a vector.
///
/// # Safety
///
/// `from` must be readable and `to` writable for `len` bytes, from 4 to 32.
#[inline(always)]
unsafe fn copy_short(from: *const u8, to: *mut u8, len: usize) {
    if len >= 16 {
        // SAFETY: There are at least 16 bytes.
        unsafe { copy_both_ends::<16>(from, to, len) }
    } else if len >= 8 {
        // SAFETY: There are at least 8 bytes.
        unsafe { copy_both_ends::<8>(from, to, len) }
    } else {
        // SAFETY: Same contract.
        unsafe { copy_both_ends::<4>(from, to, len) }
    }
}

/// Copies the first and the last `N` bytes, which can have some in common. All are read before any is written.
///
/// # Safety
///
/// `from` must be readable and `to` writable for `len` bytes, at least `N`.
#[inline(always)]
unsafe fn copy_both_ends<const N: usize>(from: *const u8, to: *mut u8, len: usize) {
    let last = len - N;
    // SAFETY: Same contract. An array of bytes has no alignment.
    let start = unsafe { from.cast::<[u8; N]>().read() };
    // SAFETY: Same as above.
    let end = unsafe { from.wrapping_add(last).cast::<[u8; N]>().read() };
    // SAFETY: Same as above.
    unsafe { to.cast::<[u8; N]>().write(start) };
    // SAFETY: Same as above.
    unsafe { to.wrapping_add(last).cast::<[u8; N]>().write(end) };
}

/// Copies the first and the last vector, which can have some bytes in common. Both are read before one is written.
///
/// # Safety
///
/// `from` must be readable and `to` writable for `len` bytes, at least a vector. The processor must have the instructions.
#[inline(always)]
unsafe fn copy_two_vectors<V: Vector>(from: *const u8, to: *mut u8, len: usize) {
    let last = len - V::LEN;
    // SAFETY: There is at least a vector.
    let start = unsafe { V::load(from) };
    // SAFETY: Same as above.
    let end = unsafe { V::load(from.wrapping_add(last)) };
    // SAFETY: Same as above.
    unsafe { start.store(to) };
    // SAFETY: Same as above.
    unsafe { end.store(to.wrapping_add(last)) };
}

/// Does the same as [`copy_forward`], for at least [`ALIGNED_FROM`] bytes.
///
/// # Safety
///
/// Same as [`copy_forward`].
#[inline(always)]
unsafe fn copy_aligned<V: Vector, const N: usize>(from: *const u8, to: *mut u8, len: usize) {
    let last = len - V::LEN;
    // SAFETY: There is at least a vector.
    let head = unsafe { V::load(from) };
    // SAFETY: Same as above.
    let tail = unsafe { V::load(from.wrapping_add(last)) };
    let mut start = (to as usize).wrapping_neg() % V::LEN;
    while len - start >= N * V::LEN {
        // SAFETY: There are as many bytes after `start`.
        unsafe { copy_vectors::<V, N>(from.wrapping_add(start), to.wrapping_add(start)) };
        start += N * V::LEN;
    }
    while start < last {
        // SAFETY: There is a vector after `start`.
        unsafe { copy_vectors::<V, 1>(from.wrapping_add(start), to.wrapping_add(start)) };
        start += V::LEN;
    }
    // SAFETY: Same as above.
    unsafe { head.store(to) };
    // SAFETY: Same as above.
    unsafe { tail.store(to.wrapping_add(last)) };
}

/// Copies a row from its start. Each byte is read before it is replaced, unless `to` is after `from` in the row.
///
/// # Safety
///
/// `from` must be readable and `to` writable for `len` bytes, at least a vector. The processor must have the instructions.
#[inline(always)]
unsafe fn copy_forward<V: Vector, const N: usize>(from: *const u8, to: *mut u8, len: usize) {
    let mut start = 0;
    while len - start >= N * V::LEN {
        // SAFETY: There are as many bytes after `start`.
        unsafe { copy_vectors::<V, N>(from.wrapping_add(start), to.wrapping_add(start)) };
        start += N * V::LEN;
    }
    while len - start >= V::LEN {
        // SAFETY: There is a vector after `start`.
        unsafe { copy_vectors::<V, 1>(from.wrapping_add(start), to.wrapping_add(start)) };
        start += V::LEN;
    }
    if start < len {
        // SAFETY: The rest is a multiple of 4 bytes, less than a vector.
        unsafe { copy_short(from.wrapping_add(start), to.wrapping_add(start), len - start) };
    }
}

/// Copies a row from its end, for when `to` is after `from` in the row.
///
/// `IS_ALIGNED` is for at least [`ALIGNED_FROM`] bytes.
///
/// # Safety
///
/// Same as [`copy_forward`].
#[inline(always)]
unsafe fn copy_backward<V: Vector, const N: usize, const IS_ALIGNED: bool>(from: *const u8, to: *mut u8, len: usize) {
    let last = len - V::LEN;
    // SAFETY: There is at least a vector.
    let head = unsafe { V::load(from) };
    let mut end = len;
    if IS_ALIGNED {
        end -= (to as usize).wrapping_add(len) % V::LEN;
        // SAFETY: Same as above.
        let tail = unsafe { V::load(from.wrapping_add(last)) };
        let block = end - V::LEN;
        // The tail replaces a part of the next vector to copy, so this one is read before.
        // SAFETY: There are more than two vectors.
        let next = unsafe { V::load(from.wrapping_add(block)) };
        // SAFETY: Same as above.
        unsafe { tail.store(to.wrapping_add(last)) };
        // SAFETY: Same as above.
        unsafe { next.store(to.wrapping_add(block)) };
        end = block;
    }
    while end >= N * V::LEN {
        end -= N * V::LEN;
        // SAFETY: There were as many bytes before `end`.
        unsafe { copy_vectors::<V, N>(from.wrapping_add(end), to.wrapping_add(end)) };
    }
    while end > V::LEN {
        end -= V::LEN;
        // SAFETY: There was more than a vector before `end`.
        unsafe { copy_vectors::<V, 1>(from.wrapping_add(end), to.wrapping_add(end)) };
    }
    // SAFETY: Same as the load.
    unsafe { head.store(to) };
}

/// From this length, rows are copied to addresses that are a multiple of the size of a vector. Otherwise half of the vectors of 32
/// bytes can be in two cache lines, and then writing them takes twice as long.
const ALIGNED_FROM: usize = 192;

/// Copies `N` vectors. All are read before any is written.
///
/// They are written in ascending order. When the next block comes after this one, processors are faster than in the other
/// order, which the compiler uses for a single larger value.
///
/// # Safety
///
/// `from` must be readable and `to` writable for these bytes. The processor must have the instructions.
#[inline(always)]
unsafe fn copy_vectors<V: Vector, const N: usize>(from: *const u8, to: *mut u8) {
    // SAFETY: Same contract.
    let mut vectors = [unsafe { V::zero() }; N];
    let mut index = 0;
    while index < N {
        // SAFETY: Same contract.
        vectors[index] = unsafe { V::load(from.wrapping_add(index * V::LEN)) };
        index += 1;
    }
    index = 0;
    while index < N {
        // SAFETY: Same contract.
        unsafe { vectors[index].store(to.wrapping_add(index * V::LEN)) };
        index += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Moves rows by any distance, with all the kinds of vectors, and checks all the memory.
    #[test]
    fn rows_can_overlap_their_copy() {
        const MIDDLE: usize = 700;
        const HEIGHT: usize = 3;

        type CopyRows = unsafe fn(*const u8, *mut u8, isize, usize, usize);
        let functions: [CopyRows; 2] = [copy_rows, copy_rows_common];
        let lens = (4..=300).step_by(4).chain([508, 512, 516, 2044, 2048, 2052]);
        for (len, copy) in lens.flat_map(|len| functions.map(|copy| (len, copy))) {
            let step = len + 1;
            let source: Vec<u8> = (0..2 * MIDDLE + HEIGHT * step)
                .map(|index| u8::try_from(index * 7 % 251).expect("below 256"))
                .collect();
            let distances = [1, 4, 8, 12, 16, 28, 32, 36, 64, 100, 124, 128, 132, 256, 400, 640];
            for to in distances
                .iter()
                .flat_map(|distance| [MIDDLE + distance, MIDDLE - distance])
                .chain([MIDDLE])
            {
                // Each row must be read before another one replaces it.
                let rows: Vec<_> = if to < MIDDLE {
                    (0..HEIGHT).collect()
                } else {
                    (0..HEIGHT).rev().collect()
                };
                let mut expected = source.clone();
                for y in &rows {
                    expected.copy_within(MIDDLE + y * step..MIDDLE + y * step + len, to + y * step);
                }

                let mut memory = source.clone();
                let start = memory.as_mut_ptr();
                let first = rows[0] * step;
                let signed_step = isize::try_from(step).expect("small");
                let signed_step = if to < MIDDLE { signed_step } else { -signed_step };
                let (from, to_row) = (start.wrapping_add(MIDDLE + first), start.wrapping_add(to + first));
                // SAFETY: All the rows are inside of the memory.
                unsafe { copy(from, to_row, signed_step, len, HEIGHT) };
                assert!(memory == expected, "{len} bytes from {MIDDLE} to {to}");
            }
        }
    }
}
