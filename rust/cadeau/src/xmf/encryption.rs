//! Encrypts and decrypts WebM and MP4 files, with AES-128 as their standards define it. Browsers can play such files with Clear Key.
//!
//! The times and sizes of the frames, the tags, the chapters, the title and the ID of the key are not hidden. Nor does this tell
//! whether somebody changed the file: see [`signature`](crate::xmf::signature).
//!
//! Files that the first versions encrypted can lose sound or pictures in browsers. [`webm_change_key`] makes a right copy, also with
//! the same key.
//!
//! [`RecorderBuilder::encryption`](crate::xmf::recorder::RecorderBuilder::encryption) makes such recordings, and
//! [`WebmReader::add_key`](crate::xmf::webm::WebmReader::add_key) reads them.

use core::fmt;
use std::path::Path;
use std::ptr;

use xmf_sys::{
    XmfMp4Key, XmfMp4_ChangeKey, XmfMp4_GetKeyIds, XmfWebM_ChangeKey, XMF_MP4_SCHEME_CBCS, XMF_MP4_SCHEME_CENC,
};

use crate::xmf::webm::WebmError;
use crate::xmf::webm_edit::to_c_path;

/// Key of a file, and its ID, which is in the file and tells the application which key it needs.
///
/// Prefer a new random key for each recording, and a random GUID as its ID. Keep the keys: nothing can read a recording without
/// its key.
///
/// The library erases its copies of the key from the memory, but not this one.
#[derive(Clone, PartialEq, Eq)]
pub struct EncryptionKey {
    key: [u8; 16],
    id: Vec<u8>,
}

impl EncryptionKey {
    /// The ID has from 1 to 64 bytes, and 16 bytes for MP4 files. The functions that receive the key check this.
    pub fn new(key: [u8; 16], id: impl Into<Vec<u8>>) -> Self {
        Self { key, id: id.into() }
    }

    pub fn id(&self) -> &[u8] {
        &self.id
    }

    /// Returns the key for the MP4 functions. Fails if the ID does not have 16 bytes.
    fn as_mp4(&self) -> Result<XmfMp4Key, WebmError> {
        let id = self.id[..].try_into().map_err(|_| WebmError::BadArgument)?;
        Ok(XmfMp4Key { id, key: self.key })
    }

    /// Returns the key, the ID and its size. The pointers are valid as long as this key.
    pub(super) fn as_raw(&self) -> (*const u8, *const u8, u32) {
        // One that is too large is refused.
        let size = u32::try_from(self.id.len()).unwrap_or(0);
        (self.key.as_ptr(), self.id.as_ptr(), size)
    }
}

/// Never shows the key.
impl fmt::Debug for EncryptionKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EncryptionKey")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

/// Copies a WebM file with another key, without encoding it again. The input does not change: delete it if it must not stay.
///
/// `old_key` is `None` if the input is not encrypted. Without `new_key`, **anyone can read the copy**.
///
/// # Errors
///
/// [`WebmError::Encoded`] means that the input needs a key, or several ones, and [`WebmError::WrongKey`] that the old key is wrong,
/// or that the input is not encrypted. The output is not touched then. In a file without video, a wrong key is not found, and
/// gives noise. [`WebmError::BadArgument`] means that there is no key at all, or that an ID is not valid.
pub fn webm_change_key(
    input: impl AsRef<Path>,
    output: impl AsRef<Path>,
    old_key: Option<&[u8; 16]>,
    new_key: Option<&EncryptionKey>,
) -> Result<(), WebmError> {
    let input = to_c_path(input.as_ref())?;
    let output = to_c_path(output.as_ref())?;
    let old_key = old_key.map_or(ptr::null(), |key| key.as_ptr());
    let (key, id, id_size) = new_key.map_or((ptr::null(), ptr::null(), 0), EncryptionKey::as_raw);
    // SAFETY: The paths are null-terminated, the keys are null or have 16 bytes, and the ID has this size.
    let result = unsafe { XmfWebM_ChangeKey(input.as_ptr(), output.as_ptr(), old_key, key, id, id_size) };
    WebmError::check(result).map(|_| ())
}

