//! The functions of libwebp, from the library in `WEBP_REFERENCE_LIBRARY`.

#![allow(dead_code)] // Each program uses some of the functions.

use core::ffi::{c_float, c_int, c_void};
use core::slice;
use std::env;

use libloading::Library;

/// Size and pixels of a picture.
pub(crate) type Picture = (u32, u32, Vec<u8>);

/// Settings of the encoder. Its functions also give the other fields their default values.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Config {
    pub(crate) lossless: c_int,
    pub(crate) quality: c_float,
    pub(crate) method: c_int,
    pub(crate) image_hint: c_int,
    pub(crate) target_size: c_int,
    pub(crate) target_psnr: c_float,
    pub(crate) segments: c_int,
    pub(crate) sns_strength: c_int,
    pub(crate) filter_strength: c_int,
    pub(crate) filter_sharpness: c_int,
    pub(crate) filter_type: c_int,
    pub(crate) autofilter: c_int,
    pub(crate) alpha_compression: c_int,
    pub(crate) alpha_filtering: c_int,
    pub(crate) alpha_quality: c_int,
    pub(crate) pass: c_int,
    pub(crate) show_compressed: c_int,
    pub(crate) preprocessing: c_int,
    pub(crate) partitions: c_int,
    pub(crate) partition_limit: c_int,
    pub(crate) emulate_jpeg_size: c_int,
    pub(crate) thread_level: c_int,
    pub(crate) low_memory: c_int,
    pub(crate) near_lossless: c_int,
    pub(crate) exact: c_int,
    pub(crate) use_delta_palette: c_int,
    pub(crate) use_sharp_yuv: c_int,
    pub(crate) qmin: c_int,
    pub(crate) qmax: c_int,
}

type Writer = unsafe extern "C" fn(*const u8, usize, *const WebPPicture) -> c_int;

#[repr(C)]
struct WebPPicture {
    use_argb: c_int,
    colorspace: c_int,
    width: c_int,
    height: c_int,
    planes: [*mut u8; 3],
    strides: [c_int; 2],
    alpha: *mut u8,
    alpha_stride: c_int,
    pad1: [u32; 2],
    argb: *mut u32,
    argb_stride: c_int,
    pad2: [u32; 3],
    writer: Option<Writer>,
    custom_ptr: *mut c_void,
    extra_info_type: c_int,
    extra_info: *mut u8,
    stats: *mut c_void,
    error_code: c_int,
    progress_hook: *mut c_void,
    user_data: *mut c_void,
    pad3: [u32; 3],
    pad4: [*mut u8; 2],
    pad6: [u32; 8],
    memory: [*mut c_void; 2],
    pad7: [*mut c_void; 2],
}

/// Adds data to the `Vec<u8>` in `custom_ptr`.
unsafe extern "C" fn write(data: *const u8, len: usize, picture: *const WebPPicture) -> c_int {
    // SAFETY: libwebp gives the picture of `encode`.
    let picture = unsafe { &*picture };
    // SAFETY: The pointer is the one of `encode`, to a vector that nothing else uses now.
    let file = unsafe { &mut *picture.custom_ptr.cast::<Vec<u8>>() };
    // SAFETY: libwebp gives valid data.
    file.extend_from_slice(unsafe { slice::from_raw_parts(data, len) });
    1
}

/// Version of the structures above.
const ABI_VERSION: c_int = 0x0210;

pub(crate) struct Reference {
    config_init: unsafe extern "C" fn(*mut Config, c_int, c_float, c_int) -> c_int,
    picture_init: unsafe extern "C" fn(*mut WebPPicture, c_int) -> c_int,
    picture_import: unsafe extern "C" fn(*mut WebPPicture, *const u8, c_int) -> c_int,
    picture_free: unsafe extern "C" fn(*mut WebPPicture),
    encode: unsafe extern "C" fn(*const Config, *mut WebPPicture) -> c_int,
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
            config_init: function!(b"WebPConfigInitInternal\0"),
            picture_init: function!(b"WebPPictureInitInternal\0"),
            picture_import: function!(b"WebPPictureImportBGRA\0"),
            picture_free: function!(b"WebPPictureFree\0"),
            encode: function!(b"WebPEncode\0"),
            decode: function!(b"WebPDecodeBGRA\0"),
            decode_into: function!(b"WebPDecodeBGRAInto\0"),
            free: function!(b"WebPFree\0"),
            _library: library,
        }
    }

    /// Returns the default settings.
    pub(crate) fn config(&self, quality: f32) -> Config {
        let mut config = Config::default();
        // SAFETY: The structure has all the fields of this version.
        let result = unsafe { (self.config_init)(&mut config, 0, quality, ABI_VERSION) };
        assert_eq!(result, 1);
        config
    }

    /// Compresses blue, green, red and alpha bytes.
    pub(crate) fn encode(&self, pixels: &[u8], width: u32, height: u32, config: &Config) -> Vec<u8> {
        assert_eq!(pixels.len(), width as usize * height as usize * 4);
        let size = |size: u32| c_int::try_from(size).expect("the size is small");
        let mut file: Vec<u8> = Vec::new();
        // SAFETY: Zeros are valid for all the fields.
        let mut picture: WebPPicture = unsafe { core::mem::zeroed() };
        // SAFETY: The structure has all the fields of this version.
        assert_eq!(unsafe { (self.picture_init)(&mut picture, ABI_VERSION) }, 1);
        picture.use_argb = 1;
        picture.width = size(width);
        picture.height = size(height);
        // SAFETY: The pixels have the size of the picture.
        let result = unsafe { (self.picture_import)(&mut picture, pixels.as_ptr(), size(width * 4)) };
        assert_eq!(result, 1);
        picture.writer = Some(write);
        picture.custom_ptr = (&mut file as *mut Vec<u8>).cast();
        // SAFETY: The picture is complete, and the vector is only used by `write` during the call.
        let result = unsafe { (self.encode)(config, &mut picture) };
        // SAFETY: The picture is not used after this.
        unsafe { (self.picture_free)(&mut picture) };
        assert_eq!(result, 1, "error {}", picture.error_code);
        file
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
