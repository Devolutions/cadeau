//! Cuts, joins, splits and converts WebM files.
//!
//! The frames are copied, and not encoded again: this is fast, and loses no quality. Video, sound, text tracks, chapters and tags
//! are kept. An output cannot be one of the inputs. After an error, it can be incomplete.
//!
//! When the name of the output ends with `.mkv`, `.mka`, `.mks` or `.mk3d`, the copy of a Matroska file is one too, with all its tracks,
//! attached files and lists of chapters. Otherwise it only has what WebM allows, and [`webm_losses`] tells what is left out. This is also
//! true for [`webm_repair`](super::webm_repair) and [`webm_shorten`](super::webm_shorten).
//!
//! Encrypted files do not need their key: the copy has the same frames, which need the same key. If their packets of sound do not
//! all last the same, the sound can end a little too early or too late.

use core::fmt;
use std::ffi::{c_char, c_int, CString};
use std::path::Path;
use std::ptr;
use std::time::Duration;

use xmf_sys::{
    XmfWebMAttachment, XmfWebMChanges, XmfWebMChanges_AddAttachment, XmfWebMChanges_AddChapter, XmfWebMChanges_AddTag,
    XmfWebMChanges_Apply, XmfWebMChanges_Free, XmfWebMChanges_New, XmfWebMChanges_RemoveAttachment,
    XmfWebMChanges_RemoveChapters, XmfWebMChanges_RemoveTags, XmfWebMChanges_SetTitle, XmfWebM_ConvertContainer,
    XmfWebM_CutFile, XmfWebM_ExtractTrack, XmfWebM_GetLosses, XmfWebM_GetTrackExtension, XmfWebM_JoinFiles,
    XmfWebM_SplitFile, XMF_WEBM_CONTAINER_WEBM, XMF_WEBM_CONVERT_LEAVE_OUT_TRACKS,
};

use crate::xmf::converter::ConverterLosses;
use crate::xmf::webm::{nanoseconds, or_null, to_text, track_number, WebmChapter, WebmError, WebmTag};

/// Copies what is between two times, and returns the time of the input at which the copy starts. Without `end`, this is until the
/// end of the file.
///
/// The copy starts at the key frame at or before `start`, or at the start of the file if there is none. When the picture is still for
/// more than 10 seconds before `start`, the copy starts less than a second before it instead. The sound just before is also in
/// the file, since the decoder needs it, but players do not play it: do not use this function to hide something.
///
/// # Errors
///
/// [`WebmError::Nothing`] means that there is nothing between the times.
pub fn webm_cut(
    input: impl AsRef<Path>,
    output: impl AsRef<Path>,
    start: Duration,
    end: Option<Duration>,
) -> Result<Duration, WebmError> {
    let input = to_c_path(input.as_ref())?;
    let output = to_c_path(output.as_ref())?;
    let end = match end.map(nanoseconds) {
        // This has another meaning for the native function.
        Some(0) => return Err(WebmError::Nothing),
        end => end.unwrap_or(0),
    };
    let mut real_start = 0;
    // SAFETY: The paths are null-terminated, and `real_start` is writable.
    let result = unsafe {
        XmfWebM_CutFile(
            input.as_ptr(),
            output.as_ptr(),
            nanoseconds(start),
            end,
            &mut real_start,
        )
    };
    WebmError::check(result)?;
    Ok(Duration::from_nanos(real_start))
}

/// Why files could not be joined.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct WebmJoinError {
    /// Index of the input that has the error, if it is about one of them.
    pub input: Option<usize>,
    pub error: WebmError,
}

impl fmt::Display for WebmJoinError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.input {
            Some(input) => write!(f, "failed to join the file at index {input}"),
            None => f.write_str("failed to join the files"),
        }
    }
}

impl std::error::Error for WebmJoinError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.error)
    }
}

