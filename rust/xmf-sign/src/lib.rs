//! Ed25519 and SHA-256, from `picky`, for the signed WebM files.

#![forbid(unsafe_code)]

use std::fmt;

use picky::hash::HashAlgorithm;
use picky::key::{EdAlgorithm, PrivateKey, PublicKey};
use picky::signature::SignatureAlgorithm;
use xmf_webm::{FrameHasher, FrameSigner, SignatureVerifier};

/// Size of a private or public key in bytes.
pub const KEY_LEN: usize = 32;

/// Name of the algorithm in the files.
const ALGORITHM: &str = "ed25519";

/// Start of an Ed25519 key in PKCS #8 (RFC 8410). The 32 bytes of the key follow.
const PKCS8_START: [u8; 16] = [
    0x30, 0x2E, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2B, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20,
];

/// Public keys of small order, without the first bit of the last byte. No private key gives them.
#[rustfmt::skip]
const SMALL_ORDER_KEYS: [[u8; KEY_LEN]; 7] = [
    [
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    ],
    [
        0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    ],
    [
        0x26, 0xE8, 0x95, 0x8F, 0xC2, 0xB2, 0x27, 0xB0, 0x45, 0xC3, 0xF4, 0x89, 0xF2, 0xEF, 0x98, 0xF0,
        0xD5, 0xDF, 0xAC, 0x05, 0xD3, 0xC6, 0x33, 0x39, 0xB1, 0x38, 0x02, 0x88, 0x6D, 0x53, 0xFC, 0x05,
    ],
    [
        0xC7, 0x17, 0x6A, 0x70, 0x3D, 0x4D, 0xD8, 0x4F, 0xBA, 0x3C, 0x0B, 0x76, 0x0D, 0x10, 0x67, 0x0F,
        0x2A, 0x20, 0x53, 0xFA, 0x2C, 0x39, 0xCC, 0xC6, 0x4E, 0xC7, 0xFD, 0x77, 0x92, 0xAC, 0x03, 0x7A,
    ],
    [
        0xEC, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
        0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x7F,
    ],
    [
        0xED, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
        0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x7F,
    ],
    [
        0xEE, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
        0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x7F,
    ],
];

fn sha256(data: &[u8]) -> [u8; 32] {
    let hash = HashAlgorithm::SHA2_256.digest(data);
    hash.try_into().unwrap_or_else(|_| unreachable!("SHA-256 has 32 bytes"))
}

/// Private key, which signs.
///
/// The bytes that the caller has are not erased, and other copies can stay in the memory.
#[derive(Clone)]
pub struct SigningKey {
    key: PrivateKey,
    public_key: [u8; KEY_LEN],
}

impl SigningKey {
    /// Prepares a key. Any 32 bytes are one, but only random ones are safe.
    ///
    /// Returns `None` if `picky` refuses it, which does not happen.
    #[must_use]
    pub fn new(key: &[u8; KEY_LEN]) -> Option<Self> {
        let mut pkcs8 = [0; PKCS8_START.len() + KEY_LEN];
        pkcs8[..PKCS8_START.len()].copy_from_slice(&PKCS8_START);
        pkcs8[PKCS8_START.len()..].copy_from_slice(key);
        // This is what computes the public key in `picky`.
        let key = PrivateKey::from_pkcs8(&pkcs8).ok()?;
        let public_key = key.to_public_key().ok()?;
        let public_key = raw_public_key(&public_key)?;
        Some(Self { key, public_key })
    }

    /// Returns the public key, which checks the signatures.
    #[must_use]
    pub const fn public_key(&self) -> &[u8; KEY_LEN] {
        &self.public_key
    }
}

/// Returns the last bytes of the public key in DER, which are the key itself.
fn raw_public_key(key: &PublicKey) -> Option<[u8; KEY_LEN]> {
    let der = key.to_der().ok()?;
    der.get(der.len().checked_sub(KEY_LEN)?..)?.try_into().ok()
}

impl fmt::Debug for SigningKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Not the key.
        f.write_str("SigningKey")
    }
}

impl FrameHasher for SigningKey {
    fn sha256(&self, data: &[u8]) -> [u8; 32] {
        sha256(data)
    }
}

impl FrameSigner for SigningKey {
    fn algorithm(&self) -> &str {
        ALGORITHM
    }

    fn sign(&self, message: &[u8]) -> Option<Vec<u8>> {
        SignatureAlgorithm::Ed25519.sign(message, &self.key).ok()
    }
}

/// Public key, which checks signatures.
#[derive(Debug, Clone)]
pub struct VerifyingKey(Option<PublicKey>);

