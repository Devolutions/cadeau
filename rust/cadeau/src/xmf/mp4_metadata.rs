//! Tags, chapters and covers of MP4 files, and of QuickTime ones (.mov), from any program.

use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int};
use std::path::Path;
use std::ptr;
use std::slice;
use std::time::Duration;

use xmf_sys::{
    XmfMp4Metadata_AddChapter, XmfMp4Metadata_AddCover, XmfMp4Metadata_Free, XmfMp4Metadata_GetChapter,
    XmfMp4Metadata_GetChapterCount, XmfMp4Metadata_GetCover, XmfMp4Metadata_GetCoverCount, XmfMp4Metadata_GetTagCount,
    XmfMp4Metadata_GetTagName, XmfMp4Metadata_GetTagValue, XmfMp4Metadata_Read, XmfMp4Metadata_RemoveChapters,
    XmfMp4Metadata_RemoveCovers, XmfMp4Metadata_RemoveTags, XmfMp4Metadata_SetTag, XmfMp4Metadata_Write,
};

use crate::xmf::webm::{nanoseconds, WebmError};
use crate::xmf::webm_edit::to_c_path;

/// The tags, the chapters and the covers of a file.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct Mp4Metadata {
    /// Names and values. Each name is there once, whatever the case of its letters. It can be anything. Most programs know `TITLE`, `ARTIST`, `ALBUM`, `ALBUM_ARTIST`, `COMPOSER`, `GENRE`, `DATE`,
    /// `TRACK` and `DISC` (such as `3/12`), `COMMENT`, `DESCRIPTION`, `COPYRIGHT`, `LYRICS` and `ENCODER`.
    pub tags: Vec<(String, String)>,
    /// The chapters. They can be in any order.
    pub chapters: Vec<Mp4Chapter>,
    /// Pictures that programs show for the file, as in JPEG, PNG or BMP files. Most programs only show the first one.
    pub covers: Vec<Vec<u8>>,
}

/// Chapter of an MP4 file, which lasts until the next one.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Mp4Chapter {
    /// When it starts.
    pub start: Duration,
    /// Its title.
    pub title: String,
}

/// Frees the object of the native library.
struct Handle(*mut xmf_sys::XmfMp4Metadata);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: It comes from `XmfMp4Metadata_Read`, and nothing uses it any more.
        unsafe { XmfMp4Metadata_Free(self.0) };
    }
}

impl Handle {
    fn read(path: &Path) -> Result<Self, WebmError> {
        let path = to_c_path(path)?;
        let mut error = 0;
        // SAFETY: The path is null-terminated, and the error is writable.
        let ptr = unsafe { XmfMp4Metadata_Read(path.as_ptr(), &mut error) };
        if ptr.is_null() {
            WebmError::check(error)?;
            return Err(WebmError::Unexpected);
        }
        Ok(Self(ptr))
    }
}

/// Copies a text, which is empty if the pointer is null.
///
/// # Safety
///
/// `text` must be null or a null-terminated string.
unsafe fn to_string(text: *const c_char) -> String {
    if text.is_null() {
        return String::new();
    }
    // SAFETY: It is not null, and the caller guarantees the rest.
    unsafe { CStr::from_ptr(text) }.to_string_lossy().into_owned()
}

fn to_c(text: &str) -> Result<CString, WebmError> {
    CString::new(text).map_err(|_| WebmError::BadArgument)
}

fn check(result: c_int) -> Result<(), WebmError> {
    WebmError::check(result).map(drop)
}

impl Mp4Metadata {
    /// Reads those of a file.
    pub fn read(path: impl AsRef<Path>) -> Result<Self, WebmError> {
        let owner = Handle::read(path.as_ref())?;
        let handle = owner.0;
        let mut metadata = Self::default();
        // SAFETY: The handle is valid.
        for index in 0..unsafe { XmfMp4Metadata_GetTagCount(handle) } {
            // SAFETY: The handle is valid.
            let name = unsafe { XmfMp4Metadata_GetTagName(handle, index) };
            // SAFETY: The handle is valid.
            let value = unsafe { XmfMp4Metadata_GetTagValue(handle, index) };
            // SAFETY: The text is null-terminated, and is copied before the handle changes.
            let name = unsafe { to_string(name) };
            // SAFETY: Same as above.
            let value = unsafe { to_string(value) };
            metadata.tags.push((name, value));
        }
        // SAFETY: The handle is valid.
        for index in 0..unsafe { XmfMp4Metadata_GetChapterCount(handle) } {
            let mut start = 0;
            // SAFETY: The handle is valid, and the start is writable.
            let title = unsafe { XmfMp4Metadata_GetChapter(handle, index, &mut start) };
            // SAFETY: The text is null-terminated, and is copied before the handle changes.
            let title = unsafe { to_string(title) };
            metadata.chapters.push(Mp4Chapter {
                start: Duration::from_nanos(start),
                title,
            });
        }
        // SAFETY: The handle is valid.
        for index in 0..unsafe { XmfMp4Metadata_GetCoverCount(handle) } {
            let mut size = 0;
            // SAFETY: The handle is valid, and the size is writable.
            let data = unsafe { XmfMp4Metadata_GetCover(handle, index, &mut size) };
            if !data.is_null() {
                // SAFETY: The library gives as many bytes as it tells, until the handle changes.
                metadata
                    .covers
                    .push(unsafe { slice::from_raw_parts(data, size) }.to_vec());
            }
        }
        Ok(metadata)
    }

    /// Copies a file with these tags, chapters and covers instead of its own. All its tracks are copied, without encoding them again.
    ///
    /// The index of the copy is at the start. Chapters that start after the end are left out. An encrypted file does not need its key, and stays
    /// encrypted, but anyone can read what is here.
    ///
    /// # Errors
    ///
    /// [`WebmError::Unsupported`] means that a cover is not in JPEG, PNG or BMP, and [`WebmError::BadArgument`] that a text has a zero inside or
    /// that a tag is empty. The output is not touched then.
    pub fn write(&self, input: impl AsRef<Path>, output: impl AsRef<Path>) -> Result<(), WebmError> {
        let owner = Handle::read(input.as_ref())?;
        let handle = owner.0;
        let input = to_c_path(input.as_ref())?;
        let output = to_c_path(output.as_ref())?;
        // SAFETY: The handle is valid, and a null name is for all the tags.
        unsafe { XmfMp4Metadata_RemoveTags(handle, ptr::null()) };
        // SAFETY: The handle is valid.
        unsafe { XmfMp4Metadata_RemoveChapters(handle) };
        // SAFETY: The handle is valid.
        unsafe { XmfMp4Metadata_RemoveCovers(handle) };
        for (name, value) in &self.tags {
            let (name, value) = (to_c(name)?, to_c(value)?);
            // SAFETY: The handle is valid, and the texts are null-terminated.
            check(unsafe { XmfMp4Metadata_SetTag(handle, name.as_ptr(), value.as_ptr()) })?;
        }
        for chapter in &self.chapters {
            let title = to_c(&chapter.title)?;
            // SAFETY: The handle is valid, and the text is null-terminated.
            check(unsafe { XmfMp4Metadata_AddChapter(handle, nanoseconds(chapter.start), title.as_ptr()) })?;
        }
        for cover in &self.covers {
            // SAFETY: The handle is valid, and the size is the one of the picture.
            check(unsafe { XmfMp4Metadata_AddCover(handle, cover.as_ptr(), cover.len()) })?;
        }
        // SAFETY: The handle is valid, and the paths are null-terminated.
        check(unsafe { XmfMp4Metadata_Write(handle, input.as_ptr(), output.as_ptr()) })
    }
}