/// Copies several files to one, one after the other, and returns the time of the output at which each of them starts.
///
/// They must have the same video codec, depth, format and colors. The size can change, unless there is a display size. Opus sound can be
/// mono or stereo, and silence fills what is missing. Other sound codecs must be the same everywhere.
///
/// Encrypted files must all have the same key ID. There is no silence for them, since it would not be encrypted: the sound can have
/// holes, and either all the files must have sound, or none.
///
/// # Errors
///
/// [`WebmError::DifferentVideo`], [`WebmError::DifferentAudio`] and [`WebmError::DifferentKey`] mean that a file cannot follow the
/// previous ones.
pub fn webm_join(inputs: &[impl AsRef<Path>], output: impl AsRef<Path>) -> Result<Vec<Duration>, WebmJoinError> {
    join_with(inputs, output.as_ref(), |inputs, count, output, starts, failed| {
        // SAFETY: There are `count` null-terminated paths, as many writable times, and `failed` is writable.
        unsafe { XmfWebM_JoinFiles(inputs, count, output, starts, failed) }
    })
}

/// Joins files with a function that has the arguments of `XmfWebM_JoinFiles`.
pub(super) fn join_with(
    inputs: &[impl AsRef<Path>],
    output: &Path,
    join: impl FnOnce(*const *const c_char, u32, *const c_char, *mut u64, *mut u32) -> c_int,
) -> Result<Vec<Duration>, WebmJoinError> {
    let general = |error| WebmJoinError { input: None, error };
    let output = to_c_path(output).map_err(general)?;
    let count = u32::try_from(inputs.len()).map_err(|_| general(WebmError::BadArgument))?;
    let mut paths = Vec::with_capacity(inputs.len());
    for (index, input) in inputs.iter().enumerate() {
        paths.push(to_c_path(input.as_ref()).map_err(|error| WebmJoinError {
            input: Some(index),
            error,
        })?);
    }
    let pointers: Vec<*const c_char> = paths.iter().map(|path| path.as_ptr()).collect();
    let mut starts = vec![0; inputs.len()];
    let mut failed = count;
    let result = join(
        pointers.as_ptr(),
        count,
        output.as_ptr(),
        starts.as_mut_ptr(),
        ptr::addr_of_mut!(failed),
    );
    WebmError::check(result).map_err(|error| WebmJoinError {
        input: usize::try_from(failed).ok().filter(|index| *index < inputs.len()),
        error,
    })?;
    Ok(starts.into_iter().map(Duration::from_nanos).collect())
}

/// When [`webm_split`] starts another file. One of the limits is necessary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WebmSplitLimits {
    /// Longest duration of a file.
    pub max_duration: Option<Duration>,
    /// Largest size of a file, in bytes.
    pub max_size: Option<u64>,
}

/// Copies a file to several ones, which start at key frames, and returns their number.
///
/// They are as long as the limits allow. One only goes over a limit when it has a single key frame. A number is added to the name
/// of the output: `a.webm` gives `a-1.webm`, `a-2.webm` and so on. Files that exist are replaced.
///
/// # Errors
///
/// Fails when a file cannot be read or written, or when there is no limit or one of them is 0.
pub fn webm_split(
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
        XmfWebM_SplitFile(
            input.as_ptr(),
            output.as_ptr(),
            max_duration.unwrap_or(0),
            limits.max_size.unwrap_or(0),
        )
    };
    let count = WebmError::check(result)?;
    usize::try_from(count).map_err(|_| WebmError::Unexpected)
}

/// What [`webm_from_matroska`] does with a video or audio track that a WebM file cannot have.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WebmUnsupportedTracks {
    /// It fails, and does not touch the output.
    #[default]
    Refuse,
    LeaveOut,
}

/// Why a file could not be converted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct WebmConvertError {
    pub error: WebmError,
    /// Number of tracks that would be left out, when the error is [`WebmError::Track`].
    pub left_out: usize,
}

impl fmt::Display for WebmConvertError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("failed to convert the file")
    }
}

impl std::error::Error for WebmConvertError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.error)
    }
}

