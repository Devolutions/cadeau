use core::ffi::c_int;
use core::{ptr, slice};

use crate::guard;
use crate::vpx::encoder::ImageFormat;

/// `vpx_img_fmt_t`.
pub(super) mod format {
    use core::ffi::c_int;

    pub(super) const NONE: c_int = 0;
    pub(in crate::vpx) const I420: c_int = 0x102;
    pub(super) const I422: c_int = 0x105;
    pub(in crate::vpx) const I444: c_int = 0x106;
    pub(super) const I440: c_int = 0x107;
    /// Added to the others if samples have two bytes.
    pub(super) const HIGH_BIT_DEPTH: c_int = 0x800;
}

/// Plane index `VPX_PLANE_ALPHA`. The images never have this plane.
const ALPHA_PLANE: usize = 3;

/// A decoded picture.
///
/// The samples belong to the decoder. They stay valid until its next call to `XmfVpxDecoder_Decode`, or until it is
/// destroyed. The rest stays valid until the image is released.
#[derive(Debug)]
pub struct XmfVpxImage {
    width: u32,
    height: u32,
    format: c_int,
    /// `vpx_color_space_t`.
    color_space: c_int,
    /// `vpx_color_range_t`.
    color_range: c_int,
    /// Y, U and V.
    planes: [LentPlane; 3],
}

/// Memory of the decoder.
#[derive(Debug, Clone, Copy)]
struct LentPlane {
    data: *const u8,
    len: usize,
    /// Distance between the starts of two rows, in bytes.
    stride: usize,
}

impl LentPlane {
    fn new(data: &[u8], stride: usize) -> Self {
        Self {
            data: data.as_ptr(),
            len: data.len(),
            stride,
        }
    }
}

/// Samples of a plane, and the distance between the starts of two rows.
pub(super) type PlaneData<'a> = (&'a [u8], usize);

impl XmfVpxImage {
    pub(super) fn from_vp8(frame: &xmf_vp8::Frame) -> Self {
        Self {
            width: frame.width(),
            height: frame.height(),
            format: format::I420,
            // VP8 streams do not tell the colors. These are `VPX_CS_UNKNOWN` and `VPX_CR_STUDIO_RANGE`.
            color_space: 0,
            color_range: 0,
            planes: frame.planes().map(|plane| LentPlane::new(plane.data(), plane.stride())),
        }
    }

    pub(super) fn from_vp9(frame: &xmf_vp9::Frame) -> Self {
        use xmf_vp9::ChromaFormat;

        let format = match frame.chroma_format() {
            ChromaFormat::I420 => format::I420,
            ChromaFormat::I422 => format::I422,
            ChromaFormat::I440 => format::I440,
            ChromaFormat::I444 => format::I444,
        };
        let depth = if frame.bit_depth() > 8 {
            format::HIGH_BIT_DEPTH
        } else {
            0
        };
        Self {
            width: frame.width(),
            height: frame.height(),
            format: format | depth,
            color_space: frame.color_space() as c_int,
            color_range: frame.color_range() as c_int,
            planes: frame.planes().map(|plane| LentPlane::new(plane.data(), plane.stride())),
        }
    }

    pub(super) fn into_raw(self) -> *mut Self {
        Box::into_raw(Box::new(self))
    }

    pub(super) fn width(&self) -> u32 {
        self.width
    }

    pub(super) fn height(&self) -> u32 {
        self.height
    }

    /// Whether samples have 10 or 12 bits.
    pub(super) fn is_high_bit_depth(&self) -> bool {
        self.format & format::HIGH_BIT_DEPTH != 0
    }

