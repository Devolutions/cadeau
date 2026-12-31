use core::ffi::c_char;
use core::ptr::NonNull;
use core::{mem, slice};
use std::alloc::{alloc_zeroed, dealloc, Layout};

use xmf_image::{
    AvifQuality, DecodeOptions, EncodeOptions, Image, ImageError, ImageFormat, ImageView, JpegQuality, LosslessLevel,
    LossyQuality, PixelBuffer, WebPCompression,
};

use crate::{guard, path};

/// Loads a PNG, BMP or WebP file, depending on its extension.
///
/// On success, the pixels must be released with [`XmfImage_FreeData`]. `step` can be null, since it is `width * 4`.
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

/// Loads a WebP file. See [`XmfImage_LoadFile`].
///
/// # Safety
///
/// Same as [`XmfImage_LoadFile`].
#[no_mangle]
pub unsafe extern "C" fn XmfWebP_LoadFile(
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
            Some(ImageFormat::WebP),
            Output {
                data,
                width,
                height,
                step,
            },
        )
    }
}

/// Loads a JPEG file. See [`XmfImage_LoadFile`].
///
/// # Safety
///
/// Same as [`XmfImage_LoadFile`].
#[no_mangle]
pub unsafe extern "C" fn XmfJpeg_LoadFile(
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
            Some(ImageFormat::Jpeg),
            Output {
                data,
                width,
                height,
                step,
            },
        )
    }
}

/// Loads an AVIF file. See [`XmfImage_LoadFile`]. It is an error in a build without AV1.
///
/// # Safety
///
/// Same as [`XmfImage_LoadFile`].
#[no_mangle]
pub unsafe extern "C" fn XmfAvif_LoadFile(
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
            Some(ImageFormat::Avif),
            Output {
                data,
                width,
                height,
                step,
            },
        )
    }
}

/// Saves BGRA pixels to a PNG, BMP, WebP, JPEG or AVIF file, depending on its extension.
///
/// No pixel changes, except in JPEG and AVIF files, which have the quality 90. JPEG has no transparency.
///
/// # Safety
///
/// `filename` must be null or a null-terminated string. `data` must be null or readable for `height` rows of
/// `width * 4` bytes that are `step` bytes apart, including the bytes between the rows.
#[no_mangle]
pub unsafe extern "C" fn XmfImage_SaveFile(
    filename: *const c_char,
    data: *const u8,
    width: u32,
    height: u32,
    step: u32,
) -> bool {
    // SAFETY: Same contract.
    unsafe { save(filename, None, data, (width, height, step), &EncodeOptions::default()) }
}

/// Saves BGRA pixels to a PNG file. See [`XmfImage_SaveFile`]. A `step` of 0 means `width * 4`.
///
/// As in libpng, a negative step converted to `u32` means that `data` starts with the last row.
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
    unsafe {
        save(
            filename,
            Some(ImageFormat::Png),
            data,
            (width, height, step),
            &EncodeOptions::default(),
        )
    }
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
    unsafe {
        save(
            filename,
            Some(ImageFormat::Bmp),
            data,
            (width, height, step),
            &EncodeOptions::default(),
        )
    }
}

/// Saves BGRA pixels to a WebP file with small differences. The transparency does not change.
///
/// `quality` is from 0 to 100.
///
/// # Safety
///
/// Same as [`XmfImage_SaveFile`].
#[no_mangle]
pub unsafe extern "C" fn XmfWebP_SaveFile(
    filename: *const c_char,
    data: *const u8,
    width: u32,
    height: u32,
    step: u32,
    quality: u32,
) -> bool {
    let Some(options) = lossy(quality) else {
        return false;
    };
    // SAFETY: Same contract.
    unsafe { save(filename, Some(ImageFormat::WebP), data, (width, height, step), &options) }
}

/// Saves BGRA pixels to a WebP file. No pixel changes, even transparent ones.
///
/// `level` is from 0, the fastest, to 9, the smallest file.
///
/// # Safety
///
/// Same as [`XmfImage_SaveFile`].
#[no_mangle]
pub unsafe extern "C" fn XmfWebP_SaveLosslessFile(
    filename: *const c_char,
    data: *const u8,
    width: u32,
    height: u32,
    step: u32,
    level: u32,
) -> bool {
    let Some(level) = u8::try_from(level).ok().and_then(LosslessLevel::new) else {
        return false;
    };
    let options = webp(WebPCompression::Lossless(level));
    // SAFETY: Same contract.
    unsafe { save(filename, Some(ImageFormat::WebP), data, (width, height, step), &options) }
}

