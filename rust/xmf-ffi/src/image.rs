use core::ffi::c_char;
use core::{ptr, slice};
use std::alloc::{alloc, dealloc, Layout};

use xmf_image::{DecodeOptions, EncodeOptions, Image, ImageError, ImageFormat, ImageView};

use crate::{guard, path};

/// Loads a PNG or BMP file, depending on its extension.
///
/// On success, the pixels must be released with [`XmfImage_FreeData`].
///
/// # Safety
///
/// `filename` must be null or a null-terminated string, and the other pointers must be null or writable.
#[no_mangle]
pub unsafe extern "C" fn XmfImage_LoadFile(
    filename: *const c_char,
    data: *mut *mut u8,
    width: *mut u32,
    height: *mut u32,
    step: *mut u32,
) -> bool {
    // SAFETY: Same contract.
    unsafe {
        load(
            filename,
            None,
            Output {
                data,
                width,
                height,
                step,
            },
        )
    }
}

/// Loads a PNG file. See [`XmfImage_LoadFile`].
///
/// # Safety
///
/// Same as [`XmfImage_LoadFile`].
#[no_mangle]
pub unsafe extern "C" fn XmfPng_LoadFile(
    filename: *const c_char,
    data: *mut *mut u8,
    width: *mut u32,
    height: *mut u32,
    step: *mut u32,
) -> bool {
    // SAFETY: Same contract.
    unsafe {
        load(
            filename,
            Some(ImageFormat::Png),
            Output {
                data,
                width,
                height,
                step,
            },
        )
    }
}

/// Loads a BMP file. See [`XmfImage_LoadFile`].
///
/// # Safety
///
/// Same as [`XmfImage_LoadFile`].
#[no_mangle]
pub unsafe extern "C" fn XmfBmp_LoadFile(
    filename: *const c_char,
    data: *mut *mut u8,
    width: *mut u32,
    height: *mut u32,
    step: *mut u32,
) -> bool {
    // SAFETY: Same contract.
    unsafe {
        load(
            filename,
            Some(ImageFormat::Bmp),
            Output {
                data,
                width,
                height,
                step,
            },
        )
    }
}

/// Saves BGRA pixels to a PNG or BMP file, depending on its extension.
///
/// # Safety
///
/// `filename` must be null or a null-terminated string. `data` must be null or readable for `height` rows of
/// `width * 4` bytes that are `step` bytes apart.
#[no_mangle]
pub unsafe extern "C" fn XmfImage_SaveFile(
    filename: *const c_char,
    data: *const u8,
    width: u32,
    height: u32,
    step: u32,
) -> bool {
    // SAFETY: Same contract.
    unsafe { save(filename, None, data, (width, height, step)) }
}

/// Saves BGRA pixels to a PNG file. See [`XmfImage_SaveFile`]. A `step` of 0 means `width * 4`.
///
/// # Safety
///
/// Same as [`XmfImage_SaveFile`].
#[no_mangle]
pub unsafe extern "C" fn XmfPng_SaveFile(
    filename: *const c_char,
    data: *const u8,
    width: u32,
    height: u32,
    step: u32,
) -> bool {
    // SAFETY: Same contract.
    unsafe { save(filename, Some(ImageFormat::Png), data, (width, height, step)) }
}

/// Saves BGRA pixels to a BMP file. See [`XmfImage_SaveFile`].
///
/// # Safety
///
/// Same as [`XmfImage_SaveFile`].
#[no_mangle]
pub unsafe extern "C" fn XmfBmp_SaveFile(
    filename: *const c_char,
    data: *const u8,
    width: u32,
    height: u32,
    step: u32,
) -> bool {
    // SAFETY: Same contract.
    unsafe { save(filename, Some(ImageFormat::Bmp), data, (width, height, step)) }
}

/// Releases the pixels of a loaded image.
///
/// # Safety
///
/// `data` must be null or come from one of the functions that load an image, and must not be used again.
#[no_mangle]
pub unsafe extern "C" fn XmfImage_FreeData(data: *mut u8) {
    guard((), || {
        // SAFETY: Same contract.
        unsafe { free_pixels(data) }
    });
}

struct Output {
    data: *mut *mut u8,
    width: *mut u32,
    height: *mut u32,
    step: *mut u32,
}

