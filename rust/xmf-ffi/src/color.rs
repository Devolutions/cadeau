use core::ffi::c_int;
use core::slice;

use xmf_color::{bgra_to_yuv420, yuv420_to_bgra, Plane, PlaneMut, Size, Yuv420, Yuv420Mut};

use crate::guard;

const SUCCESS: c_int = 0;
const FAILURE: c_int = -1;

/// Converts a BGRA frame to YCbCr 4:2:0, full range BT.709.
///
/// # Safety
///
/// `src` must be null or readable for the whole frame. `dst` must be null or point to three pointers, themselves null or
/// writable for the whole planes, and `dst_step` must be null or point to their three strides. No plane may overlap
/// another one.
#[no_mangle]
pub unsafe extern "C" fn Xpp_RGBToYCbCr420_8u_P3AC4R(
    src: *const u8,
    src_step: u32,
    dst: *const *mut u8,
    dst_step: *const u32,
    width: u32,
    height: u32,
) -> c_int {
    guard(FAILURE, || {
        let (Some(size), Some(chroma)) = (frame_size(width, height), chroma_size(width, height)) else {
            return FAILURE;
        };
        // SAFETY: Same contract.
        let (Some(dst), Some(dst_step)) = (unsafe { read_array(dst) }, unsafe { read_array(dst_step) }) else {
            return FAILURE;
        };
        let bgra_row = size.width.saturating_mul(4);

        // SAFETY: Same contract.
        let Some(src) = (unsafe { plane(src, src_step, bgra_row, size.height) }) else {
            return FAILURE;
        };
        // SAFETY: Same contract.
        let y = unsafe { plane_mut(dst[0], dst_step[0], size) };
        // SAFETY: Same contract.
        let u = unsafe { plane_mut(dst[1], dst_step[1], chroma) };
        // SAFETY: Same contract.
        let v = unsafe { plane_mut(dst[2], dst_step[2], chroma) };
        let (Some(y), Some(u), Some(v)) = (y, u, v) else {
            return FAILURE;
        };

        status(bgra_to_yuv420(src, &mut Yuv420Mut { y, u, v }, size).is_ok())
    })
}

/// Converts a YCbCr 4:2:0 frame, full range BT.709, to BGRA.
///
/// # Safety
///
/// `src` must be null or point to three pointers, themselves null or readable for the whole planes, and `src_step` must
/// be null or point to their three strides. `dst` must be null or writable for the whole frame, without overlapping the
/// planes.
#[no_mangle]
pub unsafe extern "C" fn Xpp_YCbCr420ToRGB_8u_P3AC4R(
    src: *const *const u8,
    src_step: *const u32,
    dst: *mut u8,
    dst_step: u32,
    width: u32,
    height: u32,
) -> c_int {
    guard(FAILURE, || {
        let (Some(size), Some(chroma)) = (frame_size(width, height), chroma_size(width, height)) else {
            return FAILURE;
        };
        // SAFETY: Same contract.
        let (Some(src), Some(src_step)) = (unsafe { read_array(src) }, unsafe { read_array(src_step) }) else {
            return FAILURE;
        };
        let bgra_row = size.width.saturating_mul(4);

        // SAFETY: Same contract.
        let y = unsafe { plane(src[0], src_step[0], size.width, size.height) };
        // SAFETY: Same contract.
        let u = unsafe { plane(src[1], src_step[1], chroma.width, chroma.height) };
        // SAFETY: Same contract.
        let v = unsafe { plane(src[2], src_step[2], chroma.width, chroma.height) };
        let bgra = Size {
            width: bgra_row,
            height: size.height,
        };
        // SAFETY: Same contract.
        let dst = unsafe { plane_mut(dst, dst_step, bgra) };
        let (Some(y), Some(u), Some(v), Some(mut dst)) = (y, u, v, dst) else {
            return FAILURE;
        };

        status(yuv420_to_bgra(Yuv420 { y, u, v }, &mut dst, size).is_ok())
    })
}

fn status(is_ok: bool) -> c_int {
    if is_ok {
        SUCCESS
    } else {
        FAILURE
    }
}

fn frame_size(width: u32, height: u32) -> Option<Size> {
    Some(Size {
        width: usize::try_from(width).ok()?,
        height: usize::try_from(height).ok()?,
    })
}

fn chroma_size(width: u32, height: u32) -> Option<Size> {
    frame_size(width.div_ceil(2), height.div_ceil(2))
}

/// # Safety
///
/// `array` must be null or point to three readable values.
unsafe fn read_array<T: Copy>(array: *const T) -> Option<[T; 3]> {
    if array.is_null() {
        return None;
    }
    // SAFETY: It is not null, and the caller guarantees the rest.
    Some(unsafe { array.cast::<[T; 3]>().read() })
}

/// Returns the size of a plane, up to the end of its last row.
fn plane_len(stride: usize, row: usize, rows: usize) -> Option<usize> {
    let Some(last) = rows.checked_sub(1) else {
        return Some(0);
    };
    let len = stride.checked_mul(last)?.checked_add(row)?;
    (row <= stride && isize::try_from(len).is_ok()).then_some(len)
}

/// # Safety
///
/// `data` must be null or readable for `rows` rows of `row` bytes that are `stride` bytes apart.
unsafe fn plane<'a>(data: *const u8, stride: u32, row: usize, rows: usize) -> Option<Plane<'a>> {
    let stride = usize::try_from(stride).ok()?;
    let len = plane_len(stride, row, rows)?;
    if data.is_null() {
        return None;
    }
    // SAFETY: It is not null, and the caller guarantees the rest.
    let data = unsafe { slice::from_raw_parts(data, len) };
    Some(Plane { data, stride })
}

/// # Safety
///
/// `data` must be null or writable for the rows of `size`, in bytes, that are `stride` bytes apart. Nothing else may use
/// them meanwhile.
unsafe fn plane_mut<'a>(data: *mut u8, stride: u32, size: Size) -> Option<PlaneMut<'a>> {
    let stride = usize::try_from(stride).ok()?;
    let len = plane_len(stride, size.width, size.height)?;
    if data.is_null() {
        return None;
    }
    // SAFETY: It is not null, and the caller guarantees the rest.
    let data = unsafe { slice::from_raw_parts_mut(data, len) };
    Some(PlaneMut { data, stride })
}
