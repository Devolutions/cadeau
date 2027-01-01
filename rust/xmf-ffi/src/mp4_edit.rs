//! See `XmfMp4Edit.h`.

use core::ffi::{c_char, c_int};
use core::slice;
use std::path::{Path, PathBuf};

use xmf_media::{repackage_file, LeftOut, RepackageError, RepackageFormat};
use xmf_mp4::file::{
    copy_file, cut_file, join_files, split_file, CopyOptions, CutStart, FileError, JoinError, Layout, Mismatch,
    SplitLimits, WriteError,
};
use xmf_webm::UnsupportedTracks;

use crate::mp4_reader::to_code;
use crate::webm_edit::{join_paths, numbered, split_path};
use crate::webm_reader::{to_code as webm_to_code, Inflate};
use crate::webm_types::{
    ERROR_ARGUMENT, ERROR_DIFFERENT_AUDIO, ERROR_DIFFERENT_VIDEO, ERROR_ENCODED, ERROR_INTERNAL, ERROR_NOTHING,
    ERROR_OPEN, ERROR_TRACK, ERROR_WRITE,
};
use crate::{guard, path};

const LAYOUT_INDEX_FIRST: u32 = 1;
const LAYOUT_INDEX_LAST: u32 = 2;
const LAYOUT_FRAGMENTS: u32 = 3;

const CUT_EXACT: u32 = 1;

const CONTAINER_WEBM: u32 = 1;
const CONTAINER_MATROSKA: u32 = 2;
const CONTAINER_MP4: u32 = 3;

const LEAVE_OUT_TRACKS: u32 = 1;

fn to_edit_code(error: &FileError) -> c_int {
    match error {
        FileError::Open(_) => ERROR_OPEN,
        FileError::Parse(error) => to_code(error),
        FileError::Nothing => ERROR_NOTHING,
        FileError::Mismatch(Mismatch::Video) => ERROR_DIFFERENT_VIDEO,
        FileError::Mismatch(Mismatch::Audio) => ERROR_DIFFERENT_AUDIO,
        FileError::Mismatch(_) => ERROR_WRITE,
        FileError::Write(WriteError::Encrypted) => ERROR_ENCODED,
        FileError::Write(WriteError::External) => ERROR_TRACK,
        FileError::Write(_) => ERROR_WRITE,
        _ => ERROR_INTERNAL,
    }
}

/// Copies a file, or some of its tracks. Returns 0 or an error.
///
/// # Safety
///
/// The paths must be null or null-terminated strings. `tracks` must be null or have `track_count` numbers.
#[no_mangle]
pub unsafe extern "C" fn XmfMp4_CopyFile(
    input_path: *const c_char,
    output_path: *const c_char,
    layout: u32,
    fragment_duration: u64,
    tracks: *const u32,
    track_count: u32,
) -> c_int {
    guard(ERROR_INTERNAL, || {
        // SAFETY: Same contract.
        let input = unsafe { path::from_c(input_path) };
        // SAFETY: Same contract.
        let output = unsafe { path::from_c(output_path) };
        let (Some(input), Some(output)) = (input, output) else {
            return ERROR_ARGUMENT;
        };
        let mut options = CopyOptions::default();
        options.layout = match layout {
            LAYOUT_INDEX_FIRST => Layout::IndexFirst,
            LAYOUT_INDEX_LAST => Layout::IndexLast,
            LAYOUT_FRAGMENTS => Layout::Fragments {
                min_duration_ns: fragment_duration,
            },
            _ => return ERROR_ARGUMENT,
        };
        let Ok(track_count) = usize::try_from(track_count) else {
            return ERROR_ARGUMENT;
        };
        if track_count > 0 {
            if tracks.is_null() {
                return ERROR_ARGUMENT;
            }
            // SAFETY: It is not null, and the caller guarantees the rest.
            options.tracks = Some(unsafe { slice::from_raw_parts(tracks, track_count) }.to_vec());
        }
        match copy_file(input, output, &options) {
            Ok(()) => 0,
            Err(error) => to_edit_code(&error),
        }
    })
}

