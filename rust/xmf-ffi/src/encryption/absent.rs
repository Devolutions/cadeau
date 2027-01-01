//! Replaces AES when this library is built without the feature `encryption`.

use xmf_mp4::file::BlockCipher;
use xmf_webm::FrameCipher;

use super::KEY_LEN;

/// There is never a key, so that nothing can be written in clear by mistake.
#[derive(Clone)]
pub(crate) struct Aes128(Never);

/// It is private, so that the compiler does not warn about the code that has a key.
#[derive(Clone)]
enum Never {}

impl Aes128 {
    pub(crate) fn new(_: &[u8; KEY_LEN]) -> Option<Self> {
        None
    }
}

impl FrameCipher for Aes128 {
    fn apply(&mut self, _: [u8; 8], _: &mut [u8]) {
        match self.0 {}
    }
}

pub(crate) fn random_iv() -> Option<u64> {
    None
}

pub(crate) fn random_block() -> Option<[u8; 16]> {
    None
}

impl BlockCipher for Aes128 {
    fn encrypt_blocks(&self, _: &mut [[u8; 16]]) {
        match self.0 {}
    }

    fn decrypt_blocks(&self, _: &mut [[u8; 16]]) {
        match self.0 {}
    }
}
