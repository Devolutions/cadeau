//! Changes in a finished WebM or Matroska file. See `XmfWebMEdit.h`.

use core::ffi::{c_char, c_int};
use core::ptr;
use std::fs::File;
use std::path::PathBuf;

use xmf_webm::{Attachment, ChangeError, Changes, Chapter, ChapterList, Edition, Reader, Tag};

use crate::webm_reader::to_code;
use crate::webm_types::{
    checked_size, ERROR_ARGUMENT, ERROR_INTERNAL, ERROR_NO_ROOM, ERROR_OPEN, ERROR_READ, ERROR_SIGNATURE, ERROR_WRITE,
};
use crate::webm_writer::{text, to_chapter, to_tag};
use crate::{guard, path, XmfWebMAttachment, XmfWebMChapter, XmfWebMTag};

/// What to change in a file.
#[derive(Debug, Default)]
pub struct XmfWebMChanges {
    title: Option<String>,
    removes_all_tags: bool,
    removed_tags: Vec<Vec<u8>>,
    tags: Vec<Tag>,
    chapters: Option<Vec<Chapter>>,
    removed_files: Vec<usize>,
    files: Vec<(Attachment, PathBuf)>,
}

impl XmfWebMChanges {
    /// Returns the tags of the file after the changes.
    fn change_tags(&self, mut tags: Vec<Tag>) -> Vec<Tag> {
        if self.removes_all_tags {
            tags.clear();
        }
        for tag in tags.iter_mut().filter(|tag| tag.targets.is_empty()) {
            tag.simple_tags.retain(|tag| !self.removed_tags.contains(&tag.name));
        }
        tags.retain(|tag| !tag.simple_tags.is_empty());
        tags.extend(self.tags.iter().cloned());
        tags
    }

    fn apply(&self, path: PathBuf) -> Result<(), c_int> {
        let mut changes = Changes::new();
        if let Some(title) = &self.title {
            changes.set_title(title);
        }
        if self.removes_all_tags || !self.removed_tags.is_empty() || !self.tags.is_empty() {
            let file = File::open(&path).map_err(|_| ERROR_OPEN)?;
            let reader = Reader::new_complete(file).map_err(|error| to_code(&error))?;
            changes.set_tags(self.change_tags(reader.header().tags.clone()));
        }
        if let Some(chapters) = &self.chapters {
            changes.set_chapters(vec![ChapterList::new(Edition::default(), chapters.clone())]);
        }
        for index in &self.removed_files {
            changes.remove_attachment(*index);
        }
        for (attachment, path) in &self.files {
            let file = File::open(path).map_err(|_| ERROR_OPEN)?;
            let mut attachment = attachment.clone();
            attachment.size = file.metadata().map_err(|_| ERROR_READ)?.len();
            changes.add_attachment(attachment, file);
        }
        if !path.is_file() {
            return Err(ERROR_OPEN);
        }
        changes.apply_to_file(path).map_err(|error| match error {
            ChangeError::Parse(error) => to_code(&error),
            ChangeError::Header(_) | ChangeError::NoAttachment(_) => ERROR_ARGUMENT,
            ChangeError::Attachment(_) => ERROR_READ,
            ChangeError::Unfinished | ChangeError::NoRoom => ERROR_NO_ROOM,
            ChangeError::Signed => ERROR_SIGNATURE,
            ChangeError::Io(_) => ERROR_WRITE,
            _ => ERROR_INTERNAL,
        })
    }
}

/// Runs `body` with the changes. Returns 0 or an error.
///
/// # Safety
///
/// `changes` must be null or valid, and not be in use elsewhere.
unsafe fn with(changes: *mut XmfWebMChanges, body: impl FnOnce(&mut XmfWebMChanges) -> Result<(), c_int>) -> c_int {
    guard(ERROR_INTERNAL, || {
        // SAFETY: Same contract.
        let changes = unsafe { changes.as_mut() }.ok_or(ERROR_ARGUMENT);
        changes.and_then(body).map_or_else(|error| error, |()| 0)
    })
}

/// Creates an object that changes nothing yet. Returns null after an error.
#[no_mangle]
pub extern "C" fn XmfWebMChanges_New() -> *mut XmfWebMChanges {
    guard(ptr::null_mut(), || Box::into_raw(Box::default()))
}

/// Frees the changes.
///
/// # Safety
///
/// `changes` must be null or come from [`XmfWebMChanges_New`]. It cannot be used any more.
#[no_mangle]
pub unsafe extern "C" fn XmfWebMChanges_Free(changes: *mut XmfWebMChanges) {
    if !changes.is_null() {
        guard((), || {
            // SAFETY: The caller gives back the box that `XmfWebMChanges_New` returned.
            drop(unsafe { Box::from_raw(changes) });
        });
    }
}

/// Replaces the title. Returns 0 or an error.
///
/// # Safety
///
/// `changes` must be null or valid, and not be in use elsewhere. `title` must be null or a null-terminated string.
#[no_mangle]
pub unsafe extern "C" fn XmfWebMChanges_SetTitle(changes: *mut XmfWebMChanges, title: *const c_char) -> c_int {
    let body = |changes: &mut XmfWebMChanges| {
        // SAFETY: Same contract.
        let title = unsafe { text(title) }.ok_or(ERROR_ARGUMENT)?.unwrap_or_default();
        changes.title = Some(String::from_utf8(title).map_err(|_| ERROR_ARGUMENT)?);
        Ok(())
    };
    // SAFETY: Same contract.
    unsafe { with(changes, body) }
}

