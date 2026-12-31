//! Replaces AES when this library is built without the feature `encryption`.

use xmf_webm::FrameCipher;

use super::KEY_LEN;

/// There is never a key, so that nothing can be written in clear by mistake.
#[derive(Clone)]
pub(crate) enum Aes128 {}

impl Aes128 {
    pub(crate) fn new(_: &[u8; KEY_LEN]) -> Option<Self> {
        None
    }
}

impl FrameCipher for Aes128 {
    fn apply(&mut self, _: [u8; 8], _: &mut [u8]) {
        match *self {}
    }
}

pub(crate) fn random_iv() -> Option<u64> {
    None
}
