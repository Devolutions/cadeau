use core::ffi::{c_char, c_int};
use core::ptr;

use xmf_webm::{remux_file, RemuxError};

use crate::{guard, path};

/// Repairs recordings. It has no state, so the only instance is shared.
pub struct XmfWebMMuxer(());

static MUXER: XmfWebMMuxer = XmfWebMMuxer(());

/// Returns an instance to give to [`XmfWebMMuxer_Remux`].
#[no_mangle]
pub extern "C" fn XmfWebMMuxer_New() -> *mut XmfWebMMuxer {
    ptr::addr_of!(MUXER).cast_mut()
}

/// Does nothing, as the instance is shared.
#[no_mangle]
pub extern "C" fn XmfWebMMuxer_Free(_muxer: *mut XmfWebMMuxer) {}

/// Copies a recording, which may not have been finished, to a new file that players can seek.
///
/// Returns 0, or -1001 if a file cannot be opened, -1002 if the input is invalid, or -1003 if writing fails.
///
/// # Safety
///
/// The paths must be null or null-terminated strings.
#[no_mangle]
pub unsafe extern "C" fn XmfWebMMuxer_Remux(
    _muxer: *mut XmfWebMMuxer,
    input_path: *const c_char,
    output_path: *const c_char,
) -> c_int {
    const OPEN_ERROR: c_int = -1001;
    const PARSE_ERROR: c_int = -1002;
    const MUX_ERROR: c_int = -1003;
    const OTHER_ERROR: c_int = 1;

    guard(OTHER_ERROR, || {
        // SAFETY: Same contract.
        let input = unsafe { path::from_c(input_path) };
        // SAFETY: Same contract.
        let output = unsafe { path::from_c(output_path) };
        let (Some(input), Some(output)) = (input, output) else {
            return OPEN_ERROR;
        };

        match remux_file(input, output) {
            Ok(()) => 0,
            Err(RemuxError::Open(_)) => OPEN_ERROR,
            Err(RemuxError::Parse(_)) => PARSE_ERROR,
            Err(RemuxError::Mux(_)) => MUX_ERROR,
            Err(_) => OTHER_ERROR,
        }
    })
}
