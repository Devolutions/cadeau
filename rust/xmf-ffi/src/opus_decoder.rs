//! See `XmfOpusDecoder.h`.

use core::ffi::c_int;
use core::ptr;

use xmf_media::OpusDecoder;
use xmf_opus::{Channels, SampleRate, StreamHeader};

use crate::audio_decoder::decode_from_c;
use crate::decode_error::{ERROR_ARGUMENT, ERROR_INTERNAL};
use crate::guard;
use crate::media_error::decode_code;
use crate::video_decoder::bytes_from_c;

/// Decodes Opus sound.
#[derive(Debug)]
pub struct XmfOpusDecoder(OpusDecoder);

/// Runs `body` with the decoder. Returns what it returns, or an error.
///
/// # Safety
///
/// `decoder` must be null or a decoder that nothing else uses during the call.
unsafe fn with(decoder: *mut XmfOpusDecoder, body: impl FnOnce(&mut OpusDecoder) -> Result<c_int, c_int>) -> c_int {
    guard(ERROR_INTERNAL, || {
        // SAFETY: Same contract.
        let decoder = unsafe { decoder.as_mut() }.ok_or(ERROR_ARGUMENT);
        decoder
            .and_then(|decoder| body(&mut decoder.0))
            .unwrap_or_else(|error| error)
    })
}

fn to_rate(sample_rate: u32) -> Option<SampleRate> {
    match sample_rate {
        0 | 48_000 => Some(SampleRate::Hz48000),
        24_000 => Some(SampleRate::Hz24000),
        16_000 => Some(SampleRate::Hz16000),
        12_000 => Some(SampleRate::Hz12000),
        8_000 => Some(SampleRate::Hz8000),
        _ => None,
    }
}

/// Creates a decoder, or returns null if an argument is not valid.
///
/// # Safety
///
/// `codec_private` must be null or readable for `size` bytes.
#[no_mangle]
pub unsafe extern "C" fn XmfOpusDecoder_New(
    codec_private: *const u8,
    size: usize,
    sample_rate: u32,
    channels: u32,
) -> *mut XmfOpusDecoder {
    let new = || {
        // SAFETY: Same contract.
        let data = unsafe { bytes_from_c(codec_private, size) }?;
        let header = if data.is_empty() {
            None
        } else {
            Some(StreamHeader::parse(data)?)
        };
        let channels = match channels {
            0 => None,
            1 => Some(Channels::Mono),
            2 => Some(Channels::Stereo),
            _ => return None,
        };
        Some(XmfOpusDecoder(OpusDecoder::new(
            header,
            to_rate(sample_rate)?,
            channels,
        )))
    };
    guard(ptr::null_mut(), || {
        new().map_or(ptr::null_mut(), |decoder| Box::into_raw(Box::new(decoder)))
    })
}

/// Frees a decoder.
///
/// # Safety
///
/// `decoder` must be null or come from [`XmfOpusDecoder_New`]. It cannot be used any more.
#[no_mangle]
pub unsafe extern "C" fn XmfOpusDecoder_Free(decoder: *mut XmfOpusDecoder) {
    if !decoder.is_null() {
        guard((), || {
            // SAFETY: The caller gives back the box that `XmfOpusDecoder_New` returned.
            drop(unsafe { Box::from_raw(decoder) });
        });
    }
}

/// Decodes a packet. Returns the number of samples of each channel, or an error.
///
/// # Safety
///
/// `decoder` must be null or valid, and not be in use elsewhere. `data` must be null or readable for `size` bytes. `samples`
/// must be null or writable for `capacity` samples of each channel. `start` must be null or writable.
#[no_mangle]
pub unsafe extern "C" fn XmfOpusDecoder_Decode(
    decoder: *mut XmfOpusDecoder,
    data: *const u8,
    size: usize,
    time: u64,
    discard_padding: i64,
    samples: *mut i16,
    capacity: u32,
    start: *mut u64,
) -> c_int {
    let body = |decoder: &mut OpusDecoder| {
        let limits = (OpusDecoder::MAX_PACKET_LEN, decoder.channels());
        // SAFETY: Same contract.
        unsafe {
            decode_from_c(limits, data, size, samples, capacity, start, |packet, out| {
                decoder.decode(packet, time, discard_padding, out).map_err(decode_code)
            })
        }
    };
    // SAFETY: Same contract.
    unsafe { with(decoder, body) }
}

/// Forgets the previous packets, before one from another place of the file. Returns 0 or an error.
///
/// # Safety
///
/// `decoder` must be null or valid, and not be in use elsewhere.
#[no_mangle]
pub unsafe extern "C" fn XmfOpusDecoder_Reset(decoder: *mut XmfOpusDecoder) -> c_int {
    let body = |decoder: &mut OpusDecoder| {
        decoder.reset();
        Ok(0)
    };
    // SAFETY: Same contract.
    unsafe { with(decoder, body) }
}
