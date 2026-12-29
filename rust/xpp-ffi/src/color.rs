use core::ptr;

use xmf_xpp::{rows, Plane, PlaneError, PlaneMut, Size};
use xpp_ffi_rows::{bgra_len, image_size, is_empty, one_row, read_planes, signed, status, Rows, XppStatus};

use crate::large::{for_all_rows, Limits};
use crate::uncached::Writer;
use crate::Xpp_SimdInit;

/// Multiplies B, G and R by the alpha of each pixel.
///
/// # Safety
///
/// `src` and `dst` must be null, or point to images of this size that are readable and writable. They can be the same image.
#[no_mangle]
pub unsafe extern "C" fn Xpp_MultiplyAlpha(
    src: *const u8,
    src_step: u32,
    dst: *mut u8,
    dst_step: u32,
    width: u32,
    height: u32,
) -> XppStatus {
    let (to, in_place) = (xmf_xpp::multiply_alpha, xmf_xpp::multiply_alpha_in_place);
    // SAFETY: Same contract.
    status(|| unsafe { convert_alpha((src, src_step), (dst, dst_step), (width, height), to, in_place) })
}

/// Divides B, G and R by the alpha of each pixel. They become 0 where the alpha is 0.
///
/// # Safety
///
/// `src` and `dst` must be null, or point to images of this size that are readable and writable. They can be the same image.
#[no_mangle]
pub unsafe extern "C" fn Xpp_UnmultiplyAlpha(
    src: *const u8,
    src_step: u32,
    dst: *mut u8,
    dst_step: u32,
    width: u32,
    height: u32,
) -> XppStatus {
    let (to, in_place) = (xmf_xpp::unmultiply_alpha, xmf_xpp::unmultiply_alpha_in_place);
    // SAFETY: Same contract.
    status(|| unsafe { convert_alpha((src, src_step), (dst, dst_step), (width, height), to, in_place) })
}

/// Converts BGRA to lossless A710, in the order Y, U and V.
///
/// # Safety
///
/// `src` must be null or point to a readable image of this size. `dst` must be null or point to three pointers, themselves
/// null or pointing to writable planes of this size, and `dst_step` must be null or point to their three steps. No row of the
/// planes may overlap the image.
#[no_mangle]
pub unsafe extern "C" fn Xpp_RGBToA710_16s_P3AC4R(
    src: *const u8,
    src_step: u32,
    dst: *const *mut i16,
    dst_step: *const u32,
    width: u32,
    height: u32,
) -> XppStatus {
    // SAFETY: Same contract.
    status(|| unsafe {
        split(
            (src, src_step),
            (dst, dst_step),
            (width, height),
            Limits::NONE,
            xmf_xpp::bgra_to_a710,
        )
    })
}

/// Converts A710, in the order Y, U and V, to BGRA with an alpha of 255.
///
/// # Safety
///
/// `src` must be null or point to three pointers, themselves null or pointing to readable planes of this size, and `src_step`
/// must be null or point to their three steps. `dst` must be null or point to a writable image of this size, which does not
/// overlap the planes.
#[no_mangle]
pub unsafe extern "C" fn Xpp_A710ToRGB_16s_P3AC4R(
    src: *const *const i16,
    src_step: *const u32,
    dst: *mut u8,
    dst_step: u32,
    width: u32,
    height: u32,
) -> XppStatus {
    // SAFETY: Same contract.
    status(|| unsafe {
        join(
            (src, src_step),
            (dst, dst_step),
            (width, height),
            Limits::NONE,
            xmf_xpp::a710_to_bgra,
        )
    })
}

/// Converts 16-bit YCoCg-R to BGRA with an alpha of 255. Colors that are out of range are clamped.
///
/// # Safety
///
/// Same as [`Xpp_A710ToRGB_16s_P3AC4R`].
#[no_mangle]
pub unsafe extern "C" fn Xpp_YCoCgRToRGB_16s_P3AC4R(
    src: *const *const i16,
    src_step: *const u32,
    dst: *mut u8,
    dst_step: u32,
    width: u32,
    height: u32,
) -> XppStatus {
    Xpp_SimdInit();
    // SAFETY: Same contract.
    status(|| unsafe {
        join(
            (src, src_step),
            (dst, dst_step),
            (width, height),
            Limits::THREADS_AND_UNCACHED,
            xmf_xpp::ycocg_to_bgra,
        )
    })
}

/// Converts BGRA to 16-bit YCoCg-R.
///
/// # Safety
///
/// Same as [`Xpp_RGBToA710_16s_P3AC4R`].
#[no_mangle]
pub unsafe extern "C" fn Xpp_RGBToYCoCgR_16s_P3AC4R(
    src: *const u8,
    src_step: u32,
    dst: *const *mut i16,
    dst_step: *const u32,
    width: u32,
    height: u32,
) -> XppStatus {
    Xpp_SimdInit();
    // SAFETY: Same contract.
    status(|| unsafe {
        split(
            (src, src_step),
            (dst, dst_step),
            (width, height),
            Limits::THREADS_AND_UNCACHED,
            xmf_xpp::bgra_to_ycocg,
        )
    })
}

