//! See `XmfMp4Metadata.h`.

use core::ffi::{c_char, c_int, CStr};
use core::{ptr, slice};
use std::ffi::CString;

use xmf_mp4::file::{Chapter, CoverFormat, Description};

use crate::mp4_edit::to_edit_code;
use crate::webm_types::{ERROR_ARGUMENT, ERROR_INTERNAL, ERROR_UNSUPPORTED};
use crate::{guard, path};

/// Largest picture that [`XmfMp4Metadata_AddCover`] accepts.
const MAX_COVER_LEN: usize = 64 * 1024 * 1024;

/// Tags, chapters and covers.
#[derive(Debug, Default)]
pub struct XmfMp4Metadata {
    /// Names and values, which the caller may read until they change.
    tags: Vec<(CString, CString)>,
    /// Starts and titles, for the same time.
    chapters: Vec<(u64, CString)>,
    covers: Vec<Vec<u8>>,
}

/// Converts a text. C has no text with a zero inside, so it ends there.
fn to_c(text: String) -> CString {
    let mut bytes = text.into_bytes();
    let end = bytes.iter().position(|byte| *byte == 0);
    bytes.truncate(end.unwrap_or(bytes.len()));
    CString::new(bytes).unwrap_or_default()
}

fn to_text(text: &CString) -> String {
    text.to_string_lossy().into_owned()
}

impl XmfMp4Metadata {
    fn set_tag(&mut self, name: &CStr, value: &CStr) {
        let is_same = |other: &CString| other.to_bytes().eq_ignore_ascii_case(name.to_bytes());
        match self.tags.iter_mut().find(|(other, _)| is_same(other)) {
            Some((_, old)) => *old = value.to_owned(),
            None => self.tags.push((name.to_owned(), value.to_owned())),
        }
    }

    fn new(description: Description) -> Self {
        let tags = description.tags.into_iter();
        let chapters = description.chapters.into_iter();
        Self {
            tags: tags.map(|(name, value)| (to_c(name), to_c(value))).collect(),
            chapters: chapters
                .map(|chapter| (chapter.start_ns, to_c(chapter.title)))
                .collect(),
            covers: description.covers,
        }
    }

    fn to_description(&self) -> Description {
        let mut description = Description::default();
        let tags = self.tags.iter();
        description.tags = tags.map(|(name, value)| (to_text(name), to_text(value))).collect();
        let chapters = self.chapters.iter();
        description.chapters = chapters
            .map(|(start_ns, title)| Chapter {
                start_ns: *start_ns,
                title: to_text(title),
            })
            .collect();
        description.covers.clone_from(&self.covers);
        description
    }
}

/// Reads a text in UTF-8. Returns `None` for null, and for other texts.
///
/// # Safety
///
/// `text` must be null or a null-terminated string, which must live as long as the result.
unsafe fn read_text<'a>(text: *const c_char) -> Option<&'a CStr> {
    if text.is_null() {
        return None;
    }
    // SAFETY: It is not null, and the caller guarantees the rest.
    let text = unsafe { CStr::from_ptr(text) };
    text.to_str().is_ok().then_some(text)
}

fn to_count(count: usize) -> u32 {
    u32::try_from(count).unwrap_or(u32::MAX)
}

fn get<T>(items: &[T], index: u32) -> Option<&T> {
    items.get(usize::try_from(index).ok()?)
}

/// Reads the tags, the chapters and the covers of a file. Returns null after an error.
///
/// # Safety
///
/// `path` must be null or a null-terminated string. `error` must be null or writable.
#[no_mangle]
pub unsafe extern "C" fn XmfMp4Metadata_Read(path: *const c_char, error: *mut c_int) -> *mut XmfMp4Metadata {
    let result = guard(Err(ERROR_INTERNAL), || {
        // SAFETY: Same contract.
        let path = unsafe { path::from_c(path) }.ok_or(ERROR_ARGUMENT)?;
        let description = Description::read_file(path).map_err(|error| to_edit_code(&error))?;
        Ok(Box::into_raw(Box::new(XmfMp4Metadata::new(description))))
    });
    let (metadata, code) = match result {
        Ok(metadata) => (metadata, 0),
        Err(code) => (ptr::null_mut(), code),
    };
    if !error.is_null() {
        // SAFETY: The caller guarantees that it is writable.
        unsafe { error.write(code) };
    }
    metadata
}

/// Frees what [`XmfMp4Metadata_Read`] returned.
///
/// # Safety
///
/// `metadata` must be null or come from [`XmfMp4Metadata_Read`]. It cannot be used any more.
#[no_mangle]
pub unsafe extern "C" fn XmfMp4Metadata_Free(metadata: *mut XmfMp4Metadata) {
    if !metadata.is_null() {
        guard((), || {
            // SAFETY: The caller gives back the box that `XmfMp4Metadata_Read` returned.
            drop(unsafe { Box::from_raw(metadata) });
        });
    }
}

