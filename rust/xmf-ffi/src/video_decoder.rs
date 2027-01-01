//! See `XmfVideoDecoder.h`.

use core::ffi::c_int;
use core::mem::size_of;
use core::{ptr, slice};

use xmf_color::{ChromaFormat, ConvertError, Range, Rect};
use xmf_media::{Colors, Error, Picture, VideoCodec, VideoDecoder};

use crate::decode_error::{ERROR_ARGUMENT, ERROR_INTERNAL, ERROR_UNSUPPORTED};
use crate::guard;
use crate::media_error::decode_code;
use crate::webm_types::checked_size;

/// Returns the codec that has this number in `XmfVideoCodec`, or `None` if this library cannot decode it.
fn codec_from_c(codec: u32) -> Option<VideoCodec> {
    let codec = match codec {
        1 => VideoCodec::Vp8,
        2 => VideoCodec::Vp9,
        3 => VideoCodec::Av1,
        10 => VideoCodec::H264,
        _ => return None,
    };
    codec.is_supported().then_some(codec)
}

/// Returns a range as in `XmfVideoFrame` and `XmfWebMTrackInfo`.
pub(crate) fn range_to_c(range: Option<Range>) -> u32 {
    match range {
        None => 0,
        Some(Range::Studio) => 1,
        Some(Range::Full) => 2,
    }
}

/// Returns `None` if the arguments are not valid.
fn colors_from_c(matrix: u32, range: u32) -> Option<Colors> {
    let range = match range {
        // This is what `XmfWebMTrackInfo` has when a file does not tell the colors.
        0 if matrix == 0 => return Some(Colors::UNKNOWN),
        0 => None,
        1 => Some(Range::Studio),
        2 => Some(Range::Full),
        _ => return None,
    };
    Some(Colors { matrix, range })
}

/// Decoded picture.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct XmfVideoFrame {
    pub struct_size: u32,
    pub width: u32,
    pub height: u32,
    pub bit_depth: u32,
    pub chroma_format: u32,
    pub color_matrix: u32,
    pub color_range: u32,
    pub reserved: u32,
    pub time: u64,
    pub planes: [*const u8; 3],
    pub strides: [usize; 3],
    pub alpha: *const u8,
    pub alpha_stride: usize,
}

impl XmfVideoFrame {
    /// The samples stay in the memory of the decoder. They are valid until it changes.
    fn new(picture: &Picture<'_>, struct_size: u32) -> Self {
        let mut planes = picture.planes.map(|plane| plane.data.as_ptr());
        let mut strides = picture.planes.map(|plane| plane.stride);
        if picture.chroma == ChromaFormat::Monochrome {
            planes[1..].fill(ptr::null());
            strides[1..].fill(0);
        }
        Self {
            struct_size,
            width: picture.width,
            height: picture.height,
            bit_depth: picture.bit_depth.into(),
            chroma_format: match picture.chroma {
                ChromaFormat::Monochrome => 0,
                ChromaFormat::I420 => 1,
                ChromaFormat::I422 => 2,
                ChromaFormat::I440 => 3,
                ChromaFormat::I444 => 4,
            },
            color_matrix: picture.colors.matrix,
            color_range: range_to_c(picture.colors.range),
            reserved: 0,
            time: picture.time_ns,
            planes,
            strides,
            alpha: picture.alpha.map_or(ptr::null(), |plane| plane.data.as_ptr()),
            alpha_stride: picture.alpha.map_or(0, |plane| plane.stride),
        }
    }
}

/// Part of an image, in pixels.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct XmfArea {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl From<XmfArea> for Rect {
    fn from(area: XmfArea) -> Self {
        Self {
            x: to_usize(area.x),
            y: to_usize(area.y),
            width: to_usize(area.width),
            height: to_usize(area.height),
        }
    }
}

pub(crate) const YUV_I420: u32 = 1;

/// Samples of a 4:2:0 picture.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct XmfYuvPlanes {
    pub struct_size: u32,
    pub format: u32,
    pub width: u32,
    pub height: u32,
    pub planes: [*const u8; 3],
    pub strides: [usize; 3],
}

