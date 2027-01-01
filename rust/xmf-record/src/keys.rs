//! Keys of the encrypted and signed recordings. The algorithms come from the caller, so that a program only has those that it uses.

use core::fmt;

use xmf_webm::{Encryption, FrameCipher, FrameHasher, FrameSigner};

/// What encrypts one file. A second one needs another start, even with the same key.
pub struct FileKey {
    pub(crate) encryption: Encryption,
    pub(crate) cipher: Cipher,
    pub(crate) first_iv: u64,
}

impl FileKey {
    /// `encryption` has the ID of the key, and `cipher` is AES-128 with it. `first_iv` must be a random number.
    pub fn new(encryption: Encryption, cipher: impl FrameCipher + Send + Sync + 'static, first_iv: u64) -> Self {
        Self {
            encryption,
            cipher: Cipher(Box::new(cipher)),
            first_iv,
        }
    }
}

impl fmt::Debug for FileKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("FileKey")
    }
}

pub(crate) struct Cipher(Box<dyn FrameCipher + Send + Sync>);

impl FrameCipher for Cipher {
    fn apply(&mut self, iv: [u8; 8], data: &mut [u8]) {
        self.0.apply(iv, data);
    }
}

/// What signs a recording.
pub struct Signer(Box<dyn FrameSigner + Send + Sync>);

impl Signer {
    /// `signer` has the private key.
    pub fn new(signer: impl FrameSigner + Send + Sync + 'static) -> Self {
        Self(Box::new(signer))
    }
}

impl fmt::Debug for Signer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Signer")
    }
}

impl FrameHasher for Signer {
    fn sha256(&self, data: &[u8]) -> [u8; 32] {
        self.0.sha256(data)
    }
}

impl FrameSigner for Signer {
    fn algorithm(&self) -> &str {
        self.0.algorithm()
    }

    fn sign(&self, message: &[u8]) -> Option<Vec<u8>> {
        self.0.sign(message)
    }
}
