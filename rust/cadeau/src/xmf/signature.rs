//! Signs WebM files with Ed25519, and checks that nobody changed them.
//!
//! [`RecorderBuilder::signing_key`](crate::xmf::recorder::RecorderBuilder::signing_key) signs a recording with a private key, every 10
//! seconds and at the end. Anyone who has the public key can check the file with [`webm_check_signature`], even an encrypted one without
//! its key.
//!
//! This proves that the one who recorded had the private key, and that the frames, their times, the settings of the tracks, the tags,
//! the chapters, the title and the date are as they were. It does not prove when the file was recorded: whoever has the private key
//! can write any date, and sign anything.
//!
//! A repaired file keeps its signatures, which stay right up to the first damage. All the other copies have none, since they are not
//! what was signed.

use core::fmt;
use std::path::Path;

use xmf_sys::{XmfWebMSignatureInfo, XmfWebM_CheckSignature, XmfWebM_GetPublicKey};

use crate::xmf::webm::WebmError;
use crate::xmf::webm_edit::to_c_path;

/// Private key: 32 bytes from a random generator that is made for keys. Keep it where only the recorder can read it.
///
/// The library cannot erase all of its copies from the memory, nor this one.
#[derive(Clone, PartialEq, Eq)]
pub struct SigningKey([u8; 32]);

impl SigningKey {
    pub fn new(key: [u8; 32]) -> Self {
        Self(key)
    }

    /// Returns the key for [`webm_check_signature`].
    ///
    /// # Errors
    ///
    /// Fails with [`WebmError::Unsupported`] if the library was built without signatures.
    pub fn public_key(&self) -> Result<[u8; 32], WebmError> {
        let mut public_key = [0; 32];
        // SAFETY: Both have 32 bytes.
        let result = unsafe { XmfWebM_GetPublicKey(self.as_ptr(), public_key.as_mut_ptr()) };
        WebmError::check(result).map(|_| public_key)
    }

    /// The pointer is valid as long as this key.
    pub(super) fn as_ptr(&self) -> *const u8 {
        self.0.as_ptr()
    }
}

/// Never shows the key.
impl fmt::Debug for SigningKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SigningKey").finish_non_exhaustive()
    }
}

/// What the signatures of a file prove.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct WebmSignature {
    /// Time up to which nothing was changed, in nanoseconds. With [`has_end`](Self::has_end), it is the end of the recording.
    pub time_ns: u64,
    /// Whether the end of the recording is signed too. If not, the recording was interrupted or is not finished, or somebody
    /// removed the end: this looks the same.
    pub has_end: bool,
}

/// Checks that a file is as the owner of a key signed it. This reads the whole file.
///
/// The public key must come from someone you trust, not from the file or its sender. Look at [`WebmSignature::has_end`] too: a file
/// without its end is not an error.
///
/// # Errors
///
/// [`WebmError::Signature`] means that the file is not signed, was changed or is damaged, or that another key signed it.
/// [`WebmError::Unsupported`] means that the library was built without signatures.
pub fn webm_check_signature(path: impl AsRef<Path>, public_key: &[u8; 32]) -> Result<WebmSignature, WebmError> {
    let path = to_c_path(path.as_ref())?;
    let mut info = XmfWebMSignatureInfo::default();
    // SAFETY: The path is null-terminated, the key has 32 bytes, and the structure has its size.
    let result = unsafe { XmfWebM_CheckSignature(path.as_ptr(), public_key.as_ptr(), &mut info) };
    WebmError::check(result).map(|_| WebmSignature {
        time_ns: info.time,
        has_end: info.has_end != 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_key_is_not_shown() {
        assert_eq!(format!("{:?}", SigningKey::new([251; 32])), "SigningKey { .. }");
    }
}
