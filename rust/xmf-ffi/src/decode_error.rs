//! See `XmfDecodeError.h`.

use core::ffi::c_int;

pub(crate) const ERROR_ARGUMENT: c_int = -1101;
pub(crate) const ERROR_DAMAGED: c_int = -1102;
pub(crate) const ERROR_UNSUPPORTED: c_int = -1103;
pub(crate) const ERROR_KEY_FRAME_NEEDED: c_int = -1104;
pub(crate) const ERROR_TOO_LARGE: c_int = -1105;
pub(crate) const ERROR_NO_MEMORY: c_int = -1106;
pub(crate) const ERROR_INTERNAL: c_int = -1107;
