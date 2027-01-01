//! Keys of the encrypted WebM files. See `XmfRecorder_SetEncryptionKey`, and `XmfWebMEncryption.h`.

#[cfg(feature = "encryption")]
#[path = "aes128.rs"]
mod cipher;
#[cfg(not(feature = "encryption"))]
#[path = "absent.rs"]
mod cipher;

use core::ffi::{c_char, c_int};
use core::{fmt, slice};

use xmf_webm::{remux_file_changed, Encryption, FrameCipher, ParseError, RemuxOptions, SegmentHeader, TrackEncoding};

use self::cipher::random_iv;
pub(crate) use self::cipher::Aes128;
use crate::webm_edit::to_edit_code;
use crate::webm_types::{ERROR_ARGUMENT, ERROR_INTERNAL, ERROR_UNSUPPORTED};
use crate::{guard, path};

pub(crate) const KEY_LEN: usize = 16;

/// Longest ID of a key.
const MAX_ID_LEN: usize = 64;

/// Key of a file, with its ID, which is in the file. The bytes of the key are erased from the memory at the end.
#[derive(Clone)]
pub(crate) struct Key {
    cipher: Aes128,
    id: Vec<u8>,
}

impl fmt::Debug for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Key")
    }
}

impl Key {
    /// Returns an error if the size of the ID is not valid, or if this library was built without encryption.
    pub(crate) fn new(key: &[u8; KEY_LEN], id: &[u8]) -> Result<Self, c_int> {
        if !(1..=MAX_ID_LEN).contains(&id.len()) {
            return Err(ERROR_ARGUMENT);
        }
        Ok(Self {
            cipher: Aes128::new(key).ok_or(ERROR_UNSUPPORTED)?,
            id: id.to_vec(),
        })
    }

    /// Does the same as [`new`](Self::new), but pointers that are null are arguments that are not valid.
    ///
    /// # Safety
    ///
    /// `key` must be null or readable for 16 bytes, and `id` for `id_len` bytes. They do not change meanwhile.
    pub(crate) unsafe fn from_c(key: *const u8, id: *const u8, id_len: u32) -> Result<Self, c_int> {
        // SAFETY: Same contract.
        let key = unsafe { key_from_c(key) }.ok_or(ERROR_ARGUMENT)?;
        let len = usize::try_from(id_len).map_err(|_| ERROR_ARGUMENT)?;
        if id.is_null() || len > MAX_ID_LEN {
            return Err(ERROR_ARGUMENT);
        }
        // SAFETY: It is not null, and the caller guarantees the rest.
        Self::new(key, unsafe { slice::from_raw_parts(id, len) })
    }

    /// Puts together the key that read a file, and the ID that this file has. The ID can be longer than those of the applications.
    pub(crate) fn of_file(cipher: Aes128, id: &[u8]) -> Self {
        Self {
            cipher,
            id: id.to_vec(),
        }
    }

    pub(crate) fn id(&self) -> &[u8] {
        &self.id
    }

    pub(crate) fn into_cipher(self) -> impl FrameCipher + Send + Sync + 'static {
        self.cipher
    }

    /// Prepares the encryption of a file. Returns `None` if the system has no random number.
    pub(crate) fn for_new_file(self) -> Option<FileKey> {
        Some(FileKey {
            first_iv: random_iv()?,
            encryption: Encryption::new(self.id),
            cipher: self.cipher,
        })
    }
}

/// What the muxer needs to encrypt one file. It cannot be used for a second one, which would have the same IVs.
pub(crate) struct FileKey {
    pub(crate) encryption: Encryption,
    pub(crate) cipher: Aes128,
    /// The next recording can have the same key, so this is random.
    pub(crate) first_iv: u64,
}

impl fmt::Debug for FileKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("FileKey")
    }
}

impl From<FileKey> for xmf_record::FileKey {
    fn from(key: FileKey) -> Self {
        Self::new(key.encryption, key.cipher, key.first_iv)
    }
}

