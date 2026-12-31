use core::ffi::{c_int, c_uint};
use core::{ptr, slice};

use crate::guard;
use crate::vpx::{codec_error, codec_type, CodecResult, XmfVpxImage};

/// `XmfVpxDecoderErrorCode`.
mod error_code {
    use core::ffi::c_int;

    pub(super) const NO_ERROR: c_int = 0;
    pub(super) const MEMORY_ERROR: c_int = 1;
    pub(super) const NO_FRAME_AVAILABLE: c_int = 4;
    pub(super) const VPX_ERROR: c_int = 5;
}

/// Settings of a decoder.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct XmfVpxDecoderConfig {
    /// Maximum number of threads. 0 is the same as 1.
    pub threads: u32,
    /// Not used: the stream tells the size.
    pub w: u32,
    /// Not used: the stream tells the size.
    pub h: u32,
    /// `XmfVpxCodecType`.
    pub codec: c_int,
}

/// Result of the last call to a decoder.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct XmfVpxDecoderError {
    /// `XmfVpxDecoderErrorCode`.
    pub code: c_int,
    /// The last `vpx_codec_err_t`. It tells the reason if `code` is `VPX_ERROR`.
    pub vpx_error_code: c_int,
}

/// A VP8 or VP9 decoder.
#[derive(Debug)]
pub struct XmfVpxDecoder {
    codec: Codec,
    /// Whether a key frame started, even if the rest of it is damaged. Some errors depend on this.
    has_key_frame: bool,
    last_error: XmfVpxDecoderError,
}

#[derive(Debug)]
enum Codec {
    Vp8(Box<xmf_vp8::Decoder>),
    Vp9(Box<xmf_vp9::Decoder>),
}

/// Largest number of pixels of a picture: just above 16383x16383, the largest size of VP8.
///
/// The default limit of the crates is lower than the size of the largest recordings.
const MAX_FRAME_PIXELS: u64 = 1 << 28;

fn vp8_config(config: XmfVpxDecoderConfig) -> xmf_vp8::DecoderConfig {
    xmf_vp8::DecoderConfig {
        threads: config.threads,
        max_frame_pixels: MAX_FRAME_PIXELS,
    }
}

fn vp9_config(config: XmfVpxDecoderConfig) -> xmf_vp9::DecoderConfig {
    xmf_vp9::DecoderConfig {
        threads: usize::try_from(config.threads).unwrap_or(usize::MAX),
        max_frame_pixels: MAX_FRAME_PIXELS,
    }
}

impl Codec {
    fn new(config: XmfVpxDecoderConfig) -> Self {
        if config.codec == codec_type::VP8 {
            Self::Vp8(Box::new(xmf_vp8::Decoder::new(vp8_config(config))))
        } else {
            Self::Vp9(Box::new(xmf_vp9::Decoder::new(vp9_config(config))))
        }
    }

    fn next_image(&mut self) -> Option<XmfVpxImage> {
        match self {
            Self::Vp8(decoder) => decoder.next_frame().map(XmfVpxImage::from_vp8),
            Self::Vp9(decoder) => decoder.next_frame().map(XmfVpxImage::from_vp9),
        }
    }
}

impl XmfVpxDecoder {
    fn decode(&mut self, packet: &[u8]) -> CodecResult<()> {
        /// Size of the start of a key frame. libvpx does not look at shorter packets before the first key frame.
        const KEY_FRAME_START: usize = 10;

        let has_key_frame = self.has_key_frame;
        let result = match &mut self.codec {
            Codec::Vp8(decoder) => decoder.decode(packet).map_err(|error| vp8_error(&error, has_key_frame)),
            Codec::Vp9(decoder) => decoder.decode(packet).map_err(|error| vp9_error(&error, has_key_frame)),
        };
        if result.is_err() && !has_key_frame && packet.len() < KEY_FRAME_START {
            return Err(codec_error::UNSUP_BITSTREAM);
        }
        if matches!(
            result,
            Ok(()) | Err(codec_error::CORRUPT_FRAME | codec_error::MEM_ERROR)
        ) {
            self.has_key_frame = true;
        }
        result
    }
}

fn vp8_error(error: &xmf_vp8::DecodeError, has_key_frame: bool) -> c_int {
    use xmf_vp8::DecodeError;

    match error {
        DecodeError::EmptyPacket => codec_error::INVALID_PARAM,
        DecodeError::KeyFrameRequired if has_key_frame => codec_error::ERROR,
        DecodeError::Unsupported(_) | DecodeError::KeyFrameRequired => codec_error::UNSUP_BITSTREAM,
        DecodeError::Corrupt(_) => codec_error::CORRUPT_FRAME,
        DecodeError::FrameTooLarge { .. } | DecodeError::OutOfMemory => codec_error::MEM_ERROR,
        _ => codec_error::ERROR,
    }
}

