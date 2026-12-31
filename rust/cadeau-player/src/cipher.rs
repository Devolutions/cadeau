//! AES-128 in counter mode, to read the events of encrypted recordings.

use std::fmt;

use aes::cipher::{BlockCipherEncrypt, KeyInit};
use xmf_webm::FrameCipher;

/// Key that is ready to use. It is erased from the memory at the end.
pub(crate) struct Aes128(Box<aes::Aes128>);

impl Aes128 {
    pub(crate) fn new(key: &[u8; 16]) -> Self {
        Self(Box::new(aes::Aes128::new(key.into())))
    }
}

impl fmt::Debug for Aes128 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Not the key.
        f.write_str("Aes128")
    }
}

impl FrameCipher for Aes128 {
    fn apply(&mut self, iv: [u8; 8], data: &mut [u8]) {
        for (number, part) in (0u64..).zip(data.chunks_mut(16)) {
            let mut block = [0; 16];
            block[..8].copy_from_slice(&iv);
            block[8..].copy_from_slice(&number.to_be_bytes());
            let mut block = block.into();
            self.0.encrypt_block(&mut block);
            for (byte, mask) in part.iter_mut().zip(block) {
                *byte ^= mask;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_gives_the_same_result_as_the_library() {
        let key = [3; 16];
        for len in [0, 1, 15, 16, 17, 100, 5000] {
            let mut data: Vec<u8> = (0..=255).cycle().take(len).collect();
            let mut expected = data.clone();
            Aes128::new(&key).apply([0xFF, 1, 2, 3, 4, 5, 6, 7], &mut data);
            xmf_aes::Aes128::new(&key).apply([0xFF, 1, 2, 3, 4, 5, 6, 7], &mut expected);
            assert_eq!(data, expected);
        }
        assert_eq!(format!("{:?}", Aes128::new(&key)), "Aes128");
    }
}