    /// The Y, U and V planes, or `None` if no encoder accepts the format of the image.
    ///
    /// # Safety
    ///
    /// The samples must still be valid: see [`XmfVpxImage`].
    pub(super) unsafe fn planes_to_encode(&self) -> Option<(ImageFormat, [PlaneData<'_>; 3])> {
        let planes = |LentPlane { data, len, stride }| {
            // SAFETY: These are the parts of a slice of the decoder, which is still valid.
            (unsafe { slice::from_raw_parts(data, len) }, stride)
        };
        Some((ImageFormat::new(self.format)?, self.planes.map(planes)))
    }
}

/// Runs `body` with the image, or returns `error` if `image` is null.
///
/// # Safety
///
/// `image` must be null or an image that is not released before the end of the call.
unsafe fn with<T: Copy>(image: *const XmfVpxImage, error: T, body: impl FnOnce(&XmfVpxImage) -> T) -> T {
    guard(error, || {
        // SAFETY: Same contract.
        unsafe { image.as_ref() }.map_or(error, body)
    })
}

/// Releases an image. This does not release the samples, which belong to the decoder.
///
/// # Safety
///
/// `image` must be null or come from [`XmfVpxDecoder_GetNextFrame`](crate::XmfVpxDecoder_GetNextFrame), and must not be
/// used again.
#[no_mangle]
pub unsafe extern "C" fn XmfVpxImage_Destroy(image: *mut XmfVpxImage) {
    guard((), || {
        if !image.is_null() {
            // SAFETY: `into_raw` made this pointer, and the caller gives up its ownership.
            drop(unsafe { Box::from_raw(image) });
        }
    });
}

/// Returns the width in pixels, or 0 if `image` is null.
///
/// # Safety
///
/// `image` must be null or a valid image.
#[no_mangle]
pub unsafe extern "C" fn XmfVpxImage_GetWidth(image: *const XmfVpxImage) -> u32 {
    // SAFETY: Same contract.
    unsafe { with(image, 0, XmfVpxImage::width) }
}

/// Returns the height in pixels, or 0 if `image` is null.
///
/// # Safety
///
/// `image` must be null or a valid image.
#[no_mangle]
pub unsafe extern "C" fn XmfVpxImage_GetHeight(image: *const XmfVpxImage) -> u32 {
    // SAFETY: Same contract.
    unsafe { with(image, 0, XmfVpxImage::height) }
}

/// Returns a `vpx_img_fmt_t`, or `VPX_IMG_FMT_NONE` if `image` is null.
///
/// # Safety
///
/// `image` must be null or a valid image.
#[no_mangle]
pub unsafe extern "C" fn XmfVpxImage_GetFormat(image: *const XmfVpxImage) -> c_int {
    // SAFETY: Same contract.
    unsafe { with(image, format::NONE, |image| image.format) }
}

/// Returns the first row of a plane, or null if the image or the plane does not exist.
///
/// # Safety
///
/// `image` must be null or a valid image. The result must not be used after the samples are released: see
/// [`XmfVpxImage`].
#[no_mangle]
pub unsafe extern "C" fn XmfVpxImage_GetPlane(image: *const XmfVpxImage, plane: c_int) -> *const u8 {
    let body = |image: &XmfVpxImage| {
        let plane = usize::try_from(plane).ok().and_then(|plane| image.planes.get(plane));
        plane.map_or(ptr::null(), |plane| plane.data)
    };
    // SAFETY: Same contract.
    unsafe { with(image, ptr::null(), body) }
}

/// Returns the distance between the starts of two rows, in bytes, or 0 if the image or the plane does not exist.
///
/// # Safety
///
/// `image` must be null or a valid image.
#[no_mangle]
pub unsafe extern "C" fn XmfVpxImage_GetStride(image: *const XmfVpxImage, plane: c_int) -> c_int {
    let body = |image: &XmfVpxImage| {
        let plane = match usize::try_from(plane) {
            // libvpx gives the stride of the luma, although there is no such plane.
            Ok(ALPHA_PLANE) => Some(&image.planes[0]),
            Ok(plane) => image.planes.get(plane),
            Err(_) => None,
        };
        plane.map_or(0, |plane| c_int::try_from(plane.stride).unwrap_or(0))
    };
    // SAFETY: Same contract.
    unsafe { with(image, 0, body) }
}

/// Returns a `vpx_color_space_t`, or `VPX_CS_UNKNOWN` if `image` is null.
///
/// # Safety
///
/// `image` must be null or a valid image.
#[no_mangle]
pub unsafe extern "C" fn XmfVpxImage_GetColorSpace(image: *const XmfVpxImage) -> c_int {
    // SAFETY: Same contract.
    unsafe { with(image, 0, |image| image.color_space) }
}

/// Returns a `vpx_color_range_t`, or -1 if `image` is null.
///
/// # Safety
///
/// `image` must be null or a valid image.
#[no_mangle]
pub unsafe extern "C" fn XmfVpxImage_GetColorRange(image: *const XmfVpxImage) -> c_int {
    // SAFETY: Same contract.
    unsafe { with(image, -1, |image| image.color_range) }
}
