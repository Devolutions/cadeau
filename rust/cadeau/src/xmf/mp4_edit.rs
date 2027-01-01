//! Copies, cuts, joins and splits MP4 files, and QuickTime ones (.mov).
//!
//! The files can come from any program. All their tracks are copied with any codec, and with their names, languages, chapters and tags. The
//! frames are not encoded again: this is fast, and loses no quality. Encrypted files do not need their keys, except to change their container:
//! their copies need the same keys. [`mp4_change_key`](crate::xmf::encryption::mp4_change_key) encrypts and decrypts them.
//!
//! An output cannot be one of the inputs. It is not touched when an input is invalid. After another error, it can be incomplete.

use std::path::Path;
use std::ptr;
use std::time::Duration;

use xmf_sys::{
    XmfMp4_ConvertContainer, XmfMp4_CopyFile, XmfMp4_CutFile, XmfMp4_JoinFiles, XmfMp4_SplitFile, XmfMp4_WriteSegments,
    XMF_MP4_CONTAINER_MATROSKA, XMF_MP4_CONTAINER_MP4, XMF_MP4_CONTAINER_WEBM, XMF_MP4_CONVERT_LEAVE_OUT_TRACKS,
    XMF_MP4_CUT_EXACT, XMF_MP4_LAYOUT_FRAGMENTS, XMF_MP4_LAYOUT_INDEX_FIRST, XMF_MP4_LAYOUT_INDEX_LAST,
};

use crate::xmf::webm::{nanoseconds, WebmError};
use crate::xmf::webm_edit::{
    join_with, to_c_path, WebmConvertError, WebmJoinError, WebmSplitLimits, WebmUnsupportedTracks,
};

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
/// When nothing comes for more than a second at the start of a file, as in a part of a live stream, this time is left out, except in the
/// first file.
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

/// Kind of file that [`convert_container`] makes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum VideoContainer {
    /// It can only have VP8, VP9, AV1, Opus and Vorbis, and WebVTT for the texts.
    WebM,
    /// Matroska (.mkv).
    Matroska,
    Mp4,
}

/// Copies an MP4 file to a WebM or Matroska one, or a file of these two kinds to an MP4 one, without encoding it again. Returns the
/// number of tracks that were left out.
///
/// Languages, names, chapters, tags, colors and the events of a recording are kept. Subtitles in SRT become timed text in an MP4 file, and
/// the other way around, or WebVTT in a WebM file. Other subtitles are left out. The covers of an MP4 file are attached to the Matroska one,
/// and the pictures that are attached to a Matroska file become covers. Other attached files are left out. WebM files have neither.
///
/// [`webm_from_matroska`](crate::xmf::webm_edit::webm_from_matroska) copies a Matroska file to a WebM one.
///
/// # Errors
///
/// [`WebmError::Track`] means that the output cannot have a video or audio track. [`WebmError::Nothing`] means that there is nothing to
/// copy. The output is not touched in both cases.
pub fn convert_container(
    input: impl AsRef<Path>,
    output: impl AsRef<Path>,
    container: VideoContainer,
    unsupported: WebmUnsupportedTracks,
) -> Result<usize, WebmConvertError> {
    let general = |error| WebmConvertError { error, left_out: 0 };
    let input = to_c_path(input.as_ref()).map_err(general)?;
    let output = to_c_path(output.as_ref()).map_err(general)?;
    let container = match container {
        VideoContainer::WebM => XMF_MP4_CONTAINER_WEBM,
        VideoContainer::Matroska => XMF_MP4_CONTAINER_MATROSKA,
        VideoContainer::Mp4 => XMF_MP4_CONTAINER_MP4,
    };
    let flags = match unsupported {
        WebmUnsupportedTracks::Refuse => 0,
        WebmUnsupportedTracks::LeaveOut => XMF_MP4_CONVERT_LEAVE_OUT_TRACKS,
    };
    let mut left_out = 0;
    // SAFETY: The paths are null-terminated, and `left_out` is writable.
    let result = unsafe { XmfMp4_ConvertContainer(input.as_ptr(), output.as_ptr(), container, flags, &mut left_out) };
    let left_out = usize::try_from(left_out).unwrap_or(usize::MAX);
    WebmError::check(result).map_err(|error| WebmConvertError { error, left_out })?;
    Ok(left_out)
}

/// Writes an MP4, Matroska or WebM file as many small ones for HLS and DASH, which any web server can send. Returns the number of tracks that
/// were left out.
///
/// Give the address of `main.m3u8` to HLS players, and that of `manifest.mpd` to DASH ones. `folder` is created if it does not exist. Files with the
/// same names are replaced, and others stay. Each segment starts at a key frame of the video, so it can be longer than `min_duration`, which is 4
/// seconds by default.
///
/// An encrypted MP4 file stays so, and only has the manifest of DASH, since HLS needs the address of the key. Its subtitles are left out.
///
/// # Errors
///
/// [`WebmError::Track`] means that an MP4 file cannot have a video or audio track of the input. [`WebmError::Nothing`] means that there is
/// nothing to copy. The files that were made before an error stay.
pub fn write_segments(
    input: impl AsRef<Path>,
    folder: impl AsRef<Path>,
    min_duration: Option<Duration>,
    unsupported: WebmUnsupportedTracks,
) -> Result<usize, WebmConvertError> {
    let general = |error| WebmConvertError { error, left_out: 0 };
    let input = to_c_path(input.as_ref()).map_err(general)?;
    let folder = to_c_path(folder.as_ref()).map_err(general)?;
    let flags = match unsupported {
        WebmUnsupportedTracks::Refuse => 0,
        WebmUnsupportedTracks::LeaveOut => XMF_MP4_CONVERT_LEAVE_OUT_TRACKS,
    };
    // Zero is for the default.
    let min_duration = min_duration.map_or(0, |duration| nanoseconds(duration).max(1));
    let mut left_out = 0;
    // SAFETY: The paths are null-terminated, and `left_out` is writable.
    let result = unsafe { XmfMp4_WriteSegments(input.as_ptr(), folder.as_ptr(), min_duration, flags, &mut left_out) };
    let left_out = usize::try_from(left_out).unwrap_or(usize::MAX);
    WebmError::check(result).map_err(|error| WebmConvertError { error, left_out })?;
    Ok(left_out)
}
