//! Checks WebM recordings, and repairs them.

use std::path::Path;
use std::ptr;
use std::time::Duration;

use xmf_sys::{
    XmfWebMProblem, XmfWebM_CheckFile, XmfWebM_RepairFile, XMF_WEBM_CHECK_PICTURES,
    XMF_WEBM_LEAVE_OUT_DAMAGED_PICTURES, XMF_WEBM_PROBLEM_ANOTHER_RECORDING, XMF_WEBM_PROBLEM_DAMAGED_DATA,
    XMF_WEBM_PROBLEM_DAMAGED_HEADER, XMF_WEBM_PROBLEM_EXTRA_BYTES, XMF_WEBM_PROBLEM_INVALID_PICTURE,
    XMF_WEBM_PROBLEM_MISSING_KEY_FRAME, XMF_WEBM_PROBLEM_NO_INDEX, XMF_WEBM_PROBLEM_SOUND_GAP,
    XMF_WEBM_PROBLEM_TRUNCATED, XMF_WEBM_PROBLEM_UNFINISHED, XMF_WEBM_PROBLEM_WRONG_INDEX, XMF_WEBM_PROBLEM_WRONG_TIME,
};

use crate::xmf::webm::WebmError;
use crate::xmf::webm_edit::to_c_path;

/// Most problems that are returned.
const CAPACITY: u32 = 1000;

/// What is wrong in a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum WebmProblemKind {
    /// There is no duration and no index. This is normal for a live recording, and for one that was interrupted.
    Unfinished,
    /// The end is missing.
    Truncated,
    /// There is no index. Players can be slow to seek.
    NoIndex,
    /// The index does not lead to the right frames.
    WrongIndex,
    /// The header cannot be read, or not completely. If [`webm_repair`] needs another one, the other problems are not known yet.
    DamagedHeader,
    /// A part cannot be read. When its size is 0, only a size in the file is wrong, and nothing is lost.
    DamagedData,
    /// Pictures cannot be decoded, since what they need is lost.
    MissingKeyFrame,
    /// Times go back, or are wrong. The duration tells by how much.
    WrongTime,
    /// Another recording starts, or the time starts again. The rest is not read.
    AnotherRecording,
    /// There is no sound for more than half a second. Some players stop there.
    SoundGap,
    /// Pictures are damaged. Only [`WebmCheck::Pictures`] finds this.
    InvalidPicture,
    /// There is something after the end. Players ignore it.
    ExtraBytes,
    /// Another problem, from a newer library.
    Other,
}

/// Something wrong at a place of a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct WebmProblem {
    pub kind: WebmProblemKind,
    /// Position in the file.
    pub offset: u64,
    /// How many bytes it is about, or 0 if it is only a place.
    pub size: u64,
    /// Time in the recording.
    pub time: Duration,
    /// How long it lasts, if this is known.
    pub duration: Option<Duration>,
}

/// What is wrong in a file.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct WebmReport {
    /// The first 1000 problems, in the order of the file.
    pub problems: Vec<WebmProblem>,
    /// Number of problems. 0 means that nothing is wrong.
    pub count: usize,
}

/// How much to check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WebmCheck {
    /// Everything but the content of the frames.
    #[default]
    Structure,
    /// Also decodes the pictures. This takes much longer. Most changes in a picture of VP8 are not found: it can look wrong
    /// without an error.
    Pictures,
}

impl WebmCheck {
    fn flags(self) -> u32 {
        match self {
            Self::Structure => 0,
            Self::Pictures => XMF_WEBM_CHECK_PICTURES,
        }
    }
}

impl WebmProblem {
    fn new(problem: &XmfWebMProblem) -> Self {
        Self {
            kind: match problem.kind {
                XMF_WEBM_PROBLEM_UNFINISHED => WebmProblemKind::Unfinished,
                XMF_WEBM_PROBLEM_TRUNCATED => WebmProblemKind::Truncated,
                XMF_WEBM_PROBLEM_NO_INDEX => WebmProblemKind::NoIndex,
                XMF_WEBM_PROBLEM_WRONG_INDEX => WebmProblemKind::WrongIndex,
                XMF_WEBM_PROBLEM_DAMAGED_HEADER => WebmProblemKind::DamagedHeader,
                XMF_WEBM_PROBLEM_DAMAGED_DATA => WebmProblemKind::DamagedData,
                XMF_WEBM_PROBLEM_MISSING_KEY_FRAME => WebmProblemKind::MissingKeyFrame,
                XMF_WEBM_PROBLEM_WRONG_TIME => WebmProblemKind::WrongTime,
                XMF_WEBM_PROBLEM_ANOTHER_RECORDING => WebmProblemKind::AnotherRecording,
                XMF_WEBM_PROBLEM_SOUND_GAP => WebmProblemKind::SoundGap,
                XMF_WEBM_PROBLEM_INVALID_PICTURE => WebmProblemKind::InvalidPicture,
                XMF_WEBM_PROBLEM_EXTRA_BYTES => WebmProblemKind::ExtraBytes,
                _ => WebmProblemKind::Other,
            },
            offset: problem.offset,
            size: problem.size,
            time: Duration::from_nanos(problem.time),
            duration: Some(problem.duration)
                .filter(|duration| *duration != 0)
                .map(Duration::from_nanos),
        }
    }
}

