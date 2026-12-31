//! AES-128 in counter mode, from `picky`.

use cipher::{InnerIvInit, KeyInit, StreamCipher};
use picky::ssh::private_key::Aes128Ctr;
use xmf_webm::FrameCipher;

use super::KEY_LEN;

/// Key that is ready to use. Its bytes are erased from the memory at the end.
///
/// It is in a box because moving it would leave copies, which are not erased.
#[derive(Clone)]
pub(crate) struct Aes128(Box<aes::Aes128>);

// The counter mode also erases the block that it did not use, and the rest of its state is in the file.
const _: () = {
    const fn assert_erased<T: cipher::zeroize::ZeroizeOnDrop>() {}
    assert_erased::<aes::Aes128>();
};

/// Starts the counter mode at a block.
fn start_at(key: &aes::Aes128, counter: [u8; 16]) -> Aes128Ctr {
    Aes128Ctr::from_core(InnerIvInit::inner_iv_init(key.clone(), &counter.into()))
}

impl Aes128 {
    #[allow(clippy::unnecessary_wraps)] // It is `None` without the feature.
    pub(crate) fn new(key: &[u8; KEY_LEN]) -> Option<Self> {
        Some(Self(Box::new(aes::Aes128::new(key.into()))))
    }
}

impl FrameCipher for Aes128 {
    fn apply(&mut self, iv: [u8; 8], data: &mut [u8]) {
        let mut counter = [0; 16];
        counter[..8].copy_from_slice(&iv);
        start_at(&self.0, counter).apply_keystream(data);
    }
}

pub(crate) fn random_iv() -> Option<u64> {
    getrandom::u64().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(hex: &str) -> Vec<u8> {
        let digits: Vec<u8> = hex
            .chars()
            .filter_map(|digit| digit.to_digit(16))
            .map(|digit| u8::try_from(digit).unwrap_or(0))
            .collect();
        digits.chunks(2).map(|pair| pair[0] << 4 | pair[1]).collect()
    }

    /// AES-128 of blocks, with the vectors of NIST in SP 800-38A, F.1.1. In counter mode, a block of zeros gives the encrypted
    /// counter.
    #[test]
    fn the_counter_is_the_iv_and_the_number_of_the_block() {
        let key = bytes("2b7e151628aed2a6abf7158809cf4f3c");
        let mut cipher = Aes128::new(&key.try_into().expect("16 bytes")).expect("it is supported");
        let mut encrypted = [0; 40];
        cipher.apply([1, 2, 3, 4, 5, 6, 7, 8], &mut encrypted);
        let reference = |number: u8| {
            use cipher::BlockCipherEncrypt;
            let mut block = [0; 16];
            block[..8].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
            block[15] = number;
            let mut block = block.into();
            cipher.0.encrypt_block(&mut block);
            <[u8; 16]>::from(block)
        };
        assert_eq!(encrypted[..16], reference(0));
        assert_eq!(encrypted[16..32], reference(1));
        assert_eq!(encrypted[32..], reference(2)[..8]);
    }

    #[test]
    fn it_gives_the_results_of_nist() {
        // SP 800-38A, F.5.1.
        let key: [u8; 16] = bytes("2b7e151628aed2a6abf7158809cf4f3c").try_into().expect("16 bytes");
        let counter: [u8; 16] = bytes("f0f1f2f3f4f5f6f7f8f9fafbfcfdfeff").try_into().expect("16 bytes");
        let mut data = bytes(
            "6bc1bee22e409f96e93d7e117393172a ae2d8a571e03ac9c9eb76fac45af8e51
             30c81c46a35ce411e5fbc1191a0a52ef f69f2445df4f9b17ad2b417be66c3710",
        );
        let cipher = Aes128::new(&key).expect("it is supported");
        start_at(&cipher.0, counter).apply_keystream(&mut data);
        let expected = "874d6191b620e3261bef6864990db6ce 9806f66b7970fdff8617187bb9fffdff
                        5ae4df3edbd5d35e5b4f09020db03eab 1e031dda2fbe03d1792170a0f3009cee";
        assert_eq!(data, bytes(expected));
    }
}
