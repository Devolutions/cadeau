//! AES-128.

use xmf_mp4::file::BlockCipher;
use xmf_webm::FrameCipher;

use super::KEY_LEN;

pub(crate) use xmf_aes::{random_block, random_iv};

/// Key that is ready to use. Its bytes are erased from the memory at the end.
#[derive(Clone)]
pub(crate) struct Aes128(xmf_aes::Aes128);

impl Aes128 {
    #[allow(clippy::unnecessary_wraps)] // It is `None` without the feature.
    pub(crate) fn new(key: &[u8; KEY_LEN]) -> Option<Self> {
        Some(Self(xmf_aes::Aes128::new(key)))
    }
}

impl FrameCipher for Aes128 {
    fn apply(&mut self, iv: [u8; 8], data: &mut [u8]) {
        self.0.apply(iv, data);
    }
}

impl BlockCipher for Aes128 {
    fn encrypt_blocks(&self, blocks: &mut [[u8; 16]]) {
        self.0.encrypt_blocks(blocks);
    }

    fn decrypt_blocks(&self, blocks: &mut [[u8; 16]]) {
        self.0.decrypt_blocks(blocks);
    }
}
