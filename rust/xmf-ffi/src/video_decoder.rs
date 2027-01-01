//! See `XmfVideoDecoder.h`.

use core::ffi::c_int;
use core::{ptr, slice};

use xmf_color::{ChromaFormat, ConvertError, Range};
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

/// Decodes video.
#[derive(Debug)]
pub struct XmfVideoDecoder(VideoDecoder);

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
        picture.to_bgra(bgra, stride).map(|()| 0).map_err(|error| match error {
            Error::UnsupportedColors | Error::Convert(ConvertError::UnsupportedFormat { .. }) => ERROR_UNSUPPORTED,
            _ => ERROR_ARGUMENT,
        })
    };
    // SAFETY: Same contract.
    unsafe { with(decoder, body) }
}