/// Finds what is wrong in a file, without changing it.
///
/// A long time between two pictures is not a problem: it is how a still screen is recorded. The frames of a track that is
/// compressed are not checked. An encrypted file does not need its key: everything but the frames themselves is checked.
///
/// # Errors
///
/// [`WebmError::InvalidFile`] means that nothing in the file looks like a recording.
pub fn webm_check(path: impl AsRef<Path>, check: WebmCheck) -> Result<WebmReport, WebmError> {
    let path = to_c_path(path.as_ref())?;
    // SAFETY: The path is null-terminated, and the caller gives writable problems.
    report(|problems| unsafe { XmfWebM_CheckFile(path.as_ptr(), check.flags(), problems, CAPACITY) })
}

/// Copies what can be read to a new file, which has an index. Returns what is wrong in the input, which is never changed.
///
/// After a damaged part, the copy goes on at the next place that makes sense, which is usually the next key frame. The frame
/// before that part is left out, since it can be damaged too, and so are the pictures that cannot be decoded. Times do not
/// change, except those that are wrong. Frames that are encrypted are copied as they are. The output cannot be one of the other files. After an error, it can be incomplete.
///
/// `header` is another recording, made with the same settings, in case the header of this one is lost. Only its tracks are used.
/// The codec and the size of the picture are checked, but not everything can be: with other settings, the copy can be wrong.
/// For an encrypted file, it must have the same key. This cannot be checked, nor the codec.
///
/// # Errors
///
/// - [`WebmError::InvalidFile`]: nothing in the file looks like a recording, or its header cannot be read and there is no other
///   one.
/// - [`WebmError::Nothing`]: there is no frame that can be saved.
/// - [`WebmError::DifferentVideo`] and [`WebmError::DifferentAudio`]: the other recording has other settings.
/// - [`WebmError::DifferentKey`]: only one of the two recordings is encrypted, or they do not have the same key.
/// - [`WebmError::Encoded`]: a track is compressed.
pub fn webm_repair(
    input: impl AsRef<Path>,
    output: impl AsRef<Path>,
    header: Option<&Path>,
    check: WebmCheck,
) -> Result<WebmReport, WebmError> {
    repair(input.as_ref(), output.as_ref(), header, check.flags())
}

/// Same as [`webm_repair`] with [`WebmCheck::Pictures`], without the pictures that are damaged, and those after them, up to the next
/// key frame.
///
/// The previous picture stays during that time, which is the duration of [`WebmProblemKind::InvalidPicture`]. This can be long:
/// the recorder makes a key frame each 5 seconds at most, and later when the screen is still. With VP8, most damaged pictures are
/// not found, so the copy can still have some that look wrong.
///
/// # Errors
///
/// Same as [`webm_repair`].
pub fn webm_repair_without_damaged_pictures(
    input: impl AsRef<Path>,
    output: impl AsRef<Path>,
    header: Option<&Path>,
) -> Result<WebmReport, WebmError> {
    let flags = XMF_WEBM_CHECK_PICTURES | XMF_WEBM_LEAVE_OUT_DAMAGED_PICTURES;
    repair(input.as_ref(), output.as_ref(), header, flags)
}

fn repair(input: &Path, output: &Path, header: Option<&Path>, flags: u32) -> Result<WebmReport, WebmError> {
    let input = to_c_path(input)?;
    let output = to_c_path(output)?;
    let header = header.map(to_c_path).transpose()?;
    let header = header.as_ref().map_or(ptr::null(), |header| header.as_ptr());
    // SAFETY: The paths are null-terminated, or null for the header. The caller gives writable problems.
    report(|problems| unsafe { XmfWebM_RepairFile(input.as_ptr(), output.as_ptr(), header, flags, problems, CAPACITY) })
}

/// Calls a function that receives room for [`CAPACITY`] problems, and returns their number or an error.
fn report(call: impl FnOnce(*mut XmfWebMProblem) -> i32) -> Result<WebmReport, WebmError> {
    let none = XmfWebMProblem {
        kind: 0,
        reserved: 0,
        offset: 0,
        size: 0,
        time: 0,
        duration: 0,
    };
    let mut problems = vec![none; CAPACITY as usize];
    let count = WebmError::check(call(problems.as_mut_ptr()))?;
    let count = usize::try_from(count).map_err(|_| WebmError::Unexpected)?;
    problems.truncate(count);
    Ok(WebmReport {
        problems: problems.iter().map(WebmProblem::new).collect(),
        count,
    })
}
