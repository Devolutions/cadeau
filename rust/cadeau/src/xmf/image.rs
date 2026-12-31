use core::fmt;
use std::ffi::{c_char, CString};
use std::mem::MaybeUninit;
use std::path::Path;

use xmf_sys::{
    XmfAvif_SaveFile, XmfAvif_SaveMemory, XmfImage_FreeData, XmfImage_LoadFile, XmfImage_SaveFile, XmfJpeg_SaveFile,
    XmfJpeg_SaveMemory, XmfWebP_SaveFile, XmfWebP_SaveLosslessFile, XmfWebP_SaveMemory,
};

#[derive(Debug, Clone)]
pub enum ImageError {
    BadArgument { name: &'static str },
    OperationFailed,
}

impl std::error::Error for ImageError {}

impl fmt::Display for ImageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ImageError::BadArgument { name } => write!(f, "bad argument: {name}"),
            ImageError::OperationFailed => write!(f, "the operation failed"),
        }
    }
}

pub struct Image {
    // INVARIANT: len(data) == height * step
    data: *mut u8,
    width: usize,
    height: usize,
    step: usize,
}

impl Image {
    /// Loads a PNG, BMP, WebP, JPEG or AVIF file, depending on the extension.
    pub fn load_file(path: impl AsRef<Path>) -> Result<Self, ImageError> {
        Self::load_file_impl(path.as_ref())
    }

    fn load_file_impl(path: &Path) -> Result<Self, ImageError> {
        let path = path
            .to_str()
            .and_then(|s| CString::new(s).ok())
            .ok_or(ImageError::BadArgument { name: "path" })?;

        let mut data = MaybeUninit::zeroed();
        let mut width = MaybeUninit::zeroed();
        let mut height = MaybeUninit::zeroed();
        let mut step = MaybeUninit::zeroed();

        // SAFETY: FFI call with no outstanding precondition.
        let ret = unsafe {
            XmfImage_LoadFile(
                path.as_ptr(),
                data.as_mut_ptr(),
                width.as_mut_ptr(),
                height.as_mut_ptr(),
                step.as_mut_ptr(),
            )
        };

        if !ret {
            return Err(ImageError::OperationFailed);
        }

        // SAFETY: XmfImage_LoadFile returned success status, and is supposed to initialize the values.
        let data = unsafe { data.assume_init() };

        // SAFETY: XmfImage_LoadFile returned success status, and is supposed to initialize the values.
        let width = unsafe { width.assume_init() };

        // SAFETY: XmfImage_LoadFile returned success status, and is supposed to initialize the values.
        let height = unsafe { height.assume_init() };

        // SAFETY: XmfImage_LoadFile returned success status, and is supposed to initialize the values.
        let step = unsafe { step.assume_init() };

        let width = usize::try_from(width).map_err(|_| ImageError::BadArgument { name: "width" })?;
        let height = usize::try_from(height).map_err(|_| ImageError::BadArgument { name: "height" })?;
        let step = usize::try_from(step).map_err(|_| ImageError::BadArgument { name: "step" })?;

        Ok(Self {
            data,
            width,
            height,
            step,
        })
    }

    /// Saves a PNG, BMP, WebP, JPEG or AVIF file, depending on the extension.
    ///
    /// No pixel changes, except in JPEG and AVIF files, which have the quality 90. JPEG has no transparency.
    pub fn save_file(&self, path: impl AsRef<Path>) -> Result<(), ImageError> {
        self.save_with(path.as_ref(), |path, data, width, height, step| {
            // SAFETY: Per invariants, len(data) == height * step
            unsafe { XmfImage_SaveFile(path, data, width, height, step) }
        })
    }

    /// Saves a WebP file with small differences. The transparency does not change.
    ///
    /// `quality` is from 0, for the smallest file, to 100, for the best image. 75 is usual.
    pub fn save_webp(&self, path: impl AsRef<Path>, quality: u8) -> Result<(), ImageError> {
        self.save_with(path.as_ref(), |path, data, width, height, step| {
            // SAFETY: Per invariants, len(data) == height * step
            unsafe { XmfWebP_SaveFile(path, data, width, height, step, u32::from(quality)) }
        })
    }

    /// Saves a JPEG file, with small differences and without the transparency.
    ///
    /// `quality` is from 0, for the smallest file, to 100, for the best image. 75 is usual for photos. From 90, small
    /// colored text stays sharp.
    pub fn save_jpeg(&self, path: impl AsRef<Path>, quality: u8) -> Result<(), ImageError> {
        self.save_with(path.as_ref(), |path, data, width, height, step| {
            // SAFETY: Per invariants, len(data) == height * step
            unsafe { XmfJpeg_SaveFile(path, data, width, height, step, u32::from(quality)) }
        })
    }

    /// Saves an AVIF file, with small differences, also in the transparency. The colors of invisible pixels are lost.
    ///
    /// `quality` is from 0, for the smallest file, to 100, for the best image. 75 is usual. An image has 16384 pixels at most
    /// in each direction.
    pub fn save_avif(&self, path: impl AsRef<Path>, quality: u8) -> Result<(), ImageError> {
        self.save_with(path.as_ref(), |path, data, width, height, step| {
            // SAFETY: Per invariants, len(data) == height * step
            unsafe { XmfAvif_SaveFile(path, data, width, height, step, u32::from(quality)) }
        })
    }

