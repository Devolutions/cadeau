//! What replaces `opus_decoder.rs` in a build without Opus.

use core::convert::Infallible;
use core::ffi::c_int;
use core::ptr;

use crate::decode_error::ERROR_ARGUMENT;

/// It cannot be created, so the other functions only get null pointers.
#[derive(Debug)]
pub struct XmfOpusDecoder(#[allow(dead_code)] Infallible);

/// Returns null.
///
/// # Safety
///
/// Same contract as with Opus.
#[no_mangle]
pub unsafe extern "C" fn XmfOpusDecoder_New(
    _codec_private: *const u8,
    _size: usize,
    _sample_rate: u32,
    _channels: u32,
) -> *mut XmfOpusDecoder {
    ptr::null_mut()
}

/// Does nothing.
///
/// # Safety
///
/// Same contract as with Opus.
#[no_mangle]
pub unsafe extern "C" fn XmfOpusDecoder_Free(_decoder: *mut XmfOpusDecoder) {}

/// Returns an error.
///
/// # Safety
///
/// Same contract as with Opus.
#[no_mangle]
pub unsafe extern "C" fn XmfOpusDecoder_Decode(
    _decoder: *mut XmfOpusDecoder,
    _data: *const u8,
    _size: usize,
    _time: u64,
    _discard_padding: i64,
    _samples: *mut i16,
    _capacity: u32,
    _start: *mut u64,
) -> c_int {
    ERROR_ARGUMENT
}

/// Returns an error.
///
/// # Safety
///
/// Same contract as with Opus.
#[no_mangle]
pub unsafe extern "C" fn XmfOpusDecoder_Reset(_decoder: *mut XmfOpusDecoder) -> c_int {
    ERROR_ARGUMENT
}