/// Removes the tags about the whole file that have a name, or all the tags. Returns 0 or an error.
///
/// # Safety
///
/// `changes` must be null or valid, and not be in use elsewhere. `name` must be null or a null-terminated string.
#[no_mangle]
pub unsafe extern "C" fn XmfWebMChanges_RemoveTags(changes: *mut XmfWebMChanges, name: *const c_char) -> c_int {
    let body = |changes: &mut XmfWebMChanges| {
        if name.is_null() {
            changes.removes_all_tags = true;
        } else {
            // SAFETY: Same contract.
            let name = unsafe { text(name) }.flatten().ok_or(ERROR_ARGUMENT)?;
            changes.removed_tags.push(name);
        }
        Ok(())
    };
    // SAFETY: Same contract.
    unsafe { with(changes, body) }
}

/// Adds a tag about the whole file. Returns 0 or an error.
///
/// # Safety
///
/// `changes` must be null or valid, and not be in use elsewhere. `tag` must be null or readable for the size at its start, its
/// texts must be null or null-terminated strings, and its data must be readable.
#[no_mangle]
pub unsafe extern "C" fn XmfWebMChanges_AddTag(changes: *mut XmfWebMChanges, tag: *const XmfWebMTag) -> c_int {
    let body = |changes: &mut XmfWebMChanges| {
        // SAFETY: Same contract.
        let (track, tag) = unsafe { to_tag(tag) }.ok_or(ERROR_ARGUMENT)?;
        if track != 0 {
            return Err(ERROR_ARGUMENT);
        }
        changes.tags.push(tag);
        Ok(())
    };
    // SAFETY: Same contract.
    unsafe { with(changes, body) }
}

/// Removes all the chapters of the file. Returns 0 or an error.
///
/// # Safety
///
/// `changes` must be null or valid, and not be in use elsewhere.
#[no_mangle]
pub unsafe extern "C" fn XmfWebMChanges_RemoveChapters(changes: *mut XmfWebMChanges) -> c_int {
    let body = |changes: &mut XmfWebMChanges| {
        changes.chapters.get_or_insert_with(Vec::new);
        Ok(())
    };
    // SAFETY: Same contract.
    unsafe { with(changes, body) }
}

/// Adds a chapter to those that replace the ones of the file. Returns 0 or an error.
///
/// # Safety
///
/// `changes` must be null or valid, and not be in use elsewhere. `chapter` must be null or readable for the size at its start,
/// and its texts must be null or null-terminated strings.
#[no_mangle]
pub unsafe extern "C" fn XmfWebMChanges_AddChapter(
    changes: *mut XmfWebMChanges,
    chapter: *const XmfWebMChapter,
) -> c_int {
    let body = |changes: &mut XmfWebMChanges| {
        // SAFETY: Same contract.
        let chapter = unsafe { to_chapter(chapter) }.ok_or(ERROR_ARGUMENT)?;
        changes.chapters.get_or_insert_with(Vec::new).push(chapter);
        Ok(())
    };
    // SAFETY: Same contract.
    unsafe { with(changes, body) }
}

/// Removes an attached file. Returns 0 or an error.
///
/// # Safety
///
/// `changes` must be null or valid, and not be in use elsewhere.
#[no_mangle]
pub unsafe extern "C" fn XmfWebMChanges_RemoveAttachment(changes: *mut XmfWebMChanges, index: u32) -> c_int {
    let body = |changes: &mut XmfWebMChanges| {
        let index = usize::try_from(index).map_err(|_| ERROR_ARGUMENT)?;
        changes.removed_files.push(index);
        Ok(())
    };
    // SAFETY: Same contract.
    unsafe { with(changes, body) }
}

/// Attaches the file at `path`, which is read later. Returns 0 or an error.
///
/// # Safety
///
/// `changes` must be null or valid, and not be in use elsewhere. `attachment` must be null or readable for the size at its start,
/// and its texts must be null or null-terminated strings. `path` must be null or a null-terminated string.
#[no_mangle]
pub unsafe extern "C" fn XmfWebMChanges_AddAttachment(
    changes: *mut XmfWebMChanges,
    attachment: *const XmfWebMAttachment,
    path: *const c_char,
) -> c_int {
    let body = |changes: &mut XmfWebMChanges| {
        // SAFETY: Same contract.
        unsafe { checked_size(attachment) }.ok_or(ERROR_ARGUMENT)?;
        // SAFETY: The structure has all the fields.
        let info = unsafe { attachment.read() };
        // SAFETY: Same contract.
        let path = unsafe { path::from_c(path) }.ok_or(ERROR_ARGUMENT)?;
        // SAFETY: Same contract.
        let name = unsafe { text(info.name) }.flatten().ok_or(ERROR_ARGUMENT)?;
        // SAFETY: Same contract.
        let media_type = unsafe { text(info.media_type) }.ok_or(ERROR_ARGUMENT)?;
        // SAFETY: Same contract.
        let description = unsafe { text(info.description) }.ok_or(ERROR_ARGUMENT)?;
        let mut attachment = Attachment::new("", "", 0);
        attachment.name = name;
        attachment.media_type = media_type.unwrap_or_else(|| b"application/octet-stream".to_vec());
        attachment.description = description;
        changes.files.push((attachment, path));
        Ok(())
    };
    // SAFETY: Same contract.
    unsafe { with(changes, body) }
}

/// Changes the file at `path`. Returns 0 or an error.
///
/// # Safety
///
/// `changes` must be null or valid, and not be in use elsewhere. `path` must be null or a null-terminated string.
#[no_mangle]
pub unsafe extern "C" fn XmfWebMChanges_Apply(changes: *mut XmfWebMChanges, path: *const c_char) -> c_int {
    let body = |changes: &mut XmfWebMChanges| {
        // SAFETY: Same contract.
        let path = unsafe { path::from_c(path) }.ok_or(ERROR_ARGUMENT)?;
        changes.apply(path)
    };
    // SAFETY: Same contract.
    unsafe { with(changes, body) }
}