/// # Safety
///
/// Same as [`XmfImage_LoadFile`].
unsafe fn load(filename: *const c_char, format: Option<ImageFormat>, output: Output) -> bool {
    guard(false, || {
        // SAFETY: Same contract.
        let Some(path) = (unsafe { path::from_utf8(filename) }) else {
            return false;
        };
        let Output {
            data,
            width,
            height,
            step,
        } = output;
        if data.is_null() || width.is_null() || height.is_null() || step.is_null() {
            return false;
        }

        let image = match format {
            Some(format) => Image::load_file_with(path, format, &DecodeOptions::default()),
            None => Image::load_file(path),
        };
        let Ok(image) = image else {
            return false;
        };
        let Some(pixels) = copy_pixels(image.data()) else {
            return false;
        };

        // SAFETY: The pointer is not null, so the caller guarantees that it is writable.
        unsafe { data.write(pixels) };
        // SAFETY: Same as above.
        unsafe { width.write(image.width()) };
        // SAFETY: Same as above.
        unsafe { height.write(image.height()) };
        // SAFETY: Same as above.
        unsafe { step.write(image.step()) };
        true
    })
}

/// # Safety
///
/// Same as [`XmfImage_SaveFile`].
unsafe fn save(
    filename: *const c_char,
    format: Option<ImageFormat>,
    data: *const u8,
    (width, height, step): (u32, u32, u32),
) -> bool {
    guard(false, || {
        // SAFETY: Same contract.
        let Some(path) = (unsafe { path::from_utf8(filename) }) else {
            return false;
        };
        if data.is_null() {
            return false;
        }

        let result = format
            .map_or_else(|| ImageFormat::from_path(&path), Ok)
            .and_then(|format| {
                // libpng had this rule, which the BMP code never followed.
                let step = match (format, step) {
                    (ImageFormat::Png, 0) => width.checked_mul(4).ok_or(ImageError::LimitExceeded)?,
                    _ => step,
                };
                let len = ImageView::required_len(width, height, step)?;
                if isize::try_from(len).is_err() {
                    return Err(ImageError::LimitExceeded);
                }
                // SAFETY: `data` is not null, and the caller guarantees that all the rows are readable.
                let pixels = unsafe { slice::from_raw_parts(data, len) };
                ImageView::new(pixels, width, height, step)?.save_file_with(&path, format, &EncodeOptions::default())
            });
        result.is_ok()
    })
}

/// Size of the header that stores the size of the allocation, since `XmfImage_FreeData` does not get it. It is also the
/// alignment of the pixels, the same as for `malloc`.
const HEADER_LEN: usize = 16;

fn layout(len: usize) -> Option<Layout> {
    Layout::from_size_align(len.checked_add(HEADER_LEN)?, HEADER_LEN).ok()
}

/// Copies the pixels to a new allocation, which [`free_pixels`] releases.
fn copy_pixels(pixels: &[u8]) -> Option<*mut u8> {
    let layout = layout(pixels.len())?;
    // SAFETY: The size is never zero.
    let allocation = unsafe { alloc(layout) };
    if allocation.is_null() {
        return None;
    }
    #[allow(clippy::cast_ptr_alignment)] // The alignment is `HEADER_LEN`.
    // SAFETY: The allocation starts with a header that is large enough for a `usize`, and aligned enough.
    unsafe {
        allocation.cast::<usize>().write(pixels.len());
    };
    // SAFETY: The allocation is larger than its header.
    let data = unsafe { allocation.add(HEADER_LEN) };
    // SAFETY: The allocation has room for the pixels after its header, and is not part of `pixels`.
    unsafe { ptr::copy_nonoverlapping(pixels.as_ptr(), data, pixels.len()) };
    Some(data)
}

/// # Safety
///
/// `data` must be null or come from [`copy_pixels`], and must not be used again.
unsafe fn free_pixels(data: *mut u8) {
    if data.is_null() {
        return;
    }
    // SAFETY: `copy_pixels` returns a pointer that is `HEADER_LEN` after the start of the allocation.
    let allocation = unsafe { data.sub(HEADER_LEN) };
    #[allow(clippy::cast_ptr_alignment)] // The alignment is `HEADER_LEN`.
    // SAFETY: `copy_pixels` wrote the length there.
    let len = unsafe { allocation.cast::<usize>().read() };
    if let Some(layout) = layout(len) {
        // SAFETY: The allocation was made with this layout.
        unsafe { dealloc(allocation, layout) };
    }
}