/// How [`mp4_change_key`] encrypts. Programs that play encrypted files know both.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mp4Scheme {
    /// Counter mode. This is the oldest one: almost all the programs have it, such as FFmpeg and browsers, but not those of Apple.
    #[default]
    Cenc,
    /// Chained blocks. Only one block of 16 bytes out of ten is encrypted in the pictures. The programs of Apple need it.
    Cbcs,
}

/// Copies an MP4 file with another key, without encoding it again. The input does not change: delete it if it must not stay.
///
/// The pictures, the sound and the subtitles are encrypted. Anyone can still read the times and the sizes of the frames, the codecs, the
/// tags, the covers, the chapters and the IDs of the keys. Nor does this tell whether somebody changed the file.
///
/// `old_keys` has those that the input needs, and is empty if it is not encrypted. Others are not used. Without `new_key`, **anyone can read
/// the copy**. Nothing tells that an old key is wrong: the copy then only has noise.
///
/// FFmpeg does not decrypt subtitles, and cannot read sound in ALAC or without compression once it is encrypted.
///
/// # Errors
///
/// [`WebmError::Encoded`] means that the input needs another key, or is encrypted in a way that is not supported, and
/// [`WebmError::WrongKey`] that there are old keys but the input is not encrypted. The output is not touched then.
/// [`WebmError::BadArgument`] means that there is no key at all, or that an ID does not have 16 bytes.
pub fn mp4_change_key(
    input: impl AsRef<Path>,
    output: impl AsRef<Path>,
    old_keys: &[EncryptionKey],
    new_key: Option<&EncryptionKey>,
    scheme: Mp4Scheme,
) -> Result<(), WebmError> {
    let input = to_c_path(input.as_ref())?;
    let output = to_c_path(output.as_ref())?;
    let old_keys = old_keys
        .iter()
        .map(EncryptionKey::as_mp4)
        .collect::<Result<Vec<_>, _>>()?;
    let count = u32::try_from(old_keys.len()).map_err(|_| WebmError::BadArgument)?;
    let new_key = new_key.map(EncryptionKey::as_mp4).transpose()?;
    let new_key = new_key.as_ref().map_or(ptr::null(), |key| -> *const XmfMp4Key { key });
    let scheme = match scheme {
        Mp4Scheme::Cenc => XMF_MP4_SCHEME_CENC,
        Mp4Scheme::Cbcs => XMF_MP4_SCHEME_CBCS,
    };
    // SAFETY: The paths are null-terminated, there are `count` old keys, and the new one is null or valid.
    let result = unsafe {
        XmfMp4_ChangeKey(
            input.as_ptr(),
            output.as_ptr(),
            old_keys.as_ptr(),
            count,
            new_key,
            scheme,
        )
    };
    WebmError::check(result).map(drop)
}

/// Returns the IDs of the keys that an MP4 file needs. There are none if it is not encrypted.
pub fn mp4_key_ids(path: impl AsRef<Path>) -> Result<Vec<[u8; 16]>, WebmError> {
    let path = to_c_path(path.as_ref())?;
    let mut ids = vec![[0; 16]; 8];
    loop {
        let capacity = u32::try_from(ids.len()).unwrap_or(u32::MAX);
        // SAFETY: The path is null-terminated, and there is room for `capacity` IDs.
        let count = unsafe { XmfMp4_GetKeyIds(path.as_ptr(), ids.as_mut_ptr().cast(), capacity) };
        let count = usize::try_from(WebmError::check(count)?).unwrap_or(0);
        let is_complete = count <= ids.len();
        ids.resize(count, [0; 16]);
        if is_complete {
            return Ok(ids);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_key_is_not_shown() {
        let key = EncryptionKey::new([251; 16], [1, 2]);
        assert_eq!(format!("{key:?}"), "EncryptionKey { id: [1, 2], .. }");
    }
}