/// Sizes are at most 2^32 - 1, and a processor with smaller ones cannot have such an image.
pub(crate) fn to_usize(value: u32) -> usize {
    usize::try_from(value).unwrap_or(usize::MAX)
}

/// Number of bytes of some rows. The last one can end before the stride does. `None` if there are none, if they overlap, or if they
/// cannot be in memory.
pub(crate) fn rows_len(row: usize, rows: u32, stride: usize) -> Option<usize> {
    if row == 0 || stride < row {
        return None;
    }
    let len = to_usize(rows.checked_sub(1)?).checked_mul(stride)?.checked_add(row)?;
    isize::try_from(len).is_ok().then_some(len)
}

/// Makes a slice of the rows of an image with 4 bytes per pixel. `None` if an argument is not valid.
///
/// # Safety
///
/// `bgra` must be null or writable for `height` rows with a row every `stride` bytes, during `'a`.
pub(crate) unsafe fn pixels_from_c<'a>(bgra: *mut u8, width: u32, height: u32, stride: usize) -> Option<&'a mut [u8]> {
    let len = rows_len(to_usize(width).checked_mul(Picture::BYTES_PER_PIXEL)?, height, stride)?;
    // SAFETY: The caller guarantees this, as the pointer is not null.
    (!bgra.is_null()).then(|| unsafe { slice::from_raw_parts_mut(bgra, len) })
}

/// Makes a slice of elements. Without any, the pointer can be null. `None` if an argument is not valid.
///
/// # Safety
///
/// `data` must be null or readable for `count` elements, during `'a`.
pub(crate) unsafe fn elements_from_c<'a, T>(data: *const T, count: usize) -> Option<&'a [T]> {
    if count == 0 {
        return Some(&[]);
    }
    let is_possible = count <= isize::MAX.unsigned_abs() / size_of::<T>();
    // SAFETY: The caller guarantees this, as the pointer is not null.
    (!data.is_null() && is_possible).then(|| unsafe { slice::from_raw_parts(data, count) })
}

/// Decodes video.
#[derive(Debug)]
pub struct XmfVideoDecoder(VideoDecoder);

impl XmfVideoDecoder {
    #[cfg(feature = "h264")]
    pub(crate) fn decoder(&self) -> &VideoDecoder {
        &self.0
    }
}

/// Runs `body` with the decoder. Returns what it returns, or an error.
///
/// # Safety
///
/// `decoder` must be null or a decoder that nothing else uses during the call.
unsafe fn with(decoder: *mut XmfVideoDecoder, body: impl FnOnce(&mut VideoDecoder) -> Result<c_int, c_int>) -> c_int {
    // SAFETY: Same contract.
    let Some(decoder) = (unsafe { decoder.as_mut() }) else {
        return ERROR_ARGUMENT;
    };
    let decoder = &mut decoder.0;
    let result = guard(None, || Some(body(decoder)));
    result
        .unwrap_or_else(|| {
            // The decoder stopped in the middle of something, so it needs a new state.
            let _ = guard(Ok(()), || decoder.reset());
            Err(ERROR_INTERNAL)
        })
        .unwrap_or_else(|error| error)
}

/// Makes a slice from the arguments of a function. An empty one can have a null pointer.
///
/// # Safety
///
/// `data` must be null or readable for `size` bytes, during `'a`.
pub(crate) unsafe fn bytes_from_c<'a>(data: *const u8, size: usize) -> Option<&'a [u8]> {
    if size == 0 {
        Some(&[])
    } else if data.is_null() || isize::try_from(size).is_err() {
        None
    } else {
        // SAFETY: The caller guarantees this, as the pointer is not null.
        Some(unsafe { slice::from_raw_parts(data, size) })
    }
}

/// Creates a decoder, or returns null if there is no such codec.
#[no_mangle]
pub extern "C" fn XmfVideoDecoder_New(codec: u32, threads: u32) -> *mut XmfVideoDecoder {
    guard(ptr::null_mut(), || {
        let threads = usize::try_from(threads).unwrap_or(usize::MAX);
        let decoder = codec_from_c(codec).map(|codec| XmfVideoDecoder(VideoDecoder::new(codec, threads)));
        decoder.map_or(ptr::null_mut(), |decoder| Box::into_raw(Box::new(decoder)))
    })
}