/// Tells what a copy of this file would not have, before making it with a function of this module, [`webm_repair`](super::webm_repair) or
/// [`webm_shorten`](super::webm_shorten).
///
/// There is no loss when the name of the output ends with `.mkv`, `.mka`, `.mks` or `.mk3d`. Otherwise, WebM cannot have sound in other
/// codecs than Opus and Vorbis, video in other ones than VP8, VP9 and AV1, other texts than WebVTT, some of the chapters, and attached files.
/// Here, [`other_video`](ConverterLosses::other_video) is for any video that is left out. Only the name of the output is used.
///
/// [`webm_from_matroska`] does better: it keeps SRT subtitles, which count as a loss here.
///
/// # Errors
///
/// Fails when the input cannot be read.
pub fn webm_losses(input: impl AsRef<Path>, output: impl AsRef<Path>) -> Result<ConverterLosses, WebmError> {
    let input = to_c_path(input.as_ref())?;
    let output = to_c_path(output.as_ref())?;
    let mut losses = 0;
    // SAFETY: The paths are null-terminated, and `losses` is writable.
    let result = unsafe { XmfWebM_GetLosses(input.as_ptr(), output.as_ptr(), &mut losses) };
    WebmError::check(result)?;
    Ok(ConverterLosses::from_flags(losses))
}

/// Copies a Matroska file (.mkv) to a WebM file, without encoding it again, and returns the number of tracks that were left out.
///
/// The video must be in VP8, VP9 or AV1, and the sound in Opus or Vorbis. SRT subtitles become WebVTT ones: they keep their times,
/// and bold, italic and underlined text, but not their colors and positions. WebVTT ones only lose their styles. Other
/// subtitles and attachments are left out. The frames can be compressed with zlib.
///
/// # Errors
///
/// [`WebmError::Track`] means that a video or audio track has another codec. [`WebmError::Nothing`] means that no video or sound
/// is left. The output is not touched in both cases.
pub fn webm_from_matroska(
    input: impl AsRef<Path>,
    output: impl AsRef<Path>,
    unsupported: WebmUnsupportedTracks,
) -> Result<usize, WebmConvertError> {
    let general = |error| WebmConvertError { error, left_out: 0 };
    let input = to_c_path(input.as_ref()).map_err(general)?;
    let output = to_c_path(output.as_ref()).map_err(general)?;
    let flags = match unsupported {
        WebmUnsupportedTracks::Refuse => 0,
        WebmUnsupportedTracks::LeaveOut => XMF_WEBM_CONVERT_LEAVE_OUT_TRACKS,
    };
    let mut left_out = 0;
    // SAFETY: The paths are null-terminated, and `left_out` is writable.
    let result = unsafe {
        XmfWebM_ConvertContainer(
            input.as_ptr(),
            output.as_ptr(),
            XMF_WEBM_CONTAINER_WEBM,
            flags,
            &mut left_out,
        )
    };
    let left_out = usize::try_from(left_out).unwrap_or(usize::MAX);
    WebmError::check(result).map_err(|error| WebmConvertError { error, left_out })?;
    Ok(left_out)
}

/// Tells in which kind of file [`webm_extract_track`] saves a track: the usual end of its name, such as `h264`, `ivf` or `srt`.
///
/// `track` is the position among all the tracks of the file, from 0. It can be different from the one in
/// [`WebmReader::tracks`](crate::xmf::webm::WebmReader::tracks), which does not have the tracks that it cannot read. The result is `None` if the
/// track cannot be saved alone: Opus and Vorbis sound, subtitles that are pictures, and encrypted tracks, for example.
///
/// # Errors
///
/// [`WebmError::Nothing`] means that the file has fewer tracks.
pub fn webm_track_extension(input: impl AsRef<Path>, track: usize) -> Result<Option<String>, WebmError> {
    let input = to_c_path(input.as_ref())?;
    let mut extension = [0u8; 16];
    // SAFETY: The path is null-terminated, and the text has room for 16 bytes.
    let result =
        unsafe { XmfWebM_GetTrackExtension(input.as_ptr(), track_number(track)?, extension.as_mut_ptr().cast(), 16) };
    WebmError::check(result)?;
    let extension = extension.split(|byte| *byte == 0).next().unwrap_or_default();
    Ok(Some(String::from_utf8_lossy(extension).into_owned()).filter(|extension| !extension.is_empty()))
}

