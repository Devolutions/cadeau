//! See `XmfAudioDecoder.h`.

use core::ffi::c_int;
use core::{ptr, slice};

use xmf_media::{AudioCodec, AudioDecoder, AudioSample, Sound};

use crate::decode_error::{ERROR_ARGUMENT, ERROR_INTERNAL, ERROR_UNSUPPORTED};
use crate::guard;
use crate::media_error::decode_code;
use crate::video_decoder::bytes_from_c;

/// Decodes the sound of any codec.
#[derive(Debug)]
pub struct XmfAudioDecoder(AudioDecoder);

/// Returns the codec that has this number in `XmfAudioCodec`.
fn codec_from_c(codec: u32) -> Option<AudioCodec> {
    match codec {
        4 => Some(AudioCodec::Opus),
        5 => Some(AudioCodec::Vorbis),
        _ => None,
    }
}

/// Runs `body` with the decoder. Returns what it returns, or an error.
///
/// # Safety
///
/// `decoder` must be null or a decoder that nothing else uses during the call.
unsafe fn with(decoder: *mut XmfAudioDecoder, body: impl FnOnce(&mut AudioDecoder) -> Result<c_int, c_int>) -> c_int {
    guard(ERROR_INTERNAL, || {
        // SAFETY: Same contract.
        let decoder = unsafe { decoder.as_mut() }.ok_or(ERROR_ARGUMENT);
        decoder
            .and_then(|decoder| body(&mut decoder.0))
            .unwrap_or_else(|error| error)
    })
}

/// Creates a decoder. Returns null after an error.
///
/// # Safety
///
/// `codec_private` must be null or readable for `size` bytes. `error` must be null or writable.
#[no_mangle]
pub unsafe extern "C" fn XmfAudioDecoder_New(
    codec: u32,
    codec_private: *const u8,
    size: usize,
    codec_delay: u64,
    error: *mut c_int,
) -> *mut XmfAudioDecoder {
    let result = guard(Err(ERROR_INTERNAL), || {
        let codec = codec_from_c(codec).ok_or(ERROR_UNSUPPORTED)?;
        // SAFETY: Same contract.
        let codec_private = unsafe { bytes_from_c(codec_private, size) }.ok_or(ERROR_ARGUMENT)?;
        let decoder = AudioDecoder::new(codec, codec_private, codec_delay).map_err(decode_code)?;
        Ok(Box::into_raw(Box::new(XmfAudioDecoder(decoder))))
    });
    let (decoder, code) = match result {
        Ok(decoder) => (decoder, 0),
        Err(code) => (ptr::null_mut(), code),
    };
    if !error.is_null() {
        // SAFETY: The caller guarantees that it is writable.
        unsafe { error.write(code) };
    }
    decoder
}

/// Frees a decoder.
///
/// # Safety
///
/// `decoder` must be null or come from [`XmfAudioDecoder_New`]. It cannot be used any more.
#[no_mangle]
pub unsafe extern "C" fn XmfAudioDecoder_Free(decoder: *mut XmfAudioDecoder) {
    if !decoder.is_null() {
        guard((), || {
            // SAFETY: The caller gives back the box that `XmfAudioDecoder_New` returned.
            drop(unsafe { Box::from_raw(decoder) });
        });
    }
}

/// Gets the format of the sound. Returns 0 or an error.
///
/// # Safety
///
/// `decoder` must be null or valid, and not be in use elsewhere. The other pointers must be null or writable.
#[no_mangle]
pub unsafe extern "C" fn XmfAudioDecoder_GetFormat(
    decoder: *mut XmfAudioDecoder,
    sample_rate: *mut u32,
    channels: *mut u32,
    max_packet_length: *mut u32,
) -> c_int {
    let body = |decoder: &mut AudioDecoder| {
        let [count, max_packet_len] = [decoder.channels(), decoder.max_packet_len()].map(u32::try_from);
        let count = count.map_err(|_| ERROR_INTERNAL)?;
        let max_packet_len = max_packet_len.map_err(|_| ERROR_INTERNAL)?;
        for (out, value) in [
            (sample_rate, decoder.sample_rate()),
            (channels, count),
            (max_packet_length, max_packet_len),
        ] {
            if !out.is_null() {
                // SAFETY: The caller guarantees that it is writable.
                unsafe { out.write(value) };
            }
        }
        Ok(0)
    };
    // SAFETY: Same contract.
    unsafe { with(decoder, body) }
}