/// Frees a decoder.
///
/// # Safety
///
/// `decoder` must be null or come from [`XmfVideoDecoder_New`]. It cannot be used any more.
#[no_mangle]
pub unsafe extern "C" fn XmfVideoDecoder_Free(decoder: *mut XmfVideoDecoder) {
    if !decoder.is_null() {
        guard((), || {
            // SAFETY: The caller gives back the box that `XmfVideoDecoder_New` returned.
            drop(unsafe { Box::from_raw(decoder) });
        });
    }
}

/// Gives the private data of the track, which only H.264 needs. Returns 0 or an error.
///
/// # Safety
///
/// `decoder` must be null or valid, and not be in use elsewhere. `data` must be null or readable for `size` bytes.
#[no_mangle]
pub unsafe extern "C" fn XmfVideoDecoder_SetCodecPrivate(
    decoder: *mut XmfVideoDecoder,
    data: *const u8,
    size: usize,
) -> c_int {
    let body = |decoder: &mut VideoDecoder| {
        // SAFETY: Same contract.
        let data = unsafe { bytes_from_c(data, size) }.ok_or(ERROR_ARGUMENT)?;
        decoder.set_codec_private(data).map(|()| 0).map_err(decode_code)
    };
    // SAFETY: Same contract.
    unsafe { with(decoder, body) }
}

/// Gives the colors of the file, for a stream that does not tell its own. Returns 0 or an error.
///
/// # Safety
///
/// `decoder` must be null or valid, and not be in use elsewhere.
#[no_mangle]
pub unsafe extern "C" fn XmfVideoDecoder_SetColors(decoder: *mut XmfVideoDecoder, matrix: u32, range: u32) -> c_int {
    let body = |decoder: &mut VideoDecoder| {
        decoder.set_colors(colors_from_c(matrix, range).ok_or(ERROR_ARGUMENT)?);
        Ok(0)
    };
    // SAFETY: Same contract.
    unsafe { with(decoder, body) }
}

/// Decodes a packet. Returns 0 or an error.
///
/// # Safety
///
/// `decoder` must be null or valid, and not be in use elsewhere. `data` must be null or readable for `size` bytes.
#[no_mangle]
pub unsafe extern "C" fn XmfVideoDecoder_Decode(
    decoder: *mut XmfVideoDecoder,
    data: *const u8,
    size: usize,
    time: u64,
) -> c_int {
    let body = |decoder: &mut VideoDecoder| {
        // SAFETY: Same contract.
        let packet = unsafe { bytes_from_c(data, size) }.filter(|packet| !packet.is_empty());
        let packet = packet.ok_or(ERROR_ARGUMENT)?;
        decoder.decode(packet, time).map(|()| 0).map_err(decode_code)
    };
    // SAFETY: Same contract.
    unsafe { with(decoder, body) }
}

/// Decodes a packet with its transparency, which can be null for an opaque picture. Returns 0 or an error.
///
/// # Safety
///
/// `decoder` must be null or valid, and not be in use elsewhere. `data` must be null or readable for `size` bytes, and `alpha`
/// must be null or readable for `alpha_size` bytes.
#[no_mangle]
pub unsafe extern "C" fn XmfVideoDecoder_DecodeWithAlpha(
    decoder: *mut XmfVideoDecoder,
    data: *const u8,
    size: usize,
    alpha: *const u8,
    alpha_size: usize,
    time: u64,
) -> c_int {
    if alpha_size == 0 {
        // SAFETY: Same contract.
        return unsafe { XmfVideoDecoder_Decode(decoder, data, size, time) };
    }
    let body = |decoder: &mut VideoDecoder| {
        // SAFETY: Same contract.
        let packet = unsafe { bytes_from_c(data, size) }.filter(|packet| !packet.is_empty());
        // SAFETY: Same contract.
        let alpha = unsafe { bytes_from_c(alpha, alpha_size) };
        let (packet, alpha) = packet.zip(alpha).ok_or(ERROR_ARGUMENT)?;
        decoder
            .decode_with_alpha(packet, alpha, time)
            .map(|()| 0)
            .map_err(decode_code)
    };
    // SAFETY: Same contract.
    unsafe { with(decoder, body) }
}