/// Same as [`XmfWebP_SaveFile`], with the file in memory.
///
/// On success, `file` must be released with [`XmfImage_FreeData`].
///
/// # Safety
///
/// `data` is the one of [`XmfImage_SaveFile`]. `file` and `file_size` must be null or writable.
#[no_mangle]
pub unsafe extern "C" fn XmfWebP_SaveMemory(
    data: *const u8,
    width: u32,
    height: u32,
    step: u32,
    quality: u32,
    file: *mut *mut u8,
    file_size: *mut usize,
) -> bool {
    let Some(options) = lossy(quality) else {
        return false;
    };
    // SAFETY: Same contract.
    unsafe {
        save_memory(
            ImageFormat::WebP,
            data,
            (width, height, step),
            &options,
            (file, file_size),
        )
    }
}

/// Saves BGRA pixels to a JPEG file, with small differences and without the transparency.
///
/// `quality` is from 0 to 100.
///
/// # Safety
///
/// Same as [`XmfImage_SaveFile`].
#[no_mangle]
pub unsafe extern "C" fn XmfJpeg_SaveFile(
    filename: *const c_char,
    data: *const u8,
    width: u32,
    height: u32,
    step: u32,
    quality: u32,
) -> bool {
    let Some(options) = jpeg(quality) else {
        return false;
    };
    // SAFETY: Same contract.
    unsafe { save(filename, Some(ImageFormat::Jpeg), data, (width, height, step), &options) }
}

/// Same as [`XmfJpeg_SaveFile`], with the file in memory. See [`XmfWebP_SaveMemory`].
///
/// # Safety
///
/// Same as [`XmfWebP_SaveMemory`].
#[no_mangle]
pub unsafe extern "C" fn XmfJpeg_SaveMemory(
    data: *const u8,
    width: u32,
    height: u32,
    step: u32,
    quality: u32,
    file: *mut *mut u8,
    file_size: *mut usize,
) -> bool {
    let Some(options) = jpeg(quality) else {
        return false;
    };
    // SAFETY: Same contract.
    unsafe {
        save_memory(
            ImageFormat::Jpeg,
            data,
            (width, height, step),
            &options,
            (file, file_size),
        )
    }
}

/// Saves BGRA pixels to an AVIF file, with small differences. It is an error in a build without AV1.
///
/// `quality` is from 0 to 100.
///
/// # Safety
///
/// Same as [`XmfImage_SaveFile`].
#[no_mangle]
pub unsafe extern "C" fn XmfAvif_SaveFile(
    filename: *const c_char,
    data: *const u8,
    width: u32,
    height: u32,
    step: u32,
    quality: u32,
) -> bool {
    let Some(options) = avif(quality) else {
        return false;
    };
    // SAFETY: Same contract.
    unsafe { save(filename, Some(ImageFormat::Avif), data, (width, height, step), &options) }
}

/// Same as [`XmfAvif_SaveFile`], with the file in memory. See [`XmfWebP_SaveMemory`].
///
/// # Safety
///
/// Same as [`XmfWebP_SaveMemory`].
#[no_mangle]
pub unsafe extern "C" fn XmfAvif_SaveMemory(
    data: *const u8,
    width: u32,
    height: u32,
    step: u32,
    quality: u32,
    file: *mut *mut u8,
    file_size: *mut usize,
) -> bool {
    let Some(options) = avif(quality) else {
        return false;
    };
    // SAFETY: Same contract.
    unsafe {
        save_memory(
            ImageFormat::Avif,
            data,
            (width, height, step),
            &options,
            (file, file_size),
        )
    }
}

