//! See `XmfRedactor.h`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use xmf_media::{RedactArea, RedactError, RedactStyle, RedactSummary, Redactor, RewriteError};

use crate::converter::{to_callback, XmfConverterProgress};
use crate::media_error::rewrite_code;
use crate::webm_types::{
    checked_size, ERROR_ARGUMENT, ERROR_INTERNAL, ERROR_INVALID_FILE, ERROR_NOTHING, ERROR_NOT_HIDDEN,
};
use crate::{guard, path};

/// Returns the style of an `XmfRedactStyle`.
fn style_of(code: u32) -> Option<RedactStyle> {
    match code {
        0 => Some(RedactStyle::Black),
        1 => Some(RedactStyle::BlurNotSafe),
        2 => Some(RedactStyle::SquaresNotSafe),
        _ => None,
    }
}

/// Function that receives the progress, and returns `false` to cancel.
pub type XmfRedactorProgress = XmfConverterProgress;

/// Hides parts of a recording in a copy.
#[derive(Debug)]
pub struct XmfRedactor {
    redactor: Redactor,
    summary: RedactSummary,
}

/// Area to hide during a time.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct XmfRedactArea {
    pub struct_size: u32,
    pub style: u32,
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub picture_width: u32,
    pub picture_height: u32,
    pub start: u64,
    pub end: u64,
}

fn error_code(error: &RedactError) -> c_int {
    match error {
        RedactError::InvalidArea | RedactError::InvalidTime => ERROR_ARGUMENT,
        RedactError::Nothing => ERROR_NOTHING,
        RedactError::Transparent | RedactError::LostTracks => rewrite_code(&RewriteError::Unsupported("a loss")),
        RedactError::NotHidden => ERROR_NOT_HIDDEN,
        RedactError::LostPictures => ERROR_INVALID_FILE,
        RedactError::Rewrite(error) => rewrite_code(error),
        _ => ERROR_INTERNAL,
    }
}

fn to_code(result: Result<(), RedactError>) -> c_int {
    result.map_or_else(|error| error_code(&error), |()| 0)
}

/// Opens a file. Returns null after an error.
///
/// # Safety
///
/// `input_path` must be null or a null-terminated string. `error` must be null or writable.
#[no_mangle]
pub unsafe extern "C" fn XmfRedactor_Open(input_path: *const c_char, error: *mut c_int) -> *mut XmfRedactor {
    let result = guard(Err(ERROR_INTERNAL), || {
        // SAFETY: Same contract.
        let path = unsafe { path::from_c(input_path) }.ok_or(ERROR_ARGUMENT)?;
        let redactor = Redactor::open(path).map_err(|error| error_code(&error))?;
        let summary = RedactSummary::default();
        Ok(Box::into_raw(Box::new(XmfRedactor { redactor, summary })))
    });
    let (redactor, code) = match result {
        Ok(redactor) => (redactor, 0),
        Err(code) => (ptr::null_mut(), code),
    };
    if !error.is_null() {
        // SAFETY: The caller guarantees that it is writable.
        unsafe { error.write(code) };
    }
    redactor
}

/// Closes the file and frees the redactor.
///
/// # Safety
///
/// `redactor` must be null or come from [`XmfRedactor_Open`]. It cannot be used any more.
#[no_mangle]
pub unsafe extern "C" fn XmfRedactor_Close(redactor: *mut XmfRedactor) {
    if !redactor.is_null() {
        guard((), || {
            // SAFETY: The caller gives back the box that `XmfRedactor_Open` returned.
            drop(unsafe { Box::from_raw(redactor) });
        });
    }
}

/// Hides an area during a time. Returns 0 or an error.
///
/// # Safety
///
/// `redactor` must be null or valid, and not be in use elsewhere. `area` must be null or readable for its `struct_size`.
#[no_mangle]
pub unsafe extern "C" fn XmfRedactor_AddArea(redactor: *mut XmfRedactor, area: *const XmfRedactArea) -> c_int {
    // SAFETY: Same contract.
    let redactor = unsafe { redactor.as_mut() };
    // SAFETY: Same contract.
    let size = unsafe { checked_size(area) };
    let (Some(redactor), Some(_)) = (redactor, size) else {
        return ERROR_ARGUMENT;
    };
    // SAFETY: It is not null, and has all the fields.
    let area = unsafe { area.read() };
    let Some(style) = style_of(area.style) else {
        return ERROR_ARGUMENT;
    };
    if (area.picture_width == 0) != (area.picture_height == 0) {
        return ERROR_ARGUMENT;
    }
    guard(ERROR_INTERNAL, || {
        to_code(redactor.redactor.add_area(&RedactArea {
            x: area.x,
            y: area.y,
            width: area.width,
            height: area.height,
            start_ns: area.start,
            end_ns: area.end,
            picture_size: (area.picture_width != 0).then_some((area.picture_width, area.picture_height)),
            style,
        }))
    })
}