    /// Saves a WebP file. No pixel changes, even transparent ones.
    ///
    /// `level` is from 0, the fastest, to 9, the smallest file. 6 is usual, and is what [`save_file`](Self::save_file) uses.
    pub fn save_lossless_webp(&self, path: impl AsRef<Path>, level: u8) -> Result<(), ImageError> {
        self.save_with(path.as_ref(), |path, data, width, height, step| {
            // SAFETY: Per invariants, len(data) == height * step
            unsafe { XmfWebP_SaveLosslessFile(path, data, width, height, step, u32::from(level)) }
        })
    }

    fn save_with(
        &self,
        path: &Path,
        save: impl FnOnce(*const c_char, *const u8, u32, u32, u32) -> bool,
    ) -> Result<(), ImageError> {
        let path = path
            .to_str()
            .and_then(|s| CString::new(s).ok())
            .ok_or(ImageError::BadArgument { name: "path" })?;

        let width = u32::try_from(self.width).map_err(|_| ImageError::BadArgument { name: "width" })?;
        let height = u32::try_from(self.height).map_err(|_| ImageError::BadArgument { name: "height" })?;
        let step = u32::try_from(self.step).map_err(|_| ImageError::BadArgument { name: "step" })?;

        if save(path.as_ptr(), self.data, width, height, step) {
            Ok(())
        } else {
            Err(ImageError::OperationFailed)
        }
    }

    #[inline]
    pub fn width(&self) -> usize {
        self.width
    }

    #[inline]
    pub fn height(&self) -> usize {
        self.height
    }

    #[inline]
    pub fn step(&self) -> usize {
        self.step
    }

    #[inline]
    pub fn data(&self) -> &[u8] {
        let len = self.height * self.step;

        // SAFETY: The buffer is expected to contain at least height * step elements.
        unsafe { core::slice::from_raw_parts(self.data, len) }
    }

    #[inline]
    pub fn data_mut(&mut self) -> &mut [u8] {
        let len = self.height * self.step;

        // SAFETY: The buffer is expected to contain at least height * step elements.
        unsafe { core::slice::from_raw_parts_mut(self.data, len) }
    }

    #[inline]
    /// Returns a raw pointer to the underlying FFI handle.
    pub const fn data_ptr(&self) -> *mut u8 {
        self.data
    }
}

impl Drop for Image {
    #[inline]
    fn drop(&mut self) {
        // SAFETY: Data owned by this type, and we are not going to use it again after executing drop.
        unsafe { XmfImage_FreeData(self.data) };
    }
}

/// Compresses BGRA pixels to a WebP file in memory, for example to send it. The rows are `step` bytes apart.
///
/// `quality` is the one of [`Image::save_webp`].
pub fn encode_webp(pixels: &[u8], width: u32, height: u32, step: u32, quality: u8) -> Result<Vec<u8>, ImageError> {
    encode_with(pixels, height, step, |file, size| {
        // SAFETY: `encode_with` checks that there are at least height * step bytes, and gives live variables.
        unsafe { XmfWebP_SaveMemory(pixels.as_ptr(), width, height, step, u32::from(quality), file, size) }
    })
}

/// Compresses BGRA pixels to a JPEG file in memory, for example to send it. The rows are `step` bytes apart.
///
/// `quality` is the one of [`Image::save_jpeg`].
pub fn encode_jpeg(pixels: &[u8], width: u32, height: u32, step: u32, quality: u8) -> Result<Vec<u8>, ImageError> {
    encode_with(pixels, height, step, |file, size| {
        // SAFETY: `encode_with` checks that there are at least height * step bytes, and gives live variables.
        unsafe { XmfJpeg_SaveMemory(pixels.as_ptr(), width, height, step, u32::from(quality), file, size) }
    })
}

/// Compresses BGRA pixels to an AVIF file in memory, for example to send it. The rows are `step` bytes apart.
///
/// `quality` is the one of [`Image::save_avif`].
pub fn encode_avif(pixels: &[u8], width: u32, height: u32, step: u32, quality: u8) -> Result<Vec<u8>, ImageError> {
    encode_with(pixels, height, step, |file, size| {
        // SAFETY: `encode_with` checks that there are at least height * step bytes, and gives live variables.
        unsafe { XmfAvif_SaveMemory(pixels.as_ptr(), width, height, step, u32::from(quality), file, size) }
    })
}

/// `save` must give a file that [`XmfImage_FreeData`] releases, and its size, when it returns true.
fn encode_with(
    pixels: &[u8],
    height: u32,
    step: u32,
    save: impl FnOnce(&mut *mut u8, &mut usize) -> bool,
) -> Result<Vec<u8>, ImageError> {
    let required = u64::from(height)
        .checked_mul(u64::from(step))
        .and_then(|len| usize::try_from(len).ok())
        .ok_or(ImageError::BadArgument { name: "step" })?;
    if pixels.len() < required {
        return Err(ImageError::BadArgument { name: "pixels" });
    }

    let mut file = std::ptr::null_mut();
    let mut size = 0;
    if !save(&mut file, &mut size) {
        return Err(ImageError::OperationFailed);
    }

    // SAFETY: The function returned success status, so the file has this size.
    let copy = unsafe { core::slice::from_raw_parts(file, size) }.to_vec();
    // SAFETY: The file comes from the library, and we are not going to use it again.
    unsafe { XmfImage_FreeData(file) };
    Ok(copy)
}