/// Compresses an image in memory that the caller releases with [`XmfImage_FreeData`].
///
/// # Safety
///
/// Same as [`XmfWebP_SaveMemory`].
unsafe fn save_memory(
    format: ImageFormat,
    data: *const u8,
    (width, height, step): (u32, u32, u32),
    options: &EncodeOptions,
    (file, file_size): (*mut *mut u8, *mut usize),
) -> bool {
    guard(false, || {
        // As for files, a negative step is not a very large one.
        if data.is_null() || file.is_null() || file_size.is_null() || i32::try_from(step).is_err() {
            return false;
        }
        // SAFETY: `data` is not null, and the caller guarantees that all the rows are readable.
        let encoded = unsafe { borrow(data, (width, height, step)) }
            .and_then(|pixels| ImageView::new(pixels, width, height, step))
            .and_then(|view| view.encode_with(format, options));
        let Ok(encoded) = encoded else {
            return false;
        };
        let Some(mut copy) = Pixels::allocate(encoded.len()) else {
            return false;
        };
        copy.prefix_mut(encoded.len()).copy_from_slice(&encoded);

        // SAFETY: The pointer is not null, and the caller guarantees that it is writable.
        unsafe { file_size.write(encoded.len()) };
        // SAFETY: Same as above.
        unsafe { file.write(copy.into_raw()) };
        true
    })
}

fn lossy(quality: u32) -> Option<EncodeOptions> {
    let quality = u8::try_from(quality).ok().and_then(LossyQuality::new)?;
    Some(webp(WebPCompression::Lossy(quality)))
}

fn jpeg(quality: u32) -> Option<EncodeOptions> {
    let mut options = EncodeOptions::default();
    options.jpeg_quality = u8::try_from(quality).ok().and_then(JpegQuality::new)?;
    Some(options)
}

fn avif(quality: u32) -> Option<EncodeOptions> {
    let mut options = EncodeOptions::default();
    options.avif_quality = u8::try_from(quality).ok().and_then(AvifQuality::new)?;
    Some(options)
}

fn webp(compression: WebPCompression) -> EncodeOptions {
    let mut options = EncodeOptions::default();
    options.webp_compression = compression;
    options
}