impl VerifyingKey {
    /// Prepares a key. Keys of small order are refused, as are signatures made with them: the result then accepts no signature, as with
    /// a key that is not valid.
    #[must_use]
    pub fn new(key: &[u8; KEY_LEN]) -> Self {
        let mut point = *key;
        point[KEY_LEN - 1] &= 0x7F;
        let is_refused = SMALL_ORDER_KEYS.contains(&point);
        Self((!is_refused).then(|| to_public_key(key)))
    }
}

fn to_public_key(key: &[u8; KEY_LEN]) -> PublicKey {
    PublicKey::from_ed_encoded_components(&EdAlgorithm::Ed25519.into(), key)
}

fn is_signed(key: &PublicKey, message: &[u8], signature: &[u8]) -> bool {
    SignatureAlgorithm::Ed25519.verify(key, message, signature).is_ok()
}

impl FrameHasher for VerifyingKey {
    fn sha256(&self, data: &[u8]) -> [u8; 32] {
        sha256(data)
    }
}

impl SignatureVerifier for VerifyingKey {
    fn verify(&self, algorithm: &str, message: &[u8], signature: &[u8]) -> bool {
        let is_right = |key: &PublicKey| is_signed(key, message, signature);
        algorithm == ALGORITHM && self.0.as_ref().is_some_and(is_right)
    }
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

    fn key(hex: &str) -> [u8; KEY_LEN] {
        bytes(hex).try_into().expect("32 bytes")
    }

    /// The tests 1 to 3 of RFC 8032, 7.1: private key, public key, message and signature.
    const VECTORS: [[&str; 4]; 3] = [
        [
            "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60",
            "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
            "",
            "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e06522490155
             5fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b",
        ],
        [
            "4ccd089b28ff96da9db6c346ec114e0f5b8a319f35aba624da8cf6ed4fb8a6fb",
            "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c",
            "72",
            "92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da
             085ac1e43e15996e458f3613d0f11d8c387b2eaeb4302aeeb00d291612bb0c00",
        ],
        [
            "c5aa8df43f9f837bedb7442f31dcb7b166d38535076f094b85ce3a2e0b4458f7",
            "fc51cd8e6218a1a38da47ed00230f0580816ed13ba3303ac5deb911548908025",
            "af82",
            "6291d657deec24024827e69c3abe01a30ce548a284743a445e3680d7db5ac3ac
             18ff9b538d16f290ae67f760984dc6594a7c15e9716ed28dc027beceea1ec40a",
        ],
    ];

    #[test]
    fn it_gives_the_results_of_the_rfc() {
        for [private, public, message, signature] in VECTORS {
            let signer = SigningKey::new(&key(private)).expect("valid key");
            assert_eq!(signer.public_key(), &key(public));
            assert_eq!(signer.sign(&bytes(message)), Some(bytes(signature)));
            let verifier = VerifyingKey::new(&key(public));
            assert!(verifier.verify(ALGORITHM, &bytes(message), &bytes(signature)));
        }
    }

    #[test]
    fn it_refuses_what_is_not_signed() {
        let signer = SigningKey::new(&[7; KEY_LEN]).expect("valid key");
        let signature = signer.sign(b"message").expect("signature");
        let verifier = VerifyingKey::new(signer.public_key());
        assert!(verifier.verify(ALGORITHM, b"message", &signature));
        assert!(!verifier.verify(ALGORITHM, b"messagf", &signature));
        assert!(!verifier.verify("ed448", b"message", &signature));
        for index in 0..signature.len() {
            let mut changed = signature.clone();
            changed[index] ^= 1;
            assert!(!verifier.verify(ALGORITHM, b"message", &changed), "byte {index}");
        }
        for len in [0, 63] {
            assert!(!verifier.verify(ALGORITHM, b"message", &signature[..len]));
        }
        // Another key, and bytes that are not one.
        for other in [[1; KEY_LEN], [0; KEY_LEN], [0xFF; KEY_LEN]] {
            assert!(!VerifyingKey::new(&other).verify(ALGORITHM, b"message", &signature));
        }
    }

    #[test]
    fn keys_of_small_order_are_refused() {
        for mut key in SMALL_ORDER_KEYS {
            for sign in [0, 0x80] {
                key[KEY_LEN - 1] |= sign;
                assert!(VerifyingKey::new(&key).0.is_none());
            }
        }
        let signer = SigningKey::new(&[7; KEY_LEN]).expect("valid key");
        assert!(VerifyingKey::new(signer.public_key()).0.is_some());
    }

    #[test]
    fn it_hashes_with_sha_256() {
        // FIPS 180-4.
        let expected = "ba7816bf 8f01cfea 414140de 5dae2223 b00361a3 96177a9c b410ff61 f20015ad";
        assert_eq!(sha256(b"abc").to_vec(), bytes(expected));
    }

    #[test]
    fn the_private_key_is_never_shown() {
        let signer = SigningKey::new(&[7; KEY_LEN]).expect("valid key");
        assert_eq!(format!("{signer:?}"), "SigningKey");
    }
}