/// Saves one track alone, in the usual file format of its codec, without decoding it. `track` is the one of [`webm_track_extension`].
///
/// Most of these formats have no times: pauses in the track, and its delay, are lost. IVF files and subtitles keep them. To save an attached
/// file, see [`WebmReader::read_attachment`](crate::xmf::webm::WebmReader::read_attachment).
///
/// # Errors
///
/// [`WebmError::Track`] means that there is no such track, or that it cannot be saved alone. The output is not touched then.
pub fn webm_extract_track(input: impl AsRef<Path>, track: usize, output: impl AsRef<Path>) -> Result<(), WebmError> {
    let input = to_c_path(input.as_ref())?;
    let output = to_c_path(output.as_ref())?;
    // SAFETY: The paths are null-terminated.
    WebmError::check(unsafe { XmfWebM_ExtractTrack(input.as_ptr(), track_number(track)?, output.as_ptr()) })?;
    Ok(())
}

/// Changes the title, tags, chapters and attached files of a finished WebM or Matroska file, without a copy. This takes the same short time for
/// any size.
///
/// The same changes can be made to several files.
///
/// # Examples
///
/// ```rust,no_run
/// use cadeau::xmf::webm::WebmTag;
/// use cadeau::xmf::webm_edit::WebmChanges;
///
/// # fn main() -> Result<(), cadeau::xmf::webm::WebmError> {
/// let mut changes = WebmChanges::new()?;
/// changes.set_title("A title")?;
/// changes.remove_tags("ARTIST")?;
/// changes.add_tag(&WebmTag::new("ARTIST", "Someone"))?;
/// changes.apply("recording.webm")?;
/// # Ok(())
/// # }
/// ```
#[derive(Debug)]
pub struct WebmChanges {
    // INVARIANT: A valid pointer returned by `XmfWebMChanges_New`, which is owned.
    ptr: *mut XmfWebMChanges,
}

// SAFETY: The changes can be used from any thread, by one at a time.
unsafe impl Send for WebmChanges {}

impl WebmChanges {
    /// Changes nothing yet.
    pub fn new() -> Result<Self, WebmError> {
        // SAFETY: FFI call with no outstanding precondition.
        let ptr = unsafe { XmfWebMChanges_New() };
        if ptr.is_null() {
            return Err(WebmError::Unexpected);
        }
        Ok(Self { ptr })
    }

    /// Replaces the title. An empty one removes it.
    pub fn set_title(&mut self, title: &str) -> Result<(), WebmError> {
        let title = to_text(title)?;
        // SAFETY: The changes are valid, and the title is a null-terminated string.
        WebmError::check(unsafe { XmfWebMChanges_SetTitle(self.ptr, title.as_ptr()) })?;
        Ok(())
    }

    /// Removes the tags about the whole file that have a name. To replace a tag, call this and [`add_tag`](Self::add_tag), in any order.
    pub fn remove_tags(&mut self, name: &str) -> Result<(), WebmError> {
        let name = to_text(name)?;
        // SAFETY: The changes are valid, and the name is a null-terminated string.
        WebmError::check(unsafe { XmfWebMChanges_RemoveTags(self.ptr, name.as_ptr()) })?;
        Ok(())
    }

    /// Removes all the tags of the file, also those about tracks, and none of [`add_tag`](Self::add_tag).
    pub fn remove_all_tags(&mut self) -> Result<(), WebmError> {
        // SAFETY: The changes are valid, and the name can be null.
        WebmError::check(unsafe { XmfWebMChanges_RemoveTags(self.ptr, ptr::null()) })?;
        Ok(())
    }

    /// Adds a tag, which must be about the whole file.
    pub fn add_tag(&mut self, tag: &WebmTag) -> Result<(), WebmError> {
        // SAFETY: The changes are valid, and `with_raw` gives a valid structure.
        tag.with_raw(|raw| unsafe { XmfWebMChanges_AddTag(self.ptr, raw) })
    }