/// Gets the next picture. Returns 1, 0 if there is none, or an error.
///
/// # Safety
///
/// `decoder` must be null or valid, and not be in use elsewhere. `frame` must be null or writable for the size at its start.
#[no_mangle]
pub unsafe extern "C" fn XmfVideoDecoder_NextFrame(decoder: *mut XmfVideoDecoder, frame: *mut XmfVideoFrame) -> c_int {
    // SAFETY: Same contract.
    let Some(struct_size) = (unsafe { checked_size(frame) }) else {
        return ERROR_ARGUMENT;
    };
    let body = |decoder: &mut VideoDecoder| {
        let Some(picture) = decoder.next_picture() else {
            return Ok(0);
        };
        // SAFETY: It has room for the structure.
        unsafe { frame.write(XmfVideoFrame::new(&picture, struct_size)) };
        Ok(1)
    };
    // SAFETY: Same contract.
    unsafe { with(decoder, body) }
}

/// Makes the last pictures ready, at the end of a file. Returns 0 or an error.
///
/// # Safety
///
/// `decoder` must be null or valid, and not be in use elsewhere.
#[no_mangle]
pub unsafe extern "C" fn XmfVideoDecoder_Flush(decoder: *mut XmfVideoDecoder) -> c_int {
    let body = |decoder: &mut VideoDecoder| {
        decoder.flush();
        Ok(0)
    };
    // SAFETY: Same contract.
    unsafe { with(decoder, body) }
}

/// Forgets all the pictures, before a packet from another place of the file. Returns 0 or an error.
///
/// # Safety
///
/// `decoder` must be null or valid, and not be in use elsewhere.
#[no_mangle]
pub unsafe extern "C" fn XmfVideoDecoder_Reset(decoder: *mut XmfVideoDecoder) -> c_int {
    // SAFETY: Same contract.
    unsafe { with(decoder, |decoder| decoder.reset().map(|()| 0).map_err(decode_code)) }
}

/// Converts the picture that [`XmfVideoDecoder_NextFrame`] gave last. Returns 0 or an error.
///
/// # Safety
///
/// `decoder` must be null or valid, and not be in use elsewhere. `bgra` must be null or writable for `height` rows, with a
/// row every `stride` bytes.
#[no_mangle]
pub unsafe extern "C" fn XmfVideoDecoder_ToBgra(
    decoder: *mut XmfVideoDecoder,
    bgra: *mut u8,
    width: u32,
    height: u32,
    stride: u32,
) -> c_int {
    let body = |decoder: &mut VideoDecoder| {
        let picture = decoder.picture().ok_or(ERROR_ARGUMENT)?;
        let row = u64::from(width) * 4;
        if bgra.is_null() || (picture.width, picture.height) != (width, height) || u64::from(stride) < row {
            return Err(ERROR_ARGUMENT);
        }
        // The last row can end before the stride does. A picture has at least one row.
        let len = (u64::from(height) - 1) * u64::from(stride) + row;
        let len = usize::try_from(len).ok().filter(|len| isize::try_from(*len).is_ok());
        let (Some(len), Ok(stride)) = (len, usize::try_from(stride)) else {
            return Err(ERROR_ARGUMENT);
        };
        // SAFETY: The caller guarantees this, as the pointer is not null.
        let bgra = unsafe { slice::from_raw_parts_mut(bgra, len) };
        picture.to_bgra(bgra, stride).map(|()| 0).map_err(convert_code)
    };
    // SAFETY: Same contract.
    unsafe { with(decoder, body) }
}

fn convert_code(error: Error) -> c_int {
    match error {
        Error::UnsupportedColors | Error::Convert(ConvertError::UnsupportedFormat { .. }) => ERROR_UNSUPPORTED,
        _ => ERROR_ARGUMENT,
    }
}

/// Side of the blocks for [`MAX_COVERAGE`].
const BLOCK: usize = 16;
/// How many times areas can cover the blocks of an image. This bounds the time of a call, since they can come from a damaged message.
const MAX_COVERAGE: usize = 4;

/// Cuts an area at the edges of an image of this size. It can become empty.
fn cut(area: XmfArea, width: u32, height: u32) -> Rect {
    let (x, y) = (area.x.min(width), area.y.min(height));
    Rect::from(XmfArea {
        x,
        y,
        width: area.width.min(width - x),
        height: area.height.min(height - y),
    })
}