/// Copies what is between two times. Returns 0 or an error.
///
/// # Safety
///
/// The paths must be null or null-terminated strings. `real_start` must be null or writable.
#[no_mangle]
pub unsafe extern "C" fn XmfMp4_CutFile(
    input_path: *const c_char,
    output_path: *const c_char,
    start: u64,
    end: u64,
    flags: u32,
    real_start: *mut u64,
) -> c_int {
    let result = guard(Err(ERROR_INTERNAL), || {
        // SAFETY: Same contract.
        let input = unsafe { path::from_c(input_path) }.ok_or(ERROR_ARGUMENT)?;
        // SAFETY: Same contract.
        let output = unsafe { path::from_c(output_path) }.ok_or(ERROR_ARGUMENT)?;
        let end = Some(end).filter(|end| *end != 0);
        let mode = match flags {
            0 => CutStart::KeyFrame,
            CUT_EXACT => CutStart::Exact,
            _ => return Err(ERROR_ARGUMENT),
        };
        cut_file(input, output, start, end, mode).map_err(|error| to_edit_code(&error))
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
pub unsafe extern "C" fn XmfMp4_JoinFiles(
    input_paths: *const *const c_char,
    count: u32,
    output_path: *const c_char,
    starts: *mut u64,
    failed_input: *mut u32,
) -> c_int {
    let join = |inputs: &[PathBuf], output| {
        join_files(inputs, output).map_err(|JoinError { input, error, .. }| (to_edit_code(&error), input))
    };
    // SAFETY: Same contract.
    unsafe { join_paths(input_paths, count, output_path, starts, failed_input, join) }
}

/// Copies a file to several ones. Returns their number or an error.
///
/// # Safety
///
/// The paths must be null or null-terminated strings.
#[no_mangle]
pub unsafe extern "C" fn XmfMp4_SplitFile(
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
        split_file(input, limits, |number| numbered(output, number))
            .map(|parts| parts.len())
            .map_err(|error| to_edit_code(&error))
    };
    // SAFETY: Same contract.
    unsafe { split_path(input_path, output_path, max_duration > 0 || max_size > 0, split) }
}

fn to_repackage_code(error: &RepackageError) -> c_int {
    match error {
        RepackageError::Open(_) => ERROR_OPEN,
        RepackageError::SameFormat => ERROR_ARGUMENT,
        RepackageError::ReadMatroska(error) => webm_to_code(error),
        RepackageError::ReadMp4(error) => to_code(error),
        RepackageError::Unsupported(_) => ERROR_TRACK,
        RepackageError::NothingToCopy => ERROR_NOTHING,
        RepackageError::Build(_)
        | RepackageError::Write(_)
        | RepackageError::WriteMp4(_)
        | RepackageError::TooLarge => ERROR_WRITE,
        _ => ERROR_INTERNAL,
    }
}

/// Copies an MP4 file to a WebM or Matroska one, or one of these to an MP4 file. Returns 0 or an error.
///
/// # Safety
///
/// The paths must be null or null-terminated strings. `left_out` must be null or writable.
#[no_mangle]
pub unsafe extern "C" fn XmfMp4_ConvertContainer(
    input_path: *const c_char,
    output_path: *const c_char,
    container: u32,
    flags: u32,
    left_out: *mut u32,
) -> c_int {
    let count = |left_out: &[LeftOut]| {
        let tracks = left_out.iter().filter(|what| matches!(what, LeftOut::Track { .. }));
        tracks.count()
    };
    let (code, count) = guard((ERROR_INTERNAL, 0), || {
        // SAFETY: Same contract.
        let input = unsafe { path::from_c(input_path) };
        // SAFETY: Same contract.
        let output = unsafe { path::from_c(output_path) };
        let (Some(input), Some(output)) = (input, output) else {
            return (ERROR_ARGUMENT, 0);
        };
        let format = match container {
            CONTAINER_WEBM => RepackageFormat::WebM,
            CONTAINER_MATROSKA => RepackageFormat::Matroska,
            CONTAINER_MP4 => RepackageFormat::Mp4,
            _ => return (ERROR_ARGUMENT, 0),
        };
        let unsupported = match flags {
            0 => UnsupportedTracks::Refuse,
            LEAVE_OUT_TRACKS => UnsupportedTracks::LeaveOut,
            _ => return (ERROR_ARGUMENT, 0),
        };
        match repackage_file(input, output, format, unsupported, Inflate) {
            Ok(left_out) => (0, count(&left_out)),
            Err(error) => {
                let count = match &error {
                    RepackageError::Unsupported(left_out) => count(left_out),
                    _ => 0,
                };
                (to_repackage_code(&error), count)
            }
        }
    });
    if !left_out.is_null() {
        // SAFETY: The caller guarantees that it is writable.
        unsafe { left_out.write(u32::try_from(count).unwrap_or(u32::MAX)) };
    }
    code
}
