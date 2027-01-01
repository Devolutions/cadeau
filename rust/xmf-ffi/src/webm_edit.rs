//! See `XmfWebMEdit.h`.

use core::ffi::{c_char, c_int};
use core::slice;
use std::ffi::OsString;
use std::fs::File;
use std::path::{Path, PathBuf};

use xmf_webm::{
    convert_file_to_webm, cut_file_with, join_files_with, left_out_of_webm, split_file_with, Chapter, FileOptions,
    JoinError, Mismatch, ParseError, Reader, RemuxError, SplitLimits, TrackKind, UnsupportedTracks,
};

use crate::webm_reader::{to_code, Inflate};
use crate::webm_types::{
    ERROR_ARGUMENT, ERROR_DIFFERENT_AUDIO, ERROR_DIFFERENT_KEY, ERROR_DIFFERENT_VIDEO, ERROR_INTERNAL, ERROR_NOTHING,
    ERROR_OPEN, ERROR_TRACK, ERROR_WRITE,
};
use crate::{guard, path};

const CONTAINER_WEBM: u32 = 1;
const LEAVE_OUT_TRACKS: u32 = 1;

// Values of `XmfConverterLoss`.
const LOSS_SOUND: u32 = 1;
const LOSS_TEXT: u32 = 2;
const LOSS_CHAPTERS: u32 = 4;
const LOSS_OTHER_VIDEO: u32 = 16;
const LOSS_ATTACHMENTS: u32 = 128;

pub(crate) fn to_edit_code(error: &RemuxError) -> c_int {
    match error {
        RemuxError::Open(_) => ERROR_OPEN,
        RemuxError::Parse(error) => to_code(error),
        RemuxError::Mux(_) => ERROR_WRITE,
        RemuxError::NothingToCopy => ERROR_NOTHING,
        RemuxError::Unsupported { .. } => ERROR_TRACK,
        RemuxError::Mismatch(Mismatch::Video(_)) | RemuxError::WrongHeader(Mismatch::Video(_)) => ERROR_DIFFERENT_VIDEO,
        RemuxError::Mismatch(Mismatch::Audio(_)) | RemuxError::WrongHeader(Mismatch::Audio(_)) => ERROR_DIFFERENT_AUDIO,
        RemuxError::Mismatch(Mismatch::Encryption(_)) | RemuxError::WrongHeader(Mismatch::Encryption(_)) => {
            ERROR_DIFFERENT_KEY
        }
        _ => ERROR_INTERNAL,
    }
}

/// Copies what is between two times. Returns 0 or an error.
///
/// # Safety
///
/// The paths must be null or null-terminated strings. `real_start` must be null or writable.
#[no_mangle]
pub unsafe extern "C" fn XmfWebM_CutFile(
    input_path: *const c_char,
    output_path: *const c_char,
    start: u64,
    end: u64,
    real_start: *mut u64,
) -> c_int {
    let result = guard(Err(ERROR_INTERNAL), || {
        // SAFETY: Same contract.
        let input = unsafe { path::from_c(input_path) }.ok_or(ERROR_ARGUMENT)?;
        // SAFETY: Same contract.
        let output = unsafe { path::from_c(output_path) }.ok_or(ERROR_ARGUMENT)?;
        let end = Some(end).filter(|end| *end != 0);
        let options = FileOptions::from_output(&output);
        cut_file_with(input, output, start, end, options).map_err(|error| to_edit_code(&error))
    });
    match result {
        Ok(part) => {
            if !real_start.is_null() {
                // SAFETY: The caller guarantees that it is writable.
                unsafe { real_start.write(part.start_ns) };
            }
            0
        }
        Err(code) => code,
    }
}

/// Copies several files to one, one after the other. Returns 0 or an error.
///
/// # Safety
///
/// `input_paths` must be null or have `count` paths. The paths must be null or null-terminated strings. `starts` must be null, or
/// writable for `count` values. `failed_input` must be null or writable.
#[no_mangle]
pub unsafe extern "C" fn XmfWebM_JoinFiles(
    input_paths: *const *const c_char,
    count: u32,
    output_path: *const c_char,
    starts: *mut u64,
    failed_input: *mut u32,
) -> c_int {
    let join = |inputs: &[PathBuf], output| {
        let options = FileOptions::from_output(&output);
        join_files_with(inputs, output, options).map_err(|JoinError { input, error, .. }| (to_edit_code(&error), input))
    };
    // SAFETY: Same contract.
    unsafe { join_paths(input_paths, count, output_path, starts, failed_input, join) }
}

