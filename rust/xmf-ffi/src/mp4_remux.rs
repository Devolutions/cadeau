use core::ffi::{c_char, c_int};

use xmf_mp4::{remux_file, MuxError, RemuxError};

use crate::{guard, path};

/// Copies an MP4 recording, which may not have been finished, to a new file with its index at the start, so that players
/// can seek as soon as they have the start of the file. The copy of a file of another program has all its tracks.
///
/// Returns 0, or -1001 if a file cannot be opened, -1002 if the input is invalid or has no frame, -1003 if the output cannot
/// be written, or 1 for another error.
///
/// # Safety
///
/// The paths must be null or null-terminated strings.
#[no_mangle]
pub unsafe extern "C" fn XmfMp4_Remux(input_path: *const c_char, output_path: *const c_char) -> c_int {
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
            Err(RemuxError::Parse(_) | RemuxError::Mux(MuxError::NoFrames)) => PARSE_ERROR,
            Err(RemuxError::Mux(_)) => MUX_ERROR,
            Err(_) => OTHER_ERROR,
        }
    })
}
