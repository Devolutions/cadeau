//! Ed25519 from `xmf-sign`.

pub(crate) use xmf_sign::SigningKey;
use xmf_webm::{FrameHasher, SignatureVerifier};

use super::KEY_LEN;

const _: () = assert!(KEY_LEN == xmf_sign::KEY_LEN, "the size of a key");

pub(crate) struct VerifyingKey(xmf_sign::VerifyingKey);

impl VerifyingKey {
    /// Never fails, unlike without the feature.
    #[allow(clippy::unnecessary_wraps)]
    pub(crate) fn new(key: &[u8; KEY_LEN]) -> Option<Self> {
        Some(Self(xmf_sign::VerifyingKey::new(key)))
    }
}

impl FrameHasher for VerifyingKey {
    fn sha256(&self, data: &[u8]) -> [u8; 32] {
        self.0.sha256(data)
    }
}

impl SignatureVerifier for VerifyingKey {
    fn verify(&self, algorithm: &str, message: &[u8], signature: &[u8]) -> bool {
        self.0.verify(algorithm, message, signature)
    }
}