/// Copies a file with these tags, chapters and covers instead of its own. Returns 0 or an error.
///
/// # Safety
///
/// `metadata` must be null or valid. The paths must be null or null-terminated strings.
#[no_mangle]
pub unsafe extern "C" fn XmfMp4Metadata_Write(
    metadata: *const XmfMp4Metadata,
    input_path: *const c_char,
    output_path: *const c_char,
) -> c_int {
    guard(ERROR_INTERNAL, || {
        // SAFETY: Same contract.
        let metadata = unsafe { metadata.as_ref() };
        // SAFETY: Same contract.
        let input = unsafe { path::from_c(input_path) };
        // SAFETY: Same contract.
        let output = unsafe { path::from_c(output_path) };
        let (Some(metadata), Some(input), Some(output)) = (metadata, input, output) else {
            return ERROR_ARGUMENT;
        };
        match metadata.to_description().write_file(input, output) {
            Ok(()) => 0,
            Err(error) => to_edit_code(&error),
        }
    })
}

/// Returns the number of tags.
///
/// # Safety
///
/// `metadata` must be null or valid.
#[no_mangle]
pub unsafe extern "C" fn XmfMp4Metadata_GetTagCount(metadata: *const XmfMp4Metadata) -> u32 {
    // SAFETY: Same contract.
    unsafe { metadata.as_ref() }.map_or(0, |metadata| to_count(metadata.tags.len()))
}

/// Returns the name of a tag, or null without such a tag. The index starts at 0.
///
/// # Safety
///
/// `metadata` must be null or valid.
#[no_mangle]
pub unsafe extern "C" fn XmfMp4Metadata_GetTagName(metadata: *const XmfMp4Metadata, index: u32) -> *const c_char {
    // SAFETY: Same contract.
    let tag = unsafe { metadata.as_ref() }.and_then(|metadata| get(&metadata.tags, index));
    tag.map_or(ptr::null(), |(name, _)| name.as_ptr())
}

/// Returns the value of a tag, or null without such a tag.
///
/// # Safety
///
/// `metadata` must be null or valid.
#[no_mangle]
pub unsafe extern "C" fn XmfMp4Metadata_GetTagValue(metadata: *const XmfMp4Metadata, index: u32) -> *const c_char {
    // SAFETY: Same contract.
    let tag = unsafe { metadata.as_ref() }.and_then(|metadata| get(&metadata.tags, index));
    tag.map_or(ptr::null(), |(_, value)| value.as_ptr())
}

/// Adds a tag, or replaces the one with this name. Returns 0 or an error.
///
/// # Safety
///
/// `metadata` must be null or valid, and not be in use elsewhere. The texts must be null or null-terminated strings.
#[no_mangle]
pub unsafe extern "C" fn XmfMp4Metadata_SetTag(
    metadata: *mut XmfMp4Metadata,
    name: *const c_char,
    value: *const c_char,
) -> c_int {
    guard(ERROR_INTERNAL, || {
        // SAFETY: Same contract.
        let metadata = unsafe { metadata.as_mut() };
        // SAFETY: Same contract.
        let name = unsafe { read_text(name) };
        // SAFETY: Same contract.
        let value = unsafe { read_text(value) };
        let (Some(metadata), Some(name), Some(value)) = (metadata, name, value) else {
            return ERROR_ARGUMENT;
        };
        if name.to_bytes().is_empty() || value.to_bytes().is_empty() {
            return ERROR_ARGUMENT;
        }
        metadata.set_tag(name, value);
        0
    })
}

/// Removes the tags with a name, or all of them if it is null. Returns how many there were, or an error.
///
/// # Safety
///
/// `metadata` must be null or valid, and not be in use elsewhere. `name` must be null or a null-terminated string.
#[no_mangle]
pub unsafe extern "C" fn XmfMp4Metadata_RemoveTags(metadata: *mut XmfMp4Metadata, name: *const c_char) -> c_int {
    guard(ERROR_INTERNAL, || {
        // SAFETY: Same contract.
        let Some(metadata) = (unsafe { metadata.as_mut() }) else {
            return ERROR_ARGUMENT;
        };
        let count = metadata.tags.len();
        if name.is_null() {
            metadata.tags.clear();
        } else {
            // SAFETY: It is not null, and the caller guarantees the rest.
            let name = unsafe { CStr::from_ptr(name) }.to_bytes();
            metadata
                .tags
                .retain(|(other, _)| !other.to_bytes().eq_ignore_ascii_case(name));
        }
        c_int::try_from(count - metadata.tags.len()).unwrap_or(c_int::MAX)
    })
}

