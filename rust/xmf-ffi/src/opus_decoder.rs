//! See `XmfOpusDecoder.h`.

use core::ffi::c_int;
use core::{ptr, slice};

use xmf_opus::{Channels, DecodeError, Decoder, SampleRate, StreamHeader};

use crate::decode_error::{ERROR_ARGUMENT, ERROR_DAMAGED, ERROR_INTERNAL};
use crate::guard;
use crate::video_decoder::bytes_from_c;

const SECOND: u64 = 1_000_000_000;

/// WebM files round the times to 1 ms, so two times can be the same when they differ by a little more than half of it.
const TIME_PRECISION: u64 = 1_000_000;

/// Decodes Opus sound.
#[derive(Debug)]
pub struct XmfOpusDecoder {
    decoder: Decoder,
    /// Samples per second.
    rate: u64,
    channels: usize,
    /// Sound to remove from the start of the stream, in nanoseconds.
    delay: u64,
    /// Samples of each channel since the packet with a time of 0, if there was no hole.
    position: Option<u64>,
}

/// Sound of a packet.
struct Sound {
    /// Samples of each channel.
    len: usize,
    /// Time of the first sample, in nanoseconds.
    start: u64,
}

impl XmfOpusDecoder {
    fn new(header: Option<StreamHeader>, rate: SampleRate, channels: Option<Channels>) -> Self {
        let channels = channels
            .or_else(|| header.map(|header| header.channels))
            .unwrap_or(Channels::Stereo);
        let mut decoder = Decoder::new(rate, channels);
        decoder.set_gain(header.map_or(0, |header| header.gain));
        Self {
            decoder,
            rate: u64::try_from(rate.hertz()).unwrap_or(u64::MAX),
            channels: channels.count(),
            delay: header.map_or(0, |header| header.codec_delay_ns()),
            position: None,
        }
    }

    /// Returns the nearest number of samples.
    fn to_samples(&self, time: u64) -> u64 {
        let samples = (u128::from(time) * u128::from(self.rate) + u128::from(SECOND / 2)) / u128::from(SECOND);
        u64::try_from(samples).unwrap_or(u64::MAX)
    }

    fn to_time(&self, samples: u64) -> u64 {
        let time = u128::from(samples) * u128::from(SECOND) / u128::from(self.rate);
        u64::try_from(time).unwrap_or(u64::MAX)
    }

    /// Decodes a packet to the start of `out`, without what must be removed. `discard_padding` is as in WebM.
    fn decode(&mut self, packet: &[u8], time: u64, discard_padding: i64, out: &mut [i16]) -> Result<Sound, c_int> {
        let decoded = self.decoder.decode(packet, out).map_err(|error| match error {
            DecodeError::BufferTooSmall => ERROR_ARGUMENT,
            _ => ERROR_DAMAGED,
        });
        let len = match decoded {
            Ok(len) => len,
            Err(error) => {
                if error == ERROR_DAMAGED {
                    self.position = None;
                }
                return Err(error);
            }
        };
        let len_u64 = u64::try_from(len).unwrap_or(u64::MAX);

        // The times are rounded. As long as there is no hole, the number of samples since the start is more exact.
        let delay = self.to_samples(self.delay);
        let position = if time == 0 { Some(0) } else { self.position };
        let position = position.filter(|position| self.to_time(*position).abs_diff(time) <= TIME_PRECISION);
        self.position = position.map(|position| position.saturating_add(len_u64));
        let position = position.unwrap_or_else(|| self.to_samples(time));

        let too_early = delay.saturating_sub(position);
        let padding = self.to_samples(discard_padding.unsigned_abs());
        let (at_start, at_end) = if discard_padding < 0 {
            (padding, 0)
        } else {
            (0, padding)
        };
        let from = too_early.max(at_start).min(len_u64);
        let kept = (len_u64 - from).saturating_sub(at_end);
        let [from_index, kept] = [from, kept].map(|count| usize::try_from(count).unwrap_or(0));
        out.copy_within(from_index * self.channels..(from_index + kept) * self.channels, 0);
        Ok(Sound {
            len: kept,
            start: self.to_time(position.saturating_add(from).saturating_sub(delay)),
        })
    }
}

/// Runs `body` with the decoder. Returns what it returns, or an error.
///
/// # Safety
///
/// `decoder` must be null or a decoder that nothing else uses during the call.
unsafe fn with(decoder: *mut XmfOpusDecoder, body: impl FnOnce(&mut XmfOpusDecoder) -> Result<c_int, c_int>) -> c_int {
    guard(ERROR_INTERNAL, || {
        // SAFETY: Same contract.
        let decoder = unsafe { decoder.as_mut() }.ok_or(ERROR_ARGUMENT);
        decoder.and_then(body).unwrap_or_else(|error| error)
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
        Some(XmfOpusDecoder::new(header, to_rate(sample_rate)?, channels))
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
    /// Samples of the longest packet, 120 ms at 48 kHz. No packet needs more room.
    const MAX_LEN: u32 = 5760;

    let body = |decoder: &mut XmfOpusDecoder| {
        // SAFETY: Same contract.
        let packet = unsafe { bytes_from_c(data, size) }.filter(|packet| !packet.is_empty());
        let packet = packet.ok_or(ERROR_ARGUMENT)?;
        if samples.is_null() {
            return Err(ERROR_ARGUMENT);
        }
        let capacity = usize::try_from(capacity.min(MAX_LEN)).map_err(|_| ERROR_ARGUMENT)?;
        // SAFETY: The caller guarantees this, as the pointer is not null.
        let out = unsafe { slice::from_raw_parts_mut(samples, capacity * decoder.channels) };
        let sound = decoder.decode(packet, time, discard_padding, out)?;
        if !start.is_null() {
            // SAFETY: The caller guarantees that it is writable.
            unsafe { start.write(sound.start) };
        }
        c_int::try_from(sound.len).map_err(|_| ERROR_INTERNAL)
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
    let body = |decoder: &mut XmfOpusDecoder| {
        decoder.decoder.reset();
        decoder.position = None;
        Ok(0)
    };
    // SAFETY: Same contract.
    unsafe { with(decoder, body) }
}