/// Converts 8-bit YCoCg 4:2:0 to BGRA with an alpha of 255. Co and Cg have half the size, rounded down.
///
/// The last column of an odd width and the last row of an odd height are not written.
///
/// # Safety
///
/// Same as [`Xpp_A710ToRGB_16s_P3AC4R`], with the size of these planes.
#[no_mangle]
pub unsafe extern "C" fn Xpp_YCoCgR420ToRGB_8u_P3AC4R(
    src: *const *const u8,
    src_step: *const u32,
    dst: *mut u8,
    dst_step: u32,
    width: u32,
    height: u32,
) -> XppStatus {
    Xpp_SimdInit();
    status(|| {
        let size = image_size(width & !1, height & !1)?;
        if is_empty(size) {
            return Some(());
        }
        let chroma = half(size);
        // SAFETY: Same contract.
        let [luma, co, cg] = unsafe { read_planes(src, src_step, [size, chroma, chroma]) }?;
        let bgra = Rows::new(dst, signed(dst_step), bgra_len(size)?, size.height)?;

        let inputs = [luma.span(size.height), co.span(chroma.height), cg.span(chroma.height)];
        let outputs = [bgra.span(size.height)];
        for_all_rows(size, Limits::THREADS_AND_UNCACHED, &inputs, &outputs, |part, writes| {
            let mut writer = Writer::new([bgra], writes);
            for y in part {
                let pixels = [(luma, y), (co, y / 2), (cg, y / 2)];
                // SAFETY: The caller guarantees that the rows are readable.
                let [luma, co, cg] = pixels.map(|(plane, y)| unsafe { plane.row(y) });
                let convert_row = |[bgra]: [&mut [u8]; 1]| rows::ycocg420_to_bgra_row(luma, co, cg, bgra);
                // SAFETY: The caller guarantees that the row is writable, and overlaps no input. Only this part has it.
                unsafe { writer.write(y, convert_row) }.ok()?;
            }
            Some(())
        })
    })
}

/// Converts BGRA to 8-bit YCoCg 4:2:0. Co and Cg have half the size, rounded down.
///
/// # Safety
///
/// Same as [`Xpp_RGBToA710_16s_P3AC4R`], with the size of these planes.
#[no_mangle]
pub unsafe extern "C" fn Xpp_RGBToYCoCgR420_8u_P3AC4R(
    src: *const u8,
    src_step: u32,
    dst: *const *mut u8,
    dst_step: *const u32,
    width: u32,
    height: u32,
) -> XppStatus {
    Xpp_SimdInit();
    status(|| {
        let size = image_size(width, height)?;
        if is_empty(size) {
            return Some(());
        }
        let chroma = half(size);
        let bgra = Rows::new_const(src, signed(src_step), bgra_len(size)?, size.height)?;
        // SAFETY: Same contract.
        let [luma, co, cg] = unsafe { read_planes(dst, dst_step, [size, chroma, chroma]) }?;

        let inputs = [bgra.span(size.height)];
        let outputs = [luma.span(size.height), co.span(chroma.height), cg.span(chroma.height)];
        // The planes are so small that uncached writes gain nothing.
        for_all_rows(size, Limits::THREADS, &inputs, &outputs, |part, _| {
            for y in part {
                // SAFETY: The caller guarantees that the row is readable.
                let row = unsafe { bgra.row(y) };
                // SAFETY: The caller guarantees that the row is writable, and does not overlap the image. Only this part has it.
                rows::bgra_to_luma(row, unsafe { luma.row_mut(y) }).ok()?;
                if y % 2 == 1 {
                    // SAFETY: Same as the other row of the image.
                    let top = unsafe { bgra.row(y - 1) };
                    let convert_row = |[co, cg]: [&mut [u8]; 2]| rows::bgra_to_chroma(top, row, co, cg);
                    // SAFETY: Same as the row of Y. The part starts with an even row, so it has both rows of the pair.
                    unsafe { Rows::write_rows([co, cg], y / 2, convert_row) }.ok()?;
                }
            }
            Some(())
        })
    })
}

