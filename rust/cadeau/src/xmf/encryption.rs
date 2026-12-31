//! Encrypts and decrypts WebM files, with AES-128 as WebM defines it. Browsers can play such files with Clear Key.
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

use xmf_sys::XmfWebM_ChangeKey;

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
    /// The ID has from 1 to 64 bytes. The functions that receive the key check this.
    pub fn new(key: [u8; 16], id: impl Into<Vec<u8>>) -> Self {
        Self { key, id: id.into() }
    }

    pub fn id(&self) -> &[u8] {
        &self.id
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_key_is_not_shown() {
        let key = EncryptionKey::new([251; 16], [1, 2]);
        assert_eq!(format!("{key:?}"), "EncryptionKey { id: [1, 2], .. }");
    }
}