    /// Removes all the chapters of the file, and none of [`add_chapter`](Self::add_chapter).
    pub fn remove_chapters(&mut self) -> Result<(), WebmError> {
        // SAFETY: The changes are valid.
        WebmError::check(unsafe { XmfWebMChanges_RemoveChapters(self.ptr) })?;
        Ok(())
    }

    /// Adds a chapter to a new list, which replaces all the chapters of the file. To keep them, add them too: see
    /// [`WebmReader::chapters`](crate::xmf::webm::WebmReader::chapters).
    pub fn add_chapter(&mut self, chapter: &WebmChapter) -> Result<(), WebmError> {
        // SAFETY: The changes are valid, and `with_raw` gives a valid structure.
        chapter.with_raw(|raw| unsafe { XmfWebMChanges_AddChapter(self.ptr, raw) })
    }

    /// Removes the file at a position in [`WebmReader::attachments`](crate::xmf::webm::WebmReader::attachments). The positions do not change
    /// when others are removed.
    pub fn remove_attachment(&mut self, index: usize) -> Result<(), WebmError> {
        let index = u32::try_from(index).map_err(|_| WebmError::BadArgument)?;
        // SAFETY: The changes are valid.
        WebmError::check(unsafe { XmfWebMChanges_RemoveAttachment(self.ptr, index) })?;
        Ok(())
    }

    /// Attaches the file at `path` after the other ones, with another name. [`apply`](Self::apply) reads it. Only Matroska files can have
    /// some.
    ///
    /// Players look for a cover (`cover.jpg`) and for fonts by their names and types, such as `image/jpeg` and `font/ttf`.
    pub fn add_attachment(
        &mut self,
        name: &str,
        media_type: &str,
        description: Option<&str>,
        path: impl AsRef<Path>,
    ) -> Result<(), WebmError> {
        let (name, media_type) = (to_text(name)?, to_text(media_type)?);
        let description = description.map(to_text).transpose()?;
        let path = to_c_path(path.as_ref())?;
        let raw = XmfWebMAttachment {
            name: name.as_ptr(),
            media_type: media_type.as_ptr(),
            description: or_null(&description),
            ..XmfWebMAttachment::default()
        };
        // SAFETY: The changes are valid. The structure has its size, and the texts live until the end of the call.
        WebmError::check(unsafe { XmfWebMChanges_AddAttachment(self.ptr, &raw, path.as_ptr()) })?;
        Ok(())
    }

    /// Changes the file at `path`, which must not be in use elsewhere.
    ///
    /// The frames and their index do not move. What is removed is erased from the file, but not from its disk: an old copy can still be
    /// there.
    ///
    /// # Errors
    ///
    /// The file is not changed after these:
    /// - [`WebmError::NoRoom`]: a title is too long for the free place at the start of a WebM file, or the recording was not finished, for
    ///   example. A copy of it can be changed.
    /// - [`WebmError::Signature`]: the file is signed, and the signature would not be right any more.
    /// - [`WebmError::BadArgument`]: a chapter or a tag is not valid, there is no such attached file, or it is a WebM file, which cannot have
    ///   some.
    pub fn apply(&mut self, path: impl AsRef<Path>) -> Result<(), WebmError> {
        let path = to_c_path(path.as_ref())?;
        // SAFETY: The changes are valid, and the path is a null-terminated string.
        WebmError::check(unsafe { XmfWebMChanges_Apply(self.ptr, path.as_ptr()) })?;
        Ok(())
    }
}

impl Drop for WebmChanges {
    fn drop(&mut self) {
        // SAFETY: The changes are owned, and not used again.
        unsafe { XmfWebMChanges_Free(self.ptr) };
    }
}

pub(super) fn to_c_path(path: &Path) -> Result<CString, WebmError> {
    let path = path.to_str().and_then(|path| CString::new(path).ok());
    path.ok_or(WebmError::BadArgument)
}
