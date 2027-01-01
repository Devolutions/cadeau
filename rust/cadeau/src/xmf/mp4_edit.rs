//! Copies, cuts, joins and splits MP4 files, and QuickTime ones (.mov).
//!
//! The files can come from any program. All their tracks are copied with any codec, and with their names, languages, chapters and tags. The
//! frames are not encoded again: this is fast, and loses no quality. Encrypted files are refused with [`WebmError::Encoded`].
//!
//! An output cannot be one of the inputs. It is not touched when an input is invalid. After another error, it can be incomplete.

use std::path::Path;
use std::ptr;
use std::time::Duration;

use xmf_sys::{
    XmfMp4_CopyFile, XmfMp4_CutFile, XmfMp4_JoinFiles, XmfMp4_SplitFile, XMF_MP4_CUT_EXACT, XMF_MP4_LAYOUT_FRAGMENTS,
    XMF_MP4_LAYOUT_INDEX_FIRST, XMF_MP4_LAYOUT_INDEX_LAST,
};

use crate::xmf::webm::{nanoseconds, WebmError};
use crate::xmf::webm_edit::{join_with, to_c_path, WebmJoinError, WebmSplitLimits};

/// How [`mp4_copy`] organizes a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum Mp4Layout {
    /// The index is at the start: players can begin before they have the whole file.
    #[default]
    IndexFirst,
    /// The index is at the end.
    IndexLast,
    /// Each fragment has its own index, as in a live stream. This is for Media Source Extensions in a browser.
    Fragments {
        /// Shortest duration of a fragment. They start with a key frame, so they can last longer. With zero, each key frame starts one.
        min_duration: Duration,
    },
}

/// Copies a file. `tracks` has the numbers of those to copy, as `cadeau info` shows them, or is `None` for all of them.
///
/// # Errors
///
/// [`WebmError::Nothing`] means that there is nothing in these tracks.
pub fn mp4_copy(
    input: impl AsRef<Path>,
    output: impl AsRef<Path>,
    layout: Mp4Layout,
    tracks: Option<&[u32]>,
) -> Result<(), WebmError> {
    let input = to_c_path(input.as_ref())?;
    let output = to_c_path(output.as_ref())?;
    let (layout, fragment_duration) = match layout {
        Mp4Layout::IndexFirst => (XMF_MP4_LAYOUT_INDEX_FIRST, 0),
        Mp4Layout::IndexLast => (XMF_MP4_LAYOUT_INDEX_LAST, 0),
        Mp4Layout::Fragments { min_duration } => (XMF_MP4_LAYOUT_FRAGMENTS, nanoseconds(min_duration)),
    };
    if tracks.is_some_and(<[u32]>::is_empty) {
        // This has another meaning for the native function.
        return Err(WebmError::Nothing);
    }
    let count = u32::try_from(tracks.map_or(0, <[u32]>::len)).map_err(|_| WebmError::BadArgument)?;
    let tracks = tracks.map_or(ptr::null(), <[u32]>::as_ptr);
    // SAFETY: The paths are null-terminated, and there are `count` tracks.
    let result = unsafe {
        XmfMp4_CopyFile(
            input.as_ptr(),
            output.as_ptr(),
            layout,
            fragment_duration,
            tracks,
            count,
        )
    };
    WebmError::check(result).map(drop)
}

/// Where [`mp4_cut`] starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mp4CutStart {
    /// At the key frame of the video at or before the start.
    #[default]
    KeyFrame,
    /// At the exact time. The copy still has the frames from the key frame on, which are needed to show the next ones, and tells players not to
    /// show them. FFmpeg and Chromium follow this. Media Foundation, in Windows, does not, and starts at the key frame.
    Exact,
}

/// Copies what is between two times, and returns the time of the input at which the copy starts. Without `end`, this is until the
/// end of the file.
///
/// The copy has more than what is between the times: the frames from the key frame on, and up to 100 ms of sound before the start, which the
/// decoder needs. Do not use this function to hide something.
///
/// # Errors
///
/// [`WebmError::Nothing`] means that there is nothing between the times.
pub fn mp4_cut(
    input: impl AsRef<Path>,
    output: impl AsRef<Path>,
    start: Duration,
    end: Option<Duration>,
    mode: Mp4CutStart,
) -> Result<Duration, WebmError> {
    let input = to_c_path(input.as_ref())?;
    let output = to_c_path(output.as_ref())?;
    let end = match end.map(nanoseconds) {
        // This has another meaning for the native function.
        Some(0) => return Err(WebmError::Nothing),
        end => end.unwrap_or(0),
    };
    let flags = match mode {
        Mp4CutStart::KeyFrame => 0,
        Mp4CutStart::Exact => XMF_MP4_CUT_EXACT,
    };
    let mut real_start = 0;
    // SAFETY: The paths are null-terminated, and `real_start` is writable.
    let result = unsafe {
        XmfMp4_CutFile(
            input.as_ptr(),
            output.as_ptr(),
            nanoseconds(start),
            end,
            flags,
            &mut real_start,
        )
    };
    WebmError::check(result)?;
    Ok(Duration::from_nanos(real_start))
}

/// Copies several files to one, one after the other, and returns the time of the output at which each of them starts.
///
/// Tracks of the same kind follow each other, first those that have the same language. The others are added, and start later. The video
/// must have the same codec everywhere, and the sound the same codec and settings. The size of the video can change, but not all
/// players support this. Tags and covers are those of the first file.
///
/// # Errors
///
/// [`WebmError::DifferentVideo`] and [`WebmError::DifferentAudio`] mean that a file cannot follow the previous ones.
pub fn mp4_join(inputs: &[impl AsRef<Path>], output: impl AsRef<Path>) -> Result<Vec<Duration>, WebmJoinError> {
    join_with(inputs, output.as_ref(), |inputs, count, output, starts, failed| {
        // SAFETY: There are `count` null-terminated paths, as many writable times, and `failed` is writable.
        unsafe { XmfMp4_JoinFiles(inputs, count, output, starts, failed) }
    })
}

/// Copies a file to several ones, which start at key frames of the video, and returns their number.
///
/// They are as long as the limits allow. One only goes over a limit when there is no key frame before. A number is added to the name of the
/// output: `a.mp4` gives `a-1.mp4`, `a-2.mp4` and so on. Files that exist are replaced.
///
/// # Errors
///
/// Fails when a file cannot be read or written, or when there is no limit or one of them is 0.
pub fn mp4_split(
    input: impl AsRef<Path>,
    output: impl AsRef<Path>,
    limits: WebmSplitLimits,
) -> Result<usize, WebmError> {
    let input = to_c_path(input.as_ref())?;
    let output = to_c_path(output.as_ref())?;
    let max_duration = limits.max_duration.map(nanoseconds);
    if max_duration == Some(0) || limits.max_size == Some(0) {
        return Err(WebmError::BadArgument);
    }
    // SAFETY: The paths are null-terminated.
    let result = unsafe {
        XmfMp4_SplitFile(
            input.as_ptr(),
            output.as_ptr(),
            max_duration.unwrap_or(0),
            limits.max_size.unwrap_or(0),
        )
    };
    let count = WebmError::check(result)?;
    usize::try_from(count).map_err(|_| WebmError::Unexpected)
}