/// Releases the pixels of a loaded image, or a file that is in memory.
///
/// # Safety
///
/// `data` must be null or come from one of the functions that load an image, or that save one in memory, and must not be
/// used again.
#[no_mangle]
pub unsafe extern "C" fn XmfImage_FreeData(data: *mut u8) {
    guard((), || {
        // SAFETY: Same contract.
        drop(unsafe { Pixels::from_raw(data) });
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
        let Some(path) = (unsafe { path::from_c(filename) }) else {
            return false;
        };
        let Output {
            data,
            width,
            height,
            step,
        } = output;
        if data.is_null() || width.is_null() || height.is_null() {
            return false;
        }

        let image = format
            .map_or_else(|| ImageFormat::from_path(&path), Ok)
            .and_then(|format| Image::<Pixels>::load_file_into(&path, format, &DecodeOptions::default()));
        let Ok(image) = image else {
            return false;
        };

        // SAFETY: Same as above.
        unsafe { width.write(image.width()) };
        // SAFETY: Same as above.
        unsafe { height.write(image.height()) };
        if !step.is_null() {
            // SAFETY: Same as above.
            unsafe { step.write(image.step()) };
        }
        // SAFETY: Same as above.
        unsafe { data.write(image.into_data().into_raw()) };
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
    options: &EncodeOptions,
) -> bool {
    guard(false, || {
        // SAFETY: Same contract.
        let Some(path) = (unsafe { path::from_c(filename) }) else {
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
                let is_bottom_up = i32::try_from(step).is_err();
                if is_bottom_up && format != ImageFormat::Png {
                    return Err(ImageError::LimitExceeded);
                }
                let step = if is_bottom_up { step.wrapping_neg() } else { step };
                // SAFETY: `data` is not null, and the caller guarantees that all the rows are readable.
                let pixels = unsafe { borrow(data, (width, height, step)) }?;
                let view = ImageView::new(pixels, width, height, step)?;
                if is_bottom_up {
                    let row_len = width.checked_mul(4).ok_or(ImageError::LimitExceeded)?;
                    let flipped = flip(pixels, step, row_len)?;
                    return ImageView::new(&flipped, width, height, row_len)?.save_file_with(&path, format, options);
                }
                view.save_file_with(&path, format, options)
            });
        result.is_ok()
    })
}

/// Borrows the pixels of the caller.
///
/// # Safety
///
/// `data` must not be null, and must be readable for all the rows as long as the result is used.
unsafe fn borrow<'a>(data: *const u8, (width, height, step): (u32, u32, u32)) -> Result<&'a [u8], ImageError> {
    let len = ImageView::required_len(width, height, step)?;
    if isize::try_from(len).is_err() {
        return Err(ImageError::LimitExceeded);
    }
    // SAFETY: Same contract.
    Ok(unsafe { slice::from_raw_parts(data, len) })
}

/// Copies the rows of an image in reverse order, without the padding between them.
fn flip(pixels: &[u8], step: u32, row_len: u32) -> Result<Vec<u8>, ImageError> {
    let step = usize::try_from(step).map_err(|_| ImageError::LimitExceeded)?;
    let row_len = usize::try_from(row_len).map_err(|_| ImageError::LimitExceeded)?;
    let rows = pixels.chunks(step.max(1));
    let mut flipped = Vec::new();
    flipped
        .try_reserve_exact(rows.len().saturating_mul(row_len))
        .map_err(|_| ImageError::OutOfMemory)?;
    for row in rows.rev().filter_map(|row| row.get(..row_len)) {
        flipped.extend_from_slice(row);
    }
    Ok(flipped)
}

/// Size of the header that stores the size of the allocation, since `XmfImage_FreeData` does not get it. It is also the
/// alignment of the pixels, the same as for `malloc`.
const HEADER_LEN: usize = 16;

fn layout(len: usize) -> Option<Layout> {
    Layout::from_size_align(len.checked_add(HEADER_LEN)?, HEADER_LEN).ok()
}

/// Pixels of a loaded image, which start after a header.
struct Pixels {
    allocation: NonNull<u8>,
    layout: Layout,
}

impl Pixels {
    /// Gives up the ownership of the pixels, to be released with [`from_raw`](Self::from_raw).
    fn into_raw(self) -> *mut u8 {
        #[allow(clippy::cast_ptr_alignment)] // The alignment is `HEADER_LEN`.
        let header = self.allocation.as_ptr().cast::<usize>();
        // SAFETY: The allocation starts with a header that is large enough for a `usize`, and aligned enough.
        unsafe { header.write(self.layout.size() - HEADER_LEN) };
        let pixels = self.data();
        mem::forget(self);
        pixels
    }

    /// Takes back the ownership of the pixels.
    ///
    /// # Safety
    ///
    /// `pixels` must be null or come from [`into_raw`](Self::into_raw), and must not be used again.
    unsafe fn from_raw(pixels: *mut u8) -> Option<Self> {
        if pixels.is_null() {
            return None;
        }
        // SAFETY: `into_raw` returns a pointer that is `HEADER_LEN` after the start of the allocation.
        let allocation = unsafe { pixels.sub(HEADER_LEN) };
        #[allow(clippy::cast_ptr_alignment)] // The alignment is `HEADER_LEN`.
        // SAFETY: `into_raw` wrote the length there.
        let len = unsafe { allocation.cast::<usize>().read() };
        Some(Self {
            allocation: NonNull::new(allocation)?,
            layout: layout(len)?,
        })
    }

    fn data(&self) -> *mut u8 {
        // SAFETY: The allocation is at least as large as its header.
        unsafe { self.allocation.as_ptr().add(HEADER_LEN) }
    }
}

impl PixelBuffer for Pixels {
    /// The system gives large blocks that are already zero, so they are only touched when the pixels are written.
    fn allocate(len: usize) -> Option<Self> {
        let layout = layout(len)?;
        // SAFETY: The size is never zero.
        let allocation = NonNull::new(unsafe { alloc_zeroed(layout) })?;
        Some(Self { allocation, layout })
    }

    fn prefix_mut(&mut self, len: usize) -> &mut [u8] {
        let len = len.min(self.layout.size() - HEADER_LEN);
        // SAFETY: These bytes are after the header, in the allocation, and initialized. `self` owns them.
        unsafe { slice::from_raw_parts_mut(self.data(), len) }
    }
}

impl Drop for Pixels {
    fn drop(&mut self) {
        // SAFETY: The allocation was made with this layout, and nothing else releases it.
        unsafe { dealloc(self.allocation.as_ptr(), self.layout) };
    }
}