/// Returns the number of chapters.
///
/// # Safety
///
/// `metadata` must be null or valid.
#[no_mangle]
pub unsafe extern "C" fn XmfMp4Metadata_GetChapterCount(metadata: *const XmfMp4Metadata) -> u32 {
    // SAFETY: Same contract.
    unsafe { metadata.as_ref() }.map_or(0, |metadata| to_count(metadata.chapters.len()))
}

/// Returns the title of a chapter and gives its start, or returns null without such a chapter. The index starts at 0.
///
/// # Safety
///
/// `metadata` must be null or valid. `start` must be null or writable.
#[no_mangle]
pub unsafe extern "C" fn XmfMp4Metadata_GetChapter(
    metadata: *const XmfMp4Metadata,
    index: u32,
    start: *mut u64,
) -> *const c_char {
    // SAFETY: Same contract.
    let chapter = unsafe { metadata.as_ref() }.and_then(|metadata| get(&metadata.chapters, index));
    let Some((start_ns, title)) = chapter else {
        return ptr::null();
    };
    if !start.is_null() {
        // SAFETY: The caller guarantees that it is writable.
        unsafe { start.write(*start_ns) };
    }
    title.as_ptr()
}

/// Adds a chapter. Returns 0 or an error.
///
/// # Safety
///
/// `metadata` must be null or valid, and not be in use elsewhere. `title` must be null or a null-terminated string.
#[no_mangle]
pub unsafe extern "C" fn XmfMp4Metadata_AddChapter(
    metadata: *mut XmfMp4Metadata,
    start: u64,
    title: *const c_char,
) -> c_int {
    guard(ERROR_INTERNAL, || {
        // SAFETY: Same contract.
        let metadata = unsafe { metadata.as_mut() };
        // SAFETY: Same contract.
        let title = unsafe { read_text(title) };
        let (Some(metadata), Some(title)) = (metadata, title) else {
            return ERROR_ARGUMENT;
        };
        metadata.chapters.push((start, title.to_owned()));
        0
    })
}

/// Removes all the chapters.
///
/// # Safety
///
/// `metadata` must be null or valid, and not be in use elsewhere.
#[no_mangle]
pub unsafe extern "C" fn XmfMp4Metadata_RemoveChapters(metadata: *mut XmfMp4Metadata) {
    // SAFETY: Same contract.
    if let Some(metadata) = unsafe { metadata.as_mut() } {
        metadata.chapters.clear();
    }
}

/// Returns the number of covers.
///
/// # Safety
///
/// `metadata` must be null or valid.
#[no_mangle]
pub unsafe extern "C" fn XmfMp4Metadata_GetCoverCount(metadata: *const XmfMp4Metadata) -> u32 {
    // SAFETY: Same contract.
    unsafe { metadata.as_ref() }.map_or(0, |metadata| to_count(metadata.covers.len()))
}

/// Returns a cover and gives its size, or returns null without such a cover. The index starts at 0.
///
/// # Safety
///
/// `metadata` must be null or valid. `size` must be null or writable.
#[no_mangle]
pub unsafe extern "C" fn XmfMp4Metadata_GetCover(
    metadata: *const XmfMp4Metadata,
    index: u32,
    size: *mut usize,
) -> *const u8 {
    // SAFETY: Same contract.
    let cover = unsafe { metadata.as_ref() }.and_then(|metadata| get(&metadata.covers, index));
    if !size.is_null() {
        // SAFETY: The caller guarantees that it is writable.
        unsafe { size.write(cover.map_or(0, Vec::len)) };
    }
    cover.map_or(ptr::null(), |cover| cover.as_ptr())
}

/// Adds a cover. Returns 0 or an error.
///
/// # Safety
///
/// `metadata` must be null or valid, and not be in use elsewhere. `data` must be null or have `size` bytes.
#[no_mangle]
pub unsafe extern "C" fn XmfMp4Metadata_AddCover(metadata: *mut XmfMp4Metadata, data: *const u8, size: usize) -> c_int {
    guard(ERROR_INTERNAL, || {
        // SAFETY: Same contract.
        let metadata = unsafe { metadata.as_mut() };
        let (Some(metadata), false) = (metadata, data.is_null()) else {
            return ERROR_ARGUMENT;
        };
        if size > MAX_COVER_LEN {
            return ERROR_ARGUMENT;
        }
        // SAFETY: It is not null, and the caller guarantees the rest.
        let data = unsafe { slice::from_raw_parts(data, size) };
        if CoverFormat::detect(data).is_none() {
            return ERROR_UNSUPPORTED;
        }
        metadata.covers.push(data.to_vec());
        0
    })
}

/// Removes all the covers.
///
/// # Safety
///
/// `metadata` must be null or valid, and not be in use elsewhere.
#[no_mangle]
pub unsafe extern "C" fn XmfMp4Metadata_RemoveCovers(metadata: *mut XmfMp4Metadata) {
    // SAFETY: Same contract.
    if let Some(metadata) = unsafe { metadata.as_mut() } {
        metadata.covers.clear();
    }
}