/// # Safety
///
/// `key` must be null or readable for 16 bytes, which do not change during `'a`.
unsafe fn key_from_c<'a>(key: *const u8) -> Option<&'a [u8; KEY_LEN]> {
    // SAFETY: An array of bytes needs no alignment, and the caller guarantees the rest.
    unsafe { key.cast::<[u8; KEY_LEN]>().as_ref() }
}

/// Returns an error if the key is null, or if this library was built without encryption.
///
/// # Safety
///
/// `key` must be null or readable for 16 bytes, which do not change meanwhile.
pub(crate) unsafe fn cipher_from_c(key: *const u8) -> Result<Aes128, c_int> {
    // SAFETY: Same contract.
    let key = unsafe { key_from_c(key) }.ok_or(ERROR_ARGUMENT)?;
    Aes128::new(key).ok_or(ERROR_UNSUPPORTED)
}

/// Copies a file with another key. Without an old key, the file must not be encrypted, and without a new one, the copy is not.
/// Returns 0 or an error.
///
/// # Safety
///
/// The paths must be null or null-terminated strings. The keys must be null or readable for 16 bytes. `new_key_id` must be null
/// or readable for `new_key_id_size` bytes.
#[no_mangle]
pub unsafe extern "C" fn XmfWebM_ChangeKey(
    input_path: *const c_char,
    output_path: *const c_char,
    old_key: *const u8,
    new_key: *const u8,
    new_key_id: *const u8,
    new_key_id_size: u32,
) -> c_int {
    let result = guard(Err(ERROR_INTERNAL), || {
        // SAFETY: Same contract.
        let input = unsafe { path::from_c(input_path) }.ok_or(ERROR_ARGUMENT)?;
        // SAFETY: Same contract.
        let output = unsafe { path::from_c(output_path) }.ok_or(ERROR_ARGUMENT)?;
        // SAFETY: Same contract.
        let old_key = unsafe { key_from_c(old_key) };
        let new_key = if new_key.is_null() {
            None
        } else {
            // SAFETY: Same contract.
            let key = unsafe { Key::from_c(new_key, new_key_id, new_key_id_size) }?;
            Some(key.for_new_file().ok_or(ERROR_INTERNAL)?)
        };
        if old_key.is_none() && new_key.is_none() {
            return Err(ERROR_ARGUMENT);
        }
        let old_cipher = old_key
            .map(|key| Aes128::new(key).ok_or(ERROR_UNSUPPORTED))
            .transpose()?;
        let mut options = RemuxOptions::default();
        options.keep_all = true;
        remux_file_changed(input, output, options, |recording| {
            if let Some(id) = old_key_id(recording.header(), old_cipher.is_some())? {
                if let Some(cipher) = old_cipher {
                    recording.add_cipher(&id, cipher);
                }
            }
            if let Some(key) = new_key {
                recording.encrypt(key.encryption, key.cipher, key.first_iv);
            }
            Ok(())
        })
        .map_err(|error| to_edit_code(&error))
    });
    match result {
        Ok(()) => 0,
        Err(code) => code,
    }
}

/// Returns the ID of the key of a file. Fails unless there is one key for all the encrypted tracks, and the caller has it only if
/// there are some.
fn old_key_id(header: &SegmentHeader, has_key: bool) -> Result<Option<Vec<u8>>, ParseError> {
    let mut id: Option<&Vec<u8>> = None;
    for (index, track) in header.tracks.iter().enumerate() {
        let (Some(encryption), Some(number)) = (&track.encryption, header.track_number(index)) else {
            continue;
        };
        if !has_key || id.is_some_and(|id| *id != encryption.key_id) {
            return Err(ParseError::Encoded {
                track: number,
                encoding: TrackEncoding::Encrypted,
            });
        }
        id = Some(&encryption.key_id);
    }
    match header.track_number(0) {
        // The caller thinks that this file is encrypted.
        Some(track) if has_key && id.is_none() => Err(ParseError::WrongKey { track }),
        _ => Ok(id.cloned()),
    }
}