/// Calls `body` with the packet and the room for its samples. Returns the number of samples of each channel, or an error.
///
/// `limits` has the most samples of a packet for each channel, and the number of channels.
///
/// # Safety
///
/// `data` must be null or readable for `size` bytes. `samples` must be null or writable for `capacity` samples of each channel.
/// `start` must be null or writable.
pub(crate) unsafe fn decode_from_c<S>(
    limits: (usize, usize),
    data: *const u8,
    size: usize,
    samples: *mut S,
    capacity: u32,
    start: *mut u64,
    body: impl FnOnce(&[u8], &mut [S]) -> Result<Sound, c_int>,
) -> Result<c_int, c_int> {
    // SAFETY: Same contract.
    let packet = unsafe { bytes_from_c(data, size) }.ok_or(ERROR_ARGUMENT)?;
    if samples.is_null() {
        return Err(ERROR_ARGUMENT);
    }
    let (max_packet_len, channels) = limits;
    // No packet needs more room.
    let capacity = usize::try_from(capacity).map_or(max_packet_len, |capacity| capacity.min(max_packet_len));
    // SAFETY: The caller guarantees this, as the pointer is not null.
    let out = unsafe { slice::from_raw_parts_mut(samples, capacity * channels) };
    let sound = body(packet, out)?;
    if !start.is_null() {
        // SAFETY: The caller guarantees that it is writable.
        unsafe { start.write(sound.start_ns) };
    }
    c_int::try_from(sound.len).map_err(|_| ERROR_INTERNAL)
}

/// Decodes a packet. Returns the number of samples of each channel, or an error.
///
/// # Safety
///
/// Same contract as [`XmfAudioDecoder_Decode`].
#[allow(clippy::too_many_arguments)] // They are those of the C function.
unsafe fn decode<S: AudioSample>(
    decoder: *mut XmfAudioDecoder,
    data: *const u8,
    size: usize,
    time: u64,
    discard_padding: i64,
    samples: *mut S,
    capacity: u32,
    start: *mut u64,
) -> c_int {
    let body = |decoder: &mut AudioDecoder| {
        let limits = (decoder.max_packet_len(), decoder.channels());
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

/// Decodes a packet to 16-bit samples. Returns the number of samples of each channel, or an error.
///
/// # Safety
///
/// `decoder` must be null or valid, and not be in use elsewhere. `data` must be null or readable for `size` bytes. `samples`
/// must be null or writable for `capacity` samples of each channel. `start` must be null or writable.
#[no_mangle]
pub unsafe extern "C" fn XmfAudioDecoder_Decode(
    decoder: *mut XmfAudioDecoder,
    data: *const u8,
    size: usize,
    time: u64,
    discard_padding: i64,
    samples: *mut i16,
    capacity: u32,
    start: *mut u64,
) -> c_int {
    // SAFETY: Same contract.
    unsafe { decode(decoder, data, size, time, discard_padding, samples, capacity, start) }
}

/// Decodes a packet to floating-point samples. Returns the number of samples of each channel, or an error.
///
/// # Safety
///
/// Same contract as [`XmfAudioDecoder_Decode`].
#[no_mangle]
pub unsafe extern "C" fn XmfAudioDecoder_DecodeFloat(
    decoder: *mut XmfAudioDecoder,
    data: *const u8,
    size: usize,
    time: u64,
    discard_padding: i64,
    samples: *mut f32,
    capacity: u32,
    start: *mut u64,
) -> c_int {
    // SAFETY: Same contract.
    unsafe { decode(decoder, data, size, time, discard_padding, samples, capacity, start) }
}

/// Forgets the previous packets, before one from another place of the file. Returns 0 or an error.
///
/// # Safety
///
/// `decoder` must be null or valid, and not be in use elsewhere.
#[no_mangle]
pub unsafe extern "C" fn XmfAudioDecoder_Reset(decoder: *mut XmfAudioDecoder) -> c_int {
    let body = |decoder: &mut AudioDecoder| {
        decoder.reset();
        Ok(0)
    };
    // SAFETY: Same contract.
    unsafe { with(decoder, body) }
}
