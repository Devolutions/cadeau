//! See `XmfWebMShorten.h`.

use core::ffi::{c_char, c_int};
use core::ptr;

use xmf_media::{ActivityDetector, Silence};
use xmf_webm::{shorten_file_with, FileOptions, Packet, Part, Track};

use crate::webm_edit::to_edit_code;
use crate::webm_types::{ERROR_ARGUMENT, ERROR_INTERNAL};
use crate::{guard, path};

const QUIET_SOUND: u32 = 1;

/// Part of a recording.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct XmfWebMPart {
    pub start: u64,
    pub end: u64,
}

/// Copies a file with shorter still parts. Returns the number of parts that were removed or an error, which is negative.
///
/// # Safety
///
/// The paths must be null or null-terminated strings. `removed` must be null, or writable for `capacity` values.
#[no_mangle]
pub unsafe extern "C" fn XmfWebM_ShortenFile(
    input_path: *const c_char,
    output_path: *const c_char,
    max_pause: u64,
    flags: u32,
    removed: *mut XmfWebMPart,
    capacity: u32,
) -> c_int {
    let result = guard(Err(ERROR_INTERNAL), || {
        if flags & !QUIET_SOUND != 0 || max_pause == 0 || (removed.is_null() && capacity != 0) {
            return Err(ERROR_ARGUMENT);
        }
        // SAFETY: Same contract.
        let input = unsafe { path::from_c(input_path) }.ok_or(ERROR_ARGUMENT)?;
        // SAFETY: Same contract.
        let output = unsafe { path::from_c(output_path) }.ok_or(ERROR_ARGUMENT)?;
        let mut detector = ActivityDetector::new(if flags & QUIET_SOUND == 0 {
            Silence::Digital
        } else {
            Silence::Quiet
        });
        let is_active = |track: &Track, packet: Packet<'_>| detector.is_active(track, &packet);
        let options = FileOptions::from_output(&output);
        shorten_file_with(input, output, max_pause, is_active, options).map_err(|error| to_edit_code(&error))
    });
    let parts: Vec<Part> = match result {
        Ok(parts) => parts,
        Err(code) => return code,
    };
    if !removed.is_null() {
        let capacity = usize::try_from(capacity).unwrap_or(usize::MAX);
        for (index, part) in parts.iter().take(capacity).enumerate() {
            let part = XmfWebMPart {
                start: part.start_ns,
                end: part.end_ns,
            };
            // SAFETY: The index is below `capacity`.
            let place = unsafe { removed.add(index) };
            // SAFETY: The caller guarantees that it is writable.
            unsafe { ptr::write(place, part) };
        }
    }
    c_int::try_from(parts.len()).unwrap_or(c_int::MAX)
}