fn vp9_error(error: &xmf_vp9::DecodeError, has_key_frame: bool) -> c_int {
    use xmf_vp9::DecodeError;

    match error {
        DecodeError::EmptyPacket => codec_error::INVALID_PARAM,
        DecodeError::KeyFrameRequired if !has_key_frame => codec_error::ERROR,
        DecodeError::Unsupported(_) => codec_error::UNSUP_BITSTREAM,
        DecodeError::Corrupt(_) | DecodeError::KeyFrameRequired => codec_error::CORRUPT_FRAME,
        DecodeError::FrameTooLarge { .. } | DecodeError::OutOfMemory => codec_error::MEM_ERROR,
        _ => codec_error::ERROR,
    }
}

/// Runs `body` with the decoder, or returns `error` if `decoder` is null.
///
/// # Safety
///
/// `decoder` must be null or a decoder that nothing else uses during the call.
unsafe fn with<T: Copy>(decoder: *mut XmfVpxDecoder, error: T, body: impl FnOnce(&mut XmfVpxDecoder) -> T) -> T {
    guard(error, || {
        // SAFETY: Same contract.
        unsafe { decoder.as_mut() }.map_or(error, body)
    })
}

/// Creates a decoder. Any codec that is not VP8 is VP9.
#[no_mangle]
pub extern "C" fn XmfVpxDecoder_Create(config: XmfVpxDecoderConfig) -> *mut XmfVpxDecoder {
    guard(ptr::null_mut(), || {
        Box::into_raw(Box::new(XmfVpxDecoder {
            codec: Codec::new(config),
            has_key_frame: false,
            last_error: XmfVpxDecoderError {
                code: error_code::NO_ERROR,
                vpx_error_code: codec_error::OK,
            },
        }))
    })
}

/// Decodes a packet. Returns 0, or -1 if it is invalid: see [`XmfVpxDecoder_GetLastError`].
///
/// This releases the samples of the previous images.
///
/// # Safety
///
/// `decoder` must be null or a valid decoder. `data` must be null or readable for `size` bytes.
#[no_mangle]
pub unsafe extern "C" fn XmfVpxDecoder_Decode(decoder: *mut XmfVpxDecoder, data: *const u8, size: c_uint) -> c_int {
    let body = |decoder: &mut XmfVpxDecoder| {
        let Ok(size @ 1..) = usize::try_from(size) else {
            return -1;
        };
        if data.is_null() {
            return -1;
        }
        // SAFETY: The caller guarantees this, as the pointer is not null.
        let packet = unsafe { slice::from_raw_parts(data, size) };
        match guard(Err(codec_error::ERROR), || decoder.decode(packet)) {
            Ok(()) => {
                decoder.last_error.code = error_code::NO_ERROR;
                0
            }
            Err(error) => {
                decoder.last_error = XmfVpxDecoderError {
                    code: error_code::VPX_ERROR,
                    vpx_error_code: error,
                };
                -1
            }
        }
    };
    // SAFETY: Same contract.
    unsafe { with(decoder, -1, body) }
}

/// Returns the image of the last packet, which must be released with [`XmfVpxImage_Destroy`](crate::XmfVpxImage_Destroy).
///
/// Returns null if the packet has no image to show, or if it was already returned.
///
/// # Safety
///
/// `decoder` must be null or a valid decoder.
#[no_mangle]
pub unsafe extern "C" fn XmfVpxDecoder_GetNextFrame(decoder: *mut XmfVpxDecoder) -> *mut XmfVpxImage {
    let body = |decoder: &mut XmfVpxDecoder| match decoder.codec.next_image() {
        Some(image) => {
            decoder.last_error.code = error_code::NO_ERROR;
            image.into_raw()
        }
        None => {
            decoder.last_error.code = error_code::NO_FRAME_AVAILABLE;
            ptr::null_mut()
        }
    };
    // SAFETY: Same contract.
    unsafe { with(decoder, ptr::null_mut(), body) }
}

/// Returns the result of the last call.
///
/// # Safety
///
/// `decoder` must be null or a valid decoder.
#[no_mangle]
pub unsafe extern "C" fn XmfVpxDecoder_GetLastError(decoder: *mut XmfVpxDecoder) -> XmfVpxDecoderError {
    const NO_DECODER: XmfVpxDecoderError = XmfVpxDecoderError {
        code: error_code::MEMORY_ERROR,
        vpx_error_code: codec_error::OK,
    };
    // SAFETY: Same contract.
    unsafe { with(decoder, NO_DECODER, |decoder| decoder.last_error) }
}

/// Releases a decoder, and the samples of its images.
///
/// # Safety
///
/// `decoder` must be null or a valid decoder, and must not be used again.
#[no_mangle]
pub unsafe extern "C" fn XmfVpxDecoder_Destroy(decoder: *mut XmfVpxDecoder) {
    guard((), || {
        if !decoder.is_null() {
            // SAFETY: `XmfVpxDecoder_Create` made this pointer, and the caller gives up its ownership.
            drop(unsafe { Box::from_raw(decoder) });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoders_have_the_threads_of_the_caller() {
        for (threads, expected) in [(0, 0), (1, 1), (4, 4), (100, 100)] {
            let config = XmfVpxDecoderConfig {
                threads,
                w: 0,
                h: 0,
                codec: 1,
            };
            assert_eq!(vp8_config(config).threads, threads);
            assert_eq!(vp9_config(config).threads, expected);
        }
    }
}
