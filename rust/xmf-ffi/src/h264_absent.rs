//! Replaces the encoder and the joiner when this library is built without the feature `h264`. Nothing can be created.

use core::ffi::c_int;
use core::ptr;

use crate::decode_error::ERROR_ARGUMENT;
use crate::{XmfArea, XmfH264EncoderConfig, XmfH264FrameOptions, XmfH264Packet, XmfVideoDecoder, XmfYuvPlanes};

/// Never created.
#[derive(Debug)]
pub struct XmfH264Encoder(());

/// Never created.
#[derive(Debug)]
pub struct XmfH264Joiner(());

/// Returns null.
#[no_mangle]
pub extern "C" fn XmfH264Encoder_New(_config: *const XmfH264EncoderConfig) -> *mut XmfH264Encoder {
    ptr::null_mut()
}

/// Does nothing.
#[no_mangle]
pub extern "C" fn XmfH264Encoder_Free(_encoder: *mut XmfH264Encoder) {}

/// Returns an error.
#[no_mangle]
pub extern "C" fn XmfH264Encoder_SetRate(
    _encoder: *mut XmfH264Encoder,
    _bitrate: u32,
    _frame_rate: u32,
    _max_frame_size: u32,
) -> c_int {
    ERROR_ARGUMENT
}

/// Returns an error.
#[no_mangle]
pub extern "C" fn XmfH264Encoder_SetQuality(
    _encoder: *mut XmfH264Encoder,
    _min_quantizer: u32,
    _max_quantizer: u32,
) -> c_int {
    ERROR_ARGUMENT
}

/// Returns an error.
#[no_mangle]
pub extern "C" fn XmfH264Encoder_SetSecondPicture(_encoder: *mut XmfH264Encoder, _time: u32) -> c_int {
    ERROR_ARGUMENT
}

/// Returns an error.
#[no_mangle]
pub extern "C" fn XmfH264Encoder_EncodeBgra(
    _encoder: *mut XmfH264Encoder,
    _bgra: *const u8,
    _stride: usize,
    _time: u64,
    _options: *const XmfH264FrameOptions,
) -> c_int {
    ERROR_ARGUMENT
}

/// Returns an error.
#[no_mangle]
pub extern "C" fn XmfH264Encoder_EncodeYuv(
    _encoder: *mut XmfH264Encoder,
    _picture: u32,
    _planes: *const XmfYuvPlanes,
    _time: u64,
    _options: *const XmfH264FrameOptions,
) -> c_int {
    ERROR_ARGUMENT
}

/// Returns an error.
#[no_mangle]
pub extern "C" fn XmfH264Encoder_GetPictureSize(
    _encoder: *const XmfH264Encoder,
    _width: *mut u32,
    _height: *mut u32,
) -> c_int {
    ERROR_ARGUMENT
}

/// Returns an error.
#[no_mangle]
pub extern "C" fn XmfH264Encoder_NextPacket(_encoder: *mut XmfH264Encoder, _packet: *mut XmfH264Packet) -> c_int {
    ERROR_ARGUMENT
}

/// Returns an error.
#[no_mangle]
pub extern "C" fn XmfH264Encoder_IsComplete(_encoder: *const XmfH264Encoder) -> c_int {
    ERROR_ARGUMENT
}

/// Returns null.
#[no_mangle]
pub extern "C" fn XmfH264Joiner_New(_colors: u32, _main_chroma: u32) -> *mut XmfH264Joiner {
    ptr::null_mut()
}

/// Does nothing.
#[no_mangle]
pub extern "C" fn XmfH264Joiner_Free(_joiner: *mut XmfH264Joiner) {}

/// Returns an error.
#[no_mangle]
pub extern "C" fn XmfH264Joiner_SetThreads(_joiner: *mut XmfH264Joiner, _threads: u32) -> c_int {
    ERROR_ARGUMENT
}

/// Returns an error.
#[no_mangle]
pub extern "C" fn XmfH264Joiner_TakePicture(
    _joiner: *mut XmfH264Joiner,
    _picture: u32,
    _decoder: *const XmfVideoDecoder,
) -> c_int {
    ERROR_ARGUMENT
}

/// Returns an error.
#[no_mangle]
pub extern "C" fn XmfH264Joiner_SetPicture(
    _joiner: *mut XmfH264Joiner,
    _picture: u32,
    _planes: *const XmfYuvPlanes,
) -> c_int {
    ERROR_ARGUMENT
}

/// Returns an error.
#[no_mangle]
pub extern "C" fn XmfH264Joiner_ToBgra(
    _joiner: *mut XmfH264Joiner,
    _picture: u32,
    _bgra: *mut u8,
    _width: u32,
    _height: u32,
    _stride: usize,
    _areas: *const XmfArea,
    _area_count: usize,
) -> c_int {
    ERROR_ARGUMENT
}