/// Converts areas of the picture that [`XmfVideoDecoder_NextFrame`] gave last. Returns 0 or an error.
///
/// # Safety
///
/// `decoder` must be null or valid, and not be in use elsewhere. `bgra` must be null or writable for `height` rows, with a
/// row every `stride` bytes, and `areas` must be null or readable for `area_count` areas.
#[no_mangle]
pub unsafe extern "C" fn XmfVideoDecoder_ToBgraAreas(
    decoder: *mut XmfVideoDecoder,
    bgra: *mut u8,
    width: u32,
    height: u32,
    stride: u32,
    areas: *const XmfArea,
    area_count: usize,
) -> c_int {
    let body = |decoder: &mut VideoDecoder| {
        let picture = decoder.picture().ok_or(ERROR_ARGUMENT)?;
        let stride = to_usize(stride);
        // SAFETY: Same contract.
        let bgra = unsafe { pixels_from_c(bgra, width, height, stride) }.ok_or(ERROR_ARGUMENT)?;
        // SAFETY: Same contract.
        let areas = unsafe { elements_from_c(areas, area_count) }.ok_or(ERROR_ARGUMENT)?;
        let areas = || {
            let (width, height) = (width.min(picture.width), height.min(picture.height));
            let areas = areas.iter().map(move |area| cut(*area, width, height));
            areas.filter(|area| area.width > 0 && area.height > 0)
        };
        let blocks = |start: usize, len: usize| (start + len - 1) / BLOCK - start / BLOCK + 1;
        let covered = areas().fold(0usize, |covered, area| {
            covered.saturating_add(blocks(area.x, area.width) * blocks(area.y, area.height))
        });
        let limit = to_usize(width)
            .div_ceil(BLOCK)
            .saturating_mul(to_usize(height).div_ceil(BLOCK));
        if covered > limit.saturating_mul(MAX_COVERAGE) {
            return Err(ERROR_ARGUMENT);
        }
        // The first one fails if the colors are not supported, before anything is written.
        for area in areas() {
            picture.to_bgra_area(bgra, stride, area).map_err(convert_code)?;
        }
        Ok(0)
    };
    // SAFETY: Same contract.
    unsafe { with(decoder, body) }
}

/// Makes H.264 give each picture right after its packet. Returns 0 or an error.
///
/// # Safety
///
/// `decoder` must be null or valid, and not be in use elsewhere.
#[no_mangle]
pub unsafe extern "C" fn XmfVideoDecoder_SetLowDelay(decoder: *mut XmfVideoDecoder, enabled: u32) -> c_int {
    let body = |decoder: &mut VideoDecoder| decoder.set_low_delay(enabled != 0).map(|()| 0).map_err(decode_code);
    // SAFETY: Same contract.
    unsafe { with(decoder, body) }
}

/// Gets the samples of the last picture, with those that the stream hides. Returns 0 or an error.
///
/// # Safety
///
/// `decoder` must be null or valid, and not be in use elsewhere. `planes` must be null or writable for the size at its start.
#[no_mangle]
pub unsafe extern "C" fn XmfVideoDecoder_GetCodedPlanes(
    decoder: *mut XmfVideoDecoder,
    planes: *mut XmfYuvPlanes,
) -> c_int {
    // SAFETY: Same contract.
    let Some(struct_size) = (unsafe { checked_size(planes) }) else {
        return ERROR_ARGUMENT;
    };
    let body = |decoder: &mut VideoDecoder| {
        if decoder.codec() != VideoCodec::H264 {
            return Err(ERROR_UNSUPPORTED);
        }
        let picture = decoder.coded_picture().ok_or(ERROR_ARGUMENT)?;
        let coded = XmfYuvPlanes {
            struct_size,
            format: YUV_I420,
            width: picture.width,
            height: picture.height,
            planes: picture.planes.map(|plane| plane.data.as_ptr()),
            strides: picture.planes.map(|plane| plane.stride),
        };
        // SAFETY: It has room for the structure.
        unsafe { planes.write(coded) };
        Ok(0)
    };
    // SAFETY: Same contract.
    unsafe { with(decoder, body) }
}
