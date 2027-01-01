//! Saves one track of a WebM or Matroska file alone. See `XmfWebMEdit.h`.

use core::ffi::{c_char, c_int};
use std::fs::File;

use xmf_webm::{extract_track_to_file, ExtractError, RawFormat, Reader};

use crate::webm_reader::{to_code, Inflate};
use crate::webm_types::{ERROR_ARGUMENT, ERROR_INTERNAL, ERROR_NOTHING, ERROR_OPEN, ERROR_TRACK, ERROR_WRITE};
use crate::{guard, path};

/// Returns the position of the track with a number, from 1.
fn to_index(track: u32) -> Option<usize> {
    usize::try_from(track).ok()?.checked_sub(1)
}

/// Gives the usual end of the name of the file that a track becomes, or an empty text if it cannot be saved. Returns 0 or an error.
///
/// # Safety
///
/// `input_path` must be null or a null-terminated string. `extension` must be null or writable for `capacity` bytes.
#[no_mangle]
pub unsafe extern "C" fn XmfWebM_GetTrackExtension(
    input_path: *const c_char,
    track: u32,
    extension: *mut c_char,
    capacity: u32,
) -> c_int {
    let result = guard(Err(ERROR_INTERNAL), || {
        // SAFETY: Same contract.
        let input = unsafe { path::from_c(input_path) }.ok_or(ERROR_ARGUMENT)?;
        let index = to_index(track).ok_or(ERROR_ARGUMENT)?;
        let file = File::open(input).map_err(|_| ERROR_OPEN)?;
        let reader = Reader::new_complete(file).map_err(|error| to_code(&error))?;
        let track = reader.header().tracks.get(index).ok_or(ERROR_NOTHING)?;
        let format = RawFormat::of(track).filter(|_| track.encryption.is_none());
        Ok(format.map_or("", RawFormat::extension))
    });
    let text = result.unwrap_or("");
    let has_room = usize::try_from(capacity).map_or(true, |capacity| text.len() < capacity);
    if extension.is_null() || !has_room {
        return result.map_or_else(|error| error, |_| ERROR_ARGUMENT);
    }
    // SAFETY: The caller guarantees that there is room for the text.
    unsafe { extension.copy_from_nonoverlapping(text.as_ptr().cast(), text.len()) };
    // SAFETY: The text is shorter than the capacity.
    let end = unsafe { extension.add(text.len()) };
    // SAFETY: Same reason.
    unsafe { end.write(0) };
    result.map_or_else(|error| error, |_| 0)
}

/// Saves a track alone. Returns 0 or an error.
///
/// # Safety
///
/// The paths must be null or null-terminated strings.
#[no_mangle]
pub unsafe extern "C" fn XmfWebM_ExtractTrack(
    input_path: *const c_char,
    track: u32,
    output_path: *const c_char,
) -> c_int {
    guard(ERROR_INTERNAL, || {
        // SAFETY: Same contract.
        let input = unsafe { path::from_c(input_path) };
        // SAFETY: Same contract.
        let output = unsafe { path::from_c(output_path) };
        let (Some(input), Some(output), Some(index)) = (input, output, to_index(track)) else {
            return ERROR_ARGUMENT;
        };
        match extract_track_to_file(input, index, output, Inflate) {
            Ok(()) => 0,
            Err(ExtractError::Open(_)) => ERROR_OPEN,
            Err(ExtractError::Read(error)) => to_code(&error),
            Err(ExtractError::Write(_) | ExtractError::TooLarge) => ERROR_WRITE,
            Err(ExtractError::Unsupported) => ERROR_TRACK,
            Err(_) => ERROR_INTERNAL,
        }
    })
}