/// Joins files with a function that returns the time at which each of them starts, or an error and the index of the file that
/// has it, if there is one.
///
/// # Safety
///
/// The contract of `XmfWebM_JoinFiles`.
pub(crate) unsafe fn join_paths(
    input_paths: *const *const c_char,
    count: u32,
    output_path: *const c_char,
    starts: *mut u64,
    failed_input: *mut u32,
    join: impl FnOnce(&[PathBuf], PathBuf) -> Result<Vec<u64>, (c_int, Option<usize>)>,
) -> c_int {
    let result = guard(Err((ERROR_INTERNAL, None)), || {
        // SAFETY: Same contract.
        let output = unsafe { path::from_c(output_path) }.ok_or((ERROR_ARGUMENT, None))?;
        let len = usize::try_from(count).map_err(|_| (ERROR_ARGUMENT, None))?;
        if input_paths.is_null() || len == 0 {
            return Err((ERROR_ARGUMENT, None));
        }
        // SAFETY: It is not null, and the caller guarantees the rest.
        let paths = unsafe { slice::from_raw_parts(input_paths, len) };
        let to_path = |(index, path): (usize, &*const c_char)| {
            // SAFETY: Same contract.
            unsafe { path::from_c(*path) }.ok_or((ERROR_ARGUMENT, Some(index)))
        };
        let inputs: Vec<PathBuf> = paths.iter().enumerate().map(to_path).collect::<Result<_, _>>()?;
        join(&inputs, output)
    });
    match result {
        Ok(times) => {
            if !starts.is_null() {
                // SAFETY: There is one time for each of the `count` files, and the caller guarantees room for them.
                unsafe { starts.copy_from_nonoverlapping(times.as_ptr(), times.len()) };
            }
            0
        }
        Err((code, input)) => {
            if !failed_input.is_null() {
                let input = input.and_then(|index| u32::try_from(index).ok()).unwrap_or(count);
                // SAFETY: The caller guarantees that it is writable.
                unsafe { failed_input.write(input) };
            }
            code
        }
    }
}

/// Copies a file to several ones. Returns their number or an error.
///
/// # Safety
///
/// The paths must be null or null-terminated strings.
#[no_mangle]
pub unsafe extern "C" fn XmfWebM_SplitFile(
    input_path: *const c_char,
    output_path: *const c_char,
    max_duration: u64,
    max_size: u64,
) -> c_int {
    let split = |input: PathBuf, output: &Path| {
        let limits = SplitLimits {
            max_duration_ns: Some(max_duration).filter(|max| *max != 0),
            max_size: Some(max_size).filter(|max| *max != 0),
        };
        let options = FileOptions::from_output(output);
        split_file_with(input, limits, |number| numbered(output, number), options)
            .map(|parts| parts.len())
            .map_err(|error| to_edit_code(&error))
    };
    // SAFETY: Same contract.
    unsafe { split_path(input_path, output_path, max_duration > 0 || max_size > 0, split) }
}

/// Splits a file with a function that returns the number of files or an error.
///
/// # Safety
///
/// The paths must be null or null-terminated strings.
pub(crate) unsafe fn split_path(
    input_path: *const c_char,
    output_path: *const c_char,
    has_limits: bool,
    split: impl FnOnce(PathBuf, &Path) -> Result<usize, c_int>,
) -> c_int {
    guard(ERROR_INTERNAL, || {
        // SAFETY: Same contract.
        let input = unsafe { path::from_c(input_path) };
        // SAFETY: Same contract.
        let output = unsafe { path::from_c(output_path) };
        let (Some(input), Some(output)) = (input, output) else {
            return ERROR_ARGUMENT;
        };
        if !has_limits || output.file_name().is_none() {
            return ERROR_ARGUMENT;
        }
        match split(input, &output) {
            Ok(count) => c_int::try_from(count).unwrap_or(ERROR_INTERNAL),
            Err(code) => code,
        }
    })
}

