//! The functions of libjpeg-turbo, from its library `turbojpeg` in `JPEG_REFERENCE_LIBRARY`.

#![allow(dead_code)] // Each program uses some of the functions.

use core::ffi::{c_char, c_int, c_void, CStr};
use core::{ptr, slice};
use std::env;

use libloading::Library;

/// Size and pixels of a picture.
pub(crate) type Picture = (u32, u32, Vec<u8>);

// From `turbojpeg.h`.
const INIT_COMPRESS: c_int = 0;
const INIT_DECOMPRESS: c_int = 1;
const PARAM_QUALITY: c_int = 3;
const PARAM_SUBSAMPLING: c_int = 4;
const PARAM_WIDTH: c_int = 5;
const PARAM_HEIGHT: c_int = 6;
const PARAM_COLOR_SPACE: c_int = 8;
const PARAM_OPTIMIZE: c_int = 11;
const PARAM_PROGRESSIVE: c_int = 12;
const PARAM_RESTART_BLOCKS: c_int = 18;
const FORMAT_BGRA: c_int = 8;
const FORMAT_CMYK: c_int = 11;
const SPACE_YCBCR: c_int = 1;
const SPACE_CMYK: c_int = 3;
const SPACE_YCCK: c_int = 4;

/// Number of values of the colors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Subsampling {
    S444 = 0,
    S422 = 1,
    S420 = 2,
    Gray = 3,
    S440 = 4,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Config {
    pub(crate) quality: i32,
    pub(crate) subsampling: Subsampling,
    pub(crate) optimize: bool,
    pub(crate) progressive: bool,
    /// Number of blocks between restart markers, or 0.
    pub(crate) restart_blocks: i32,
}

impl Config {
    pub(crate) fn new(quality: i32, subsampling: Subsampling) -> Self {
        Self {
            quality,
            subsampling,
            optimize: false,
            progressive: false,
            restart_blocks: 0,
        }
    }
}

pub(crate) struct Reference {
    init: unsafe extern "C" fn(c_int) -> *mut c_void,
    destroy: unsafe extern "C" fn(*mut c_void),
    set: unsafe extern "C" fn(*mut c_void, c_int, c_int) -> c_int,
    get: unsafe extern "C" fn(*mut c_void, c_int) -> c_int,
    read_header: unsafe extern "C" fn(*mut c_void, *const u8, usize) -> c_int,
    decompress: unsafe extern "C" fn(*mut c_void, *const u8, usize, *mut u8, c_int, c_int) -> c_int,
    #[allow(clippy::type_complexity)] // Same as the header.
    compress:
        unsafe extern "C" fn(*mut c_void, *const u8, c_int, c_int, c_int, c_int, *mut *mut u8, *mut usize) -> c_int,
    free: unsafe extern "C" fn(*mut c_void),
    error: unsafe extern "C" fn(*mut c_void) -> *const c_char,
    /// Keeps the functions loaded.
    _library: Library,
}

fn int(value: u32) -> c_int {
    c_int::try_from(value).expect("the size is small")
}

impl Reference {
    pub(crate) fn load() -> Self {
        let path = env::var_os("JPEG_REFERENCE_LIBRARY").expect("JPEG_REFERENCE_LIBRARY gives the path of turbojpeg");
        // SAFETY: The variable gives a build of libjpeg-turbo, whose initialization has no precondition.
        let library = unsafe { Library::new(path) }.expect("JPEG_REFERENCE_LIBRARY is a library");
        macro_rules! function {
            ($name:literal) => {
                // SAFETY: The types of the fields are those of the declarations in `turbojpeg.h`.
                *unsafe { library.get($name) }.expect("the library exports the functions of libjpeg-turbo")
            };
        }
        Self {
            init: function!(b"tj3Init\0"),
            destroy: function!(b"tj3Destroy\0"),
            set: function!(b"tj3Set\0"),
            get: function!(b"tj3Get\0"),
            read_header: function!(b"tj3DecompressHeader\0"),
            decompress: function!(b"tj3Decompress8\0"),
            compress: function!(b"tj3Compress8\0"),
            free: function!(b"tj3Free\0"),
            error: function!(b"tj3GetErrorStr\0"),
            _library: library,
        }
    }

