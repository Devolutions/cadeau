//! AES-128, from `picky`, for the encrypted WebM and MP4 files.

#![forbid(unsafe_code)]

use std::fmt;

use cipher::{Array, BlockCipherDecrypt, BlockCipherEncrypt, InnerIvInit, KeyInit, StreamCipher};
use picky::ssh::private_key::Aes128Ctr;
use xmf_mp4::file::BlockCipher;
use xmf_webm::FrameCipher;

/// Size of a key in bytes.
pub const KEY_LEN: usize = 16;

/// Key that is ready to use. Its bytes are erased from the memory at the end.
///
/// The bytes that the caller has are not erased.
#[derive(Clone)]
pub struct Aes128(
    // Moving it without a box would leave copies, which are not erased.
    Box<aes::Aes128>,
);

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
    /// Prepares a key.
    #[must_use]
    pub fn new(key: &[u8; KEY_LEN]) -> Self {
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
        let mut counter = [0; 16];
        counter[..8].copy_from_slice(&iv);
        start_at(&self.0, counter).apply_keystream(data);
    }
}

impl BlockCipher for Aes128 {
    fn encrypt_blocks(&self, blocks: &mut [[u8; 16]]) {
        self.0.encrypt_blocks(Array::cast_slice_from_core_mut(blocks));
    }

    fn decrypt_blocks(&self, blocks: &mut [[u8; 16]]) {
        self.0.decrypt_blocks(Array::cast_slice_from_core_mut(blocks));
    }
}

/// Returns the first IV of a file, or `None` if the system has no random number.
///
/// Two files can have the same key, but no two frames can have both the same key and the same IV.
#[must_use]
pub fn random_iv() -> Option<u64> {
    getrandom::u64().ok()
}

/// Returns the IV of all the packets of a file, or `None` if the system has no random number.
#[must_use]
pub fn random_block() -> Option<[u8; 16]> {
    let mut block = [0; 16];
    getrandom::fill(&mut block).ok()?;
    Some(block)
}

/// Returns an ID for a key, or `None` if the system has no random number.
#[must_use]
pub fn random_key_id() -> Option<[u8; 16]> {
    random_block()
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
        let mut cipher = Aes128::new(&key.try_into().expect("16 bytes"));
        let mut encrypted = [0; 40];
        cipher.apply([1, 2, 3, 4, 5, 6, 7, 8], &mut encrypted);
        let reference = |number: u8| {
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
        let cipher = Aes128::new(&key);
        start_at(&cipher.0, counter).apply_keystream(&mut data);
        let expected = "874d6191b620e3261bef6864990db6ce 9806f66b7970fdff8617187bb9fffdff
                        5ae4df3edbd5d35e5b4f09020db03eab 1e031dda2fbe03d1792170a0f3009cee";
        assert_eq!(data, bytes(expected));
    }
    /// SP 800-38A, F.1.1 and F.1.2.
    #[test]
    fn blocks_are_those_of_nist() {
        let key: [u8; 16] = bytes("2b7e151628aed2a6abf7158809cf4f3c").try_into().expect("16 bytes");
        let clear = [
            0x6bc1_bee2_2e40_9f96_e93d_7e11_7393_172au128,
            0xae2d_8a57_1e03_ac9c_9eb7_6fac_45af_8e51,
        ];
        let encrypted = [
            0x3ad7_7bb4_0d7a_3660_a89e_caf3_2466_ef97u128,
            0xf5d3_d585_03b9_699d_e785_895a_96fd_baaf,
        ];
        let cipher = Aes128::new(&key);
        let mut blocks = clear.map(u128::to_be_bytes);
        cipher.encrypt_blocks(&mut blocks);
        assert_eq!(blocks, encrypted.map(u128::to_be_bytes));
        cipher.decrypt_blocks(&mut blocks);
        assert_eq!(blocks, clear.map(u128::to_be_bytes));
    }

    #[test]
    fn the_key_is_never_shown() {
        assert_eq!(format!("{:?}", Aes128::new(&[7; KEY_LEN])), "Aes128");
    }

    #[test]
    fn random_values_differ() {
        assert_ne!(random_iv(), random_iv());
        assert_ne!(random_key_id(), random_key_id());
    }
}