type Convert = fn(Plane<'_, u8>, &mut PlaneMut<'_, u8>, Size) -> Result<(), PlaneError>;
type ConvertInPlace = fn(&mut PlaneMut<'_, u8>, Size) -> Result<(), PlaneError>;
type Split = fn(Plane<'_, u8>, &mut [PlaneMut<'_, i16>; 3], Size) -> Result<(), PlaneError>;
type Join = fn([Plane<'_, i16>; 3], &mut PlaneMut<'_, u8>, Size) -> Result<(), PlaneError>;

/// # Safety
///
/// Same as [`Xpp_MultiplyAlpha`].
unsafe fn convert_alpha(
    (src, src_step): (*const u8, u32),
    (dst, dst_step): (*mut u8, u32),
    (width, height): (u32, u32),
    convert: Convert,
    convert_in_place: ConvertInPlace,
) -> Option<()> {
    let size = image_size(width, height)?;
    if is_empty(size) {
        return Some(());
    }
    let row_len = bgra_len(size)?;
    let src = Rows::new_const(src, signed(src_step), row_len, size.height)?;
    let dst = Rows::new(dst, signed(dst_step), row_len, size.height)?;

    for y in 0..size.height {
        let (from, to) = (src.address(y), dst.address(y));
        if from.wrapping_add(row_len) <= to || to.wrapping_add(row_len) <= from {
            // SAFETY: The caller guarantees that the row is readable.
            let from = unsafe { src.row(y) };
            // SAFETY: The caller guarantees that the row is writable, and it does not overlap the other one.
            let to = unsafe { dst.row_mut(y) };
            convert(Plane::new(from, 0), &mut PlaneMut::new(to, 0), one_row(size)).ok()?;
        } else {
            // Same image, or one that is moved by a few pixels.
            // SAFETY: The caller guarantees that both rows are valid. They can overlap.
            unsafe { ptr::copy(from.cast_const(), to, row_len) };
            // SAFETY: The caller guarantees that the row is writable.
            let to = unsafe { dst.row_mut(y) };
            convert_in_place(&mut PlaneMut::new(to, 0), one_row(size)).ok()?;
        }
    }
    Some(())
}

/// Converts BGRA to three planes of the same size.
///
/// # Safety
///
/// Same as [`Xpp_RGBToA710_16s_P3AC4R`].
unsafe fn split(
    (src, src_step): (*const u8, u32),
    (dst, dst_step): (*const *mut i16, *const u32),
    (width, height): (u32, u32),
    limits: Limits,
    convert: Split,
) -> Option<()> {
    let size = image_size(width, height)?;
    if is_empty(size) {
        return Some(());
    }
    let bgra = Rows::new_const(src, signed(src_step), bgra_len(size)?, size.height)?;
    // SAFETY: Same contract.
    let planes = unsafe { read_planes(dst, dst_step, [size; 3]) }?;

    let inputs = [bgra.span(size.height)];
    let outputs = planes.map(|plane| plane.span(size.height));
    for_all_rows(size, limits, &inputs, &outputs, |part, writes| {
        let mut writer = Writer::new(planes, writes);
        for y in part {
            // SAFETY: The caller guarantees that the row is readable.
            let bgra = Plane::new(unsafe { bgra.row(y) }, 0);
            let convert_row = |planes: [&mut [i16]; 3]| {
                let mut planes = planes.map(|plane| PlaneMut::new(plane, 0));
                convert(bgra, &mut planes, one_row(size))
            };
            // SAFETY: The caller guarantees that the rows are writable, and do not overlap the image. Only this part has them.
            unsafe { writer.write(y, convert_row) }.ok()?;
        }
        Some(())
    })
}

/// Converts three planes of the same size to BGRA.
///
/// # Safety
///
/// Same as [`Xpp_A710ToRGB_16s_P3AC4R`].
unsafe fn join(
    (src, src_step): (*const *const i16, *const u32),
    (dst, dst_step): (*mut u8, u32),
    (width, height): (u32, u32),
    limits: Limits,
    convert: Join,
) -> Option<()> {
    let size = image_size(width, height)?;
    if is_empty(size) {
        return Some(());
    }
    // SAFETY: Same contract.
    let planes = unsafe { read_planes(src, src_step, [size; 3]) }?;
    let bgra = Rows::new(dst, signed(dst_step), bgra_len(size)?, size.height)?;

    let inputs = planes.map(|plane| plane.span(size.height));
    let outputs = [bgra.span(size.height)];
    for_all_rows(size, limits, &inputs, &outputs, |part, writes| {
        let mut writer = Writer::new([bgra], writes);
        for y in part {
            // SAFETY: The caller guarantees that the rows are readable.
            let planes = planes.map(|plane| Plane::new(unsafe { plane.row(y) }, 0));
            let convert_row = |[bgra]: [&mut [u8]; 1]| convert(planes, &mut PlaneMut::new(bgra, 0), one_row(size));
            // SAFETY: The caller guarantees that the row is writable, and overlaps no input. Only this part has it.
            unsafe { writer.write(y, convert_row) }.ok()?;
        }
        Some(())
    })
}

fn half(size: Size) -> Size {
    Size {
        width: size.width / 2,
        height: size.height / 2,
    }
}
