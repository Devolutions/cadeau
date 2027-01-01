//! See `XmfWebMRepair.h`.

use core::ffi::{c_char, c_int};
use core::ptr;
use std::fs::File;
use std::path::PathBuf;

use xmf_media::PictureChecker;
use xmf_webm::{
    repair_file_with, FileOptions, InvalidPictures, Packet, Problem, ProblemKind, Recovery, RemuxError, Track,
};

use crate::webm_edit::to_edit_code;
use crate::webm_types::{ERROR_ARGUMENT, ERROR_INTERNAL, ERROR_OPEN};
use crate::{guard, path};

const CHECK_PICTURES: u32 = 1;
const CHECK_AND_LEAVE_OUT_PICTURES: u32 = CHECK_PICTURES | 2;

/// Something wrong in a file.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct XmfWebMProblem {
    pub kind: u32,
    pub reserved: u32,
    pub offset: u64,
    pub size: u64,
    pub time: u64,
    pub duration: u64,
}

impl XmfWebMProblem {
    fn new(problem: &Problem) -> Self {
        let kind = match problem.kind {
            ProblemKind::Unfinished => 1,
            ProblemKind::Truncated => 2,
            ProblemKind::NoIndex => 3,
            ProblemKind::WrongIndex => 4,
            ProblemKind::DamagedHeader => 5,
            ProblemKind::DamagedData => 6,
            ProblemKind::MissingKeyframe => 7,
            ProblemKind::WrongTime => 8,
            ProblemKind::AnotherRecording => 9,
            ProblemKind::SoundGap => 10,
            ProblemKind::InvalidPicture => 11,
            ProblemKind::ExtraBytes => 12,
            _ => 0,
        };
        Self {
            kind,
            reserved: 0,
            offset: problem.offset,
            size: problem.size,
            time: problem.time_ns,
            duration: problem.duration_ns,
        }
    }
}

/// Gives the first problems to the caller, and returns their number or an error.
///
/// # Safety
///
/// `problems` must be null, or writable for `capacity` values.
unsafe fn give(result: Result<Vec<Problem>, c_int>, problems: *mut XmfWebMProblem, capacity: u32) -> c_int {
    let found = match result {
        Ok(found) => found,
        Err(code) => return code,
    };
    if !problems.is_null() {
        let capacity = usize::try_from(capacity).unwrap_or(usize::MAX);
        for (index, problem) in found.iter().take(capacity).enumerate() {
            // SAFETY: The index is below `capacity`.
            let place = unsafe { problems.add(index) };
            // SAFETY: The caller guarantees that it is writable.
            unsafe { ptr::write(place, XmfWebMProblem::new(problem)) };
        }
    }
    c_int::try_from(found.len()).unwrap_or(c_int::MAX)
}

fn check_place(problems: *mut XmfWebMProblem, capacity: u32) -> Result<(), c_int> {
    if problems.is_null() && capacity != 0 {
        return Err(ERROR_ARGUMENT);
    }
    Ok(())
}

/// Finds what is wrong in a file. Returns the number of problems or an error, which is negative.
///
/// # Safety
///
/// `path` must be null or a null-terminated string. `problems` must be null, or writable for `capacity` values.
#[no_mangle]
pub unsafe extern "C" fn XmfWebM_CheckFile(
    path: *const c_char,
    flags: u32,
    problems: *mut XmfWebMProblem,
    capacity: u32,
) -> c_int {
    let result = guard(Err(ERROR_INTERNAL), || {
        check_place(problems, capacity)?;
        let checks_pictures = match flags {
            0 => false,
            CHECK_PICTURES => true,
            _ => return Err(ERROR_ARGUMENT),
        };
        // SAFETY: Same contract.
        let path = unsafe { path::from_c(path) }.ok_or(ERROR_ARGUMENT)?;
        let file = File::open(path).map_err(|_| ERROR_OPEN)?;
        let check = || -> Result<Vec<Problem>, RemuxError> {
            let mut recovery = Recovery::new(file)?;
            if checks_pictures {
                let mut checker = PictureChecker::new();
                recovery.check_pictures(|track, packet| checker.is_right(track, &packet))
            } else {
                recovery.check()
            }
        };
        check().map_err(|error| to_edit_code(&error))
    });
    // SAFETY: Same contract.
    unsafe { give(result, problems, capacity) }
}

/// Copies what can be read. Returns the number of problems of the input or an error, which is negative.
///
/// # Safety
///
/// The paths must be null or null-terminated strings. `problems` must be null, or writable for `capacity` values.
#[no_mangle]
pub unsafe extern "C" fn XmfWebM_RepairFile(
    input_path: *const c_char,
    output_path: *const c_char,
    header_path: *const c_char,
    flags: u32,
    problems: *mut XmfWebMProblem,
    capacity: u32,
) -> c_int {
    let result = guard(Err(ERROR_INTERNAL), || {
        check_place(problems, capacity)?;
        // SAFETY: Same contract.
        let input = unsafe { path::from_c(input_path) }.ok_or(ERROR_ARGUMENT)?;
        // SAFETY: Same contract.
        let output = unsafe { path::from_c(output_path) }.ok_or(ERROR_ARGUMENT)?;
        let header: Option<PathBuf> = if header_path.is_null() {
            None
        } else {
            // SAFETY: Same contract.
            Some(unsafe { path::from_c(header_path) }.ok_or(ERROR_ARGUMENT)?)
        };
        let header = header.as_deref();
        let mut checker = PictureChecker::new();
        let mut is_right = |track: &Track, packet: Packet<'_>| checker.is_right(track, &packet);
        let pictures = match flags {
            0 => InvalidPictures::Unchecked,
            CHECK_PICTURES => InvalidPictures::Find(&mut is_right),
            CHECK_AND_LEAVE_OUT_PICTURES => InvalidPictures::LeaveOut(&mut is_right),
            // Damaged pictures are only known when they are checked.
            _ => return Err(ERROR_ARGUMENT),
        };
        let options = FileOptions::from_output(&output);
        repair_file_with(input, output, header, options, pictures).map_err(|error| to_edit_code(&error))
    });
    // SAFETY: Same contract.
    unsafe { give(result, problems, capacity) }
}