/// Copies a Matroska file to a WebM file. Returns 0 or an error.
///
/// # Safety
///
/// The paths must be null or null-terminated strings. `left_out` must be null or writable.
#[no_mangle]
pub unsafe extern "C" fn XmfWebM_ConvertContainer(
    input_path: *const c_char,
    output_path: *const c_char,
    container: u32,
    flags: u32,
    left_out: *mut u32,
) -> c_int {
    let (code, count) = guard((ERROR_INTERNAL, 0), || {
        // SAFETY: Same contract.
        let input = unsafe { path::from_c(input_path) };
        // SAFETY: Same contract.
        let output = unsafe { path::from_c(output_path) };
        let (Some(input), Some(output)) = (input, output) else {
            return (ERROR_ARGUMENT, 0);
        };
        let unsupported = match flags {
            0 => UnsupportedTracks::Refuse,
            LEAVE_OUT_TRACKS => UnsupportedTracks::LeaveOut,
            _ => return (ERROR_ARGUMENT, 0),
        };
        if container != CONTAINER_WEBM {
            return (ERROR_ARGUMENT, 0);
        }
        match convert_file_to_webm(input, output, unsupported, Inflate) {
            Ok(left_out) => (0, left_out.len()),
            Err(error) => match error {
                RemuxError::Unsupported { left_out } => (ERROR_TRACK, left_out.len()),
                error => (to_edit_code(&error), 0),
            },
        }
    });
    if !left_out.is_null() {
        // SAFETY: The caller guarantees that it is writable.
        unsafe { left_out.write(u32::try_from(count).unwrap_or(u32::MAX)) };
    }
    code
}

/// Tells what the copy of a file does not have. Returns 0 or an error.
///
/// # Safety
///
/// The paths must be null or null-terminated strings. `losses` must be null or writable.
#[no_mangle]
pub unsafe extern "C" fn XmfWebM_GetLosses(
    input_path: *const c_char,
    output_path: *const c_char,
    losses: *mut u32,
) -> c_int {
    let result = guard(Err(ERROR_INTERNAL), || {
        // SAFETY: Same contract.
        let input = unsafe { path::from_c(input_path) }.ok_or(ERROR_ARGUMENT)?;
        // SAFETY: Same contract.
        let output = unsafe { path::from_c(output_path) }.ok_or(ERROR_ARGUMENT)?;
        let found = find_losses(&input).map_err(|error| to_edit_code(&error))?;
        let keeps_all = FileOptions::from_output(&output).keep_matroska;
        Ok(if keeps_all { 0 } else { found })
    });
    if !losses.is_null() {
        // SAFETY: The caller guarantees that it is writable.
        unsafe { losses.write(result.unwrap_or(0)) };
    }
    result.map_or_else(|error| error, |_| 0)
}

/// Returns what a WebM file made from this one does not have, as values of `XmfConverterLoss`.
fn find_losses(path: &Path) -> Result<u32, RemuxError> {
    let open = || File::open(path).map_err(RemuxError::Open);
    // The functions that copy use the same one.
    let mut usual = Reader::new(open()?)?;
    // Compressed tracks are not left out: the copy fails.
    usual.set_zlib_decoder(Inflate);
    let mut losses = 0;
    for track in left_out_of_webm(&usual) {
        losses |= match track.kind {
            TrackKind::Video => LOSS_OTHER_VIDEO,
            TrackKind::Audio => LOSS_SOUND,
            _ => LOSS_TEXT,
        };
    }
    if !usual.attachments().is_empty() {
        losses |= LOSS_ATTACHMENTS;
    }
    let complete = match Reader::new_complete(open()?) {
        Ok(reader) => reader,
        Err(ParseError::Io(error)) => return Err(ParseError::Io(error).into()),
        // The copy does not read this part.
        Err(_) => return Ok(losses),
    };
    let header = complete.header();
    let others = header.other_chapters.iter().map(|list| count(&list.chapters));
    if count(&header.chapters) + others.sum::<usize>() > count(&usual.header().chapters) {
        losses |= LOSS_CHAPTERS;
    }
    Ok(losses)
}

fn count(chapters: &[Chapter]) -> usize {
    let inside: usize = chapters.iter().map(|chapter| count(&chapter.chapters)).sum();
    chapters.len() + inside
}

/// Makes `a-1.webm` from `a.webm`.
pub(crate) fn numbered(path: &Path, number: usize) -> PathBuf {
    let mut name = path.file_stem().map(OsString::from).unwrap_or_default();
    name.push(format!("-{number}"));
    if let Some(extension) = path.extension() {
        name.push(".");
        name.push(extension);
    }
    path.with_file_name(name)
}
