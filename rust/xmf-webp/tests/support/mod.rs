//! The functions of libwebp, from the library in `WEBP_REFERENCE_LIBRARY`.

#![allow(dead_code)] // Each program uses some of the functions.

use core::ffi::c_int;
use core::slice;
use std::env;

use libloading::Library;

/// Size and pixels of a picture.
pub(crate) type Picture = (u32, u32, Vec<u8>);

pub(crate) struct Reference {
    decode: unsafe extern "C" fn(*const u8, usize, *mut c_int, *mut c_int) -> *mut u8,
    decode_into: unsafe extern "C" fn(*const u8, usize, *mut u8, usize, c_int) -> *mut u8,
    free: unsafe extern "C" fn(*mut u8),
    /// Keeps the functions loaded.
    _library: Library,
}

impl Reference {
    pub(crate) fn load() -> Self {
        let path = env::var_os("WEBP_REFERENCE_LIBRARY").expect("WEBP_REFERENCE_LIBRARY gives the path of libwebp");
        // SAFETY: The variable gives a build of libwebp, whose initialization has no precondition.
        let library = unsafe { Library::new(path) }.expect("WEBP_REFERENCE_LIBRARY is a library");
        macro_rules! function {
            ($name:literal) => {
                // SAFETY: The types of the fields are those of the declarations in the headers of libwebp.
                *unsafe { library.get($name) }.expect("the library exports the functions of libwebp")
            };
        }
        Self {
            decode: function!(b"WebPDecodeBGRA\0"),
            decode_into: function!(b"WebPDecodeBGRAInto\0"),
            free: function!(b"WebPFree\0"),
            _library: library,
        }
    }

    pub(crate) fn decode(&self, file: &[u8]) -> Option<Picture> {
        let (mut width, mut height) = (0, 0);
        // SAFETY: The pointers are valid for the given sizes.
        let pixels = unsafe { (self.decode)(file.as_ptr(), file.len(), &mut width, &mut height) };
        if pixels.is_null() {
            return None;
        }
        let (width, height) = (u32::try_from(width).ok()?, u32::try_from(height).ok()?);
        // SAFETY: libwebp gives a buffer of this size.
        let copy = unsafe { slice::from_raw_parts(pixels, width as usize * height as usize * 4) }.to_vec();
        // SAFETY: This is what libwebp gave.
        unsafe { (self.free)(pixels) };
        Some((width, height, copy))
    }

    /// Returns whether the picture was decoded.
    pub(crate) fn decode_into(&self, file: &[u8], pixels: &mut [u8], stride: usize) -> bool {
        let signed_stride = c_int::try_from(stride).expect("the stride is small");
        // SAFETY: The pointers are valid for the given sizes.
        let result = unsafe {
            (self.decode_into)(
                file.as_ptr(),
                file.len(),
                pixels.as_mut_ptr(),
                pixels.len(),
                signed_stride,
            )
        };
        !result.is_null()
    }
}