    fn compress(
        &self,
        pixels: &[u8],
        width: u32,
        height: u32,
        format: c_int,
        space: c_int,
        config: &Config,
    ) -> Vec<u8> {
        assert_eq!(pixels.len(), width as usize * height as usize * 4);
        // SAFETY: There is no precondition.
        let handle = unsafe { (self.init)(INIT_COMPRESS) };
        assert!(!handle.is_null());
        for (param, value) in [
            (PARAM_QUALITY, config.quality),
            (PARAM_SUBSAMPLING, config.subsampling as c_int),
            (PARAM_OPTIMIZE, config.optimize.into()),
            (PARAM_PROGRESSIVE, config.progressive.into()),
            (PARAM_RESTART_BLOCKS, config.restart_blocks),
            (PARAM_COLOR_SPACE, space),
        ] {
            // Gray pictures have their own color space.
            if param != PARAM_COLOR_SPACE || config.subsampling != Subsampling::Gray {
                // SAFETY: The handle is valid.
                assert_eq!(unsafe { (self.set)(handle, param, value) }, 0);
            }
        }
        let (mut data, mut len) = (ptr::null_mut(), 0);
        // SAFETY: The pixels have the size that is given, and the library allocates the file.
        let result = unsafe {
            (self.compress)(
                handle,
                pixels.as_ptr(),
                int(width),
                0,
                int(height),
                format,
                &mut data,
                &mut len,
            )
        };
        assert_eq!(result, 0);
        // SAFETY: The library gives a file of this size.
        let file = unsafe { slice::from_raw_parts(data, len) }.to_vec();
        // SAFETY: The file comes from the library, and nothing uses it any more.
        unsafe { (self.free)(data.cast()) };
        // SAFETY: Nothing uses the handle any more.
        unsafe { (self.destroy)(handle) };
        file
    }

    /// Compresses blue, green, red and alpha bytes.
    pub(crate) fn encode(&self, pixels: &[u8], width: u32, height: u32, config: &Config) -> Vec<u8> {
        self.compress(pixels, width, height, FORMAT_BGRA, SPACE_YCBCR, config)
    }

    /// Compresses the bytes of four inks. `is_ycck` is whether the first three ones become YCbCr.
    pub(crate) fn encode_cmyk(&self, inks: &[u8], width: u32, height: u32, is_ycck: bool, config: &Config) -> Vec<u8> {
        let space = if is_ycck { SPACE_YCCK } else { SPACE_CMYK };
        self.compress(inks, width, height, FORMAT_CMYK, space, config)
    }

    /// Returns the picture, or a message if the file is damaged.
    pub(crate) fn decode(&self, file: &[u8]) -> Result<Picture, String> {
        // SAFETY: There is no precondition.
        let handle = unsafe { (self.init)(INIT_DECOMPRESS) };
        assert!(!handle.is_null());
        let picture = self.decode_with(handle, file).ok_or_else(|| {
            // SAFETY: The handle is valid.
            let message = unsafe { (self.error)(handle) };
            // SAFETY: The message is valid until the next call.
            let message = unsafe { CStr::from_ptr(message) };
            message.to_string_lossy().into_owned()
        });
        // SAFETY: Nothing uses the handle any more.
        unsafe { (self.destroy)(handle) };
        picture
    }

    /// Decodes a valid file, which is not CMYK, into pixels that have its size.
    pub(crate) fn decode_into(&self, file: &[u8], pixels: &mut [u8]) {
        // SAFETY: There is no precondition.
        let handle = unsafe { (self.init)(INIT_DECOMPRESS) };
        // SAFETY: The slice is valid.
        assert_eq!(unsafe { (self.read_header)(handle, file.as_ptr(), file.len()) }, 0);
        // SAFETY: The handle is valid.
        let get = |param| usize::try_from(unsafe { (self.get)(handle, param) }).expect("a size");
        assert_eq!(get(PARAM_WIDTH) * get(PARAM_HEIGHT) * 4, pixels.len());
        // SAFETY: The buffer has the size that the header gives.
        let result =
            unsafe { (self.decompress)(handle, file.as_ptr(), file.len(), pixels.as_mut_ptr(), 0, FORMAT_BGRA) };
        assert_eq!(result, 0);
        // SAFETY: Nothing uses the handle any more.
        unsafe { (self.destroy)(handle) };
    }

    fn decode_with(&self, handle: *mut c_void, file: &[u8]) -> Option<Picture> {
        // SAFETY: The slice is valid.
        if unsafe { (self.read_header)(handle, file.as_ptr(), file.len()) } != 0 {
            return None;
        }
        // SAFETY: The handle is valid.
        let get = |param| unsafe { (self.get)(handle, param) };
        let (width, height) = (get(PARAM_WIDTH), get(PARAM_HEIGHT));
        let (width, height) = (u32::try_from(width).ok()?, u32::try_from(height).ok()?);
        if u64::from(width) * u64::from(height) > 1 << 24 {
            return None;
        }
        let is_cmyk = matches!(get(PARAM_COLOR_SPACE), SPACE_CMYK | SPACE_YCCK);
        let format = if is_cmyk { FORMAT_CMYK } else { FORMAT_BGRA };
        let mut pixels = vec![0; width as usize * height as usize * 4];
        // SAFETY: The buffer has the size that the header gives.
        let result = unsafe { (self.decompress)(handle, file.as_ptr(), file.len(), pixels.as_mut_ptr(), 0, format) };
        if result != 0 {
            return None;
        }
        if is_cmyk {
            // The library only gives the inks, and its programs convert them like this.
            for pixel in pixels.chunks_exact_mut(4) {
                let black = f64::from(pixel[3]);
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let color = |ink: u8| (f64::from(ink) * black / 255.0 + 0.5) as u8;
                pixel.copy_from_slice(&[color(pixel[2]), color(pixel[1]), color(pixel[0]), 255]);
            }
        }
        Some((width, height, pixels))
    }
}
