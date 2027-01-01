use core::ffi::{c_char, c_int};
use core::ptr;

use xmf_webm::{remux_file_with, ParseError, RemuxError, RemuxOptions};

use crate::webm_types::ERROR_ENCODED;
use crate::{guard, path};

/// Puts the cues before the clusters.
const CUES_FIRST: u32 = 1;

/// Copies all the video and audio tracks, with all their settings.
const KEEP_ALL: u32 = 2;

/// Also copies what only Matroska files have.
const KEEP_MATROSKA: u32 = 4;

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
    muxer: *mut XmfWebMMuxer,
    input_path: *const c_char,
    output_path: *const c_char,
) -> c_int {
    // SAFETY: Same contract.
    unsafe { XmfWebMMuxer_RemuxEx(muxer, input_path, output_path, 0) }
}

/// Does the same as [`XmfWebMMuxer_Remux`], with options: 1 to put the index before the frames, so that players can seek as
/// soon as they have the start of the file, 2 to copy all the video and audio tracks with all their settings, and 4 to also copy
/// what only Matroska files have.
///
/// Also returns 1 if `flags` has other bits, and -1011 if frames are compressed, or encrypted in another way than WebM
/// allows.
///
/// # Safety
///
/// The paths must be null or null-terminated strings.
#[no_mangle]
pub unsafe extern "C" fn XmfWebMMuxer_RemuxEx(
    _muxer: *mut XmfWebMMuxer,
    input_path: *const c_char,
    output_path: *const c_char,
    flags: u32,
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
        if flags & !(CUES_FIRST | KEEP_ALL | KEEP_MATROSKA) != 0 {
            return OTHER_ERROR;
        }
        let mut options = RemuxOptions::default();
        options.cues_first = flags & CUES_FIRST != 0;
        options.keep_all = flags & KEEP_ALL != 0;
        options.keep_matroska = flags & KEEP_MATROSKA != 0;

        match remux_file_with(input, output, options) {
            Ok(()) => 0,
            Err(RemuxError::Open(_)) => OPEN_ERROR,
            Err(RemuxError::Parse(ParseError::Encoded { .. })) => ERROR_ENCODED,
            Err(RemuxError::Parse(_)) => PARSE_ERROR,
            Err(RemuxError::Mux(_)) => MUX_ERROR,
            Err(_) => OTHER_ERROR,
        }
    })
}
