//! Errors of `xmf-media`, as those of the C interface.

use core::ffi::c_int;

use xmf_color::ConvertError;
use xmf_media::{DecodeError, Error};

use crate::decode_error::{
    ERROR_ARGUMENT, ERROR_DAMAGED, ERROR_KEY_FRAME_NEEDED, ERROR_NO_MEMORY, ERROR_TOO_LARGE, ERROR_UNSUPPORTED,
};
use crate::webm_types::{
    ERROR_INCOMPLETE_FILE, ERROR_INTERNAL, ERROR_INVALID_FILE, ERROR_NO_VIDEO, ERROR_OPEN, ERROR_READ,
};
use crate::{mp4_reader, webm_reader};

/// Returns a value of `XmfDecodeError`.
pub(crate) fn decode_code(error: DecodeError) -> c_int {
    match error {
        DecodeError::EmptyPacket | DecodeError::BufferTooSmall => ERROR_ARGUMENT,
        DecodeError::Damaged(_) => ERROR_DAMAGED,
        DecodeError::Unsupported(_) => ERROR_UNSUPPORTED,
        DecodeError::KeyFrameNeeded => ERROR_KEY_FRAME_NEEDED,
        DecodeError::TooLarge { .. } | DecodeError::HeadersTooLarge => ERROR_TOO_LARGE,
        _ => ERROR_NO_MEMORY,
    }
}

/// Returns a value of `XmfWebMError` or `XmfDecodeError`.
pub(crate) fn to_code(error: &Error) -> c_int {
    match error {
        Error::Open(_) => ERROR_OPEN,
        Error::Read(_) => ERROR_READ,
        Error::TooShort => ERROR_INCOMPLETE_FILE,
        Error::UnknownFormat => ERROR_INVALID_FILE,
        Error::Webm(error) => webm_reader::to_code(error),
        Error::Mp4(error) => mp4_reader::to_code(error),
        Error::NoVideo => ERROR_NO_VIDEO,
        Error::Decode(error) => decode_code(*error),
        Error::UnsupportedCodec | Error::UnsupportedColors | Error::Convert(ConvertError::UnsupportedFormat { .. }) => {
            ERROR_UNSUPPORTED
        }
        Error::Convert(ConvertError::SizeOverflow { .. }) => ERROR_TOO_LARGE,
        Error::OutOfMemory => ERROR_NO_MEMORY,
        _ => ERROR_INTERNAL,
    }
}