/// Replaces the sound of a time by silence. Returns 0 or an error.
///
/// # Safety
///
/// `redactor` must be null or valid, and not be in use elsewhere.
#[no_mangle]
pub unsafe extern "C" fn XmfRedactor_SilenceSound(redactor: *mut XmfRedactor, start: u64, end: u64) -> c_int {
    // SAFETY: Same contract.
    let Some(redactor) = (unsafe { redactor.as_mut() }) else {
        return ERROR_ARGUMENT;
    };
    guard(ERROR_INTERNAL, || to_code(redactor.redactor.silence_sound(start..end)))
}

/// Removes the texts of a time. Returns 0 or an error.
///
/// # Safety
///
/// `redactor` must be null or valid, and not be in use elsewhere.
#[no_mangle]
pub unsafe extern "C" fn XmfRedactor_RemoveTexts(redactor: *mut XmfRedactor, start: u64, end: u64) -> c_int {
    // SAFETY: Same contract.
    let Some(redactor) = (unsafe { redactor.as_mut() }) else {
        return ERROR_ARGUMENT;
    };
    guard(ERROR_INTERNAL, || to_code(redactor.redactor.remove_texts(start..end)))
}

/// Removes the title and the tags.
///
/// # Safety
///
/// `redactor` must be null or valid, and not be in use elsewhere.
#[no_mangle]
pub unsafe extern "C" fn XmfRedactor_RemoveTags(redactor: *mut XmfRedactor) {
    // SAFETY: Same contract.
    if let Some(redactor) = unsafe { redactor.as_mut() } {
        redactor.redactor.remove_tags();
    }
}

/// Accepts to lose the transparency of the pictures.
///
/// # Safety
///
/// `redactor` must be null or valid, and not be in use elsewhere.
#[no_mangle]
pub unsafe extern "C" fn XmfRedactor_DropTransparency(redactor: *mut XmfRedactor) {
    // SAFETY: Same contract.
    if let Some(redactor) = unsafe { redactor.as_mut() } {
        redactor.redactor.drop_transparency();
    }
}

/// Accepts that the copy does not have all the sound and texts of an MP4 file of another program.
///
/// # Safety
///
/// `redactor` must be null or valid, and not be in use elsewhere.
#[no_mangle]
pub unsafe extern "C" fn XmfRedactor_DropTracks(redactor: *mut XmfRedactor) {
    // SAFETY: Same contract.
    if let Some(redactor) = unsafe { redactor.as_mut() } {
        redactor.redactor.drop_tracks();
    }
}

/// Writes the copy. Returns 0 or an error.
///
/// # Safety
///
/// `redactor` must be null or valid, and not be in use elsewhere, nor by `progress`. `output_path` must be null or a null-terminated
/// string. It must be possible to call `progress` with `context` on this thread, and it must not unwind.
#[no_mangle]
pub unsafe extern "C" fn XmfRedactor_Run(
    redactor: *mut XmfRedactor,
    output_path: *const c_char,
    progress: XmfRedactorProgress,
    context: *mut c_void,
) -> c_int {
    // SAFETY: Same contract.
    let redactor = unsafe { redactor.as_mut() };
    guard(ERROR_INTERNAL, || {
        // SAFETY: Same contract.
        let path = unsafe { path::from_c(output_path) };
        let (Some(redactor), Some(path)) = (redactor, path) else {
            return ERROR_ARGUMENT;
        };
        // SAFETY: Same contract.
        let progress = unsafe { to_callback(progress, context) };
        let result = redactor.redactor.run(path, progress);
        redactor.summary = result.as_ref().copied().unwrap_or_default();
        to_code(result.map(drop))
    })
}

/// Returns how many texts of the time of an area are still in the last copy.
///
/// # Safety
///
/// `redactor` must be null or valid, and not be in use elsewhere.
#[no_mangle]
pub unsafe extern "C" fn XmfRedactor_GetRemainingTexts(redactor: *const XmfRedactor) -> u64 {
    // SAFETY: Same contract.
    unsafe { redactor.as_ref() }.map_or(0, |redactor| redactor.summary.remaining_texts)
}

/// Returns how many pictures the last run could not decode.
///
/// # Safety
///
/// `redactor` must be null or valid, and not be in use elsewhere.
#[no_mangle]
pub unsafe extern "C" fn XmfRedactor_GetLostPictures(redactor: *const XmfRedactor) -> u64 {
    // SAFETY: Same contract.
    unsafe { redactor.as_ref() }.map_or(0, |redactor| redactor.summary.lost_pictures)
}
