//! Replaces Ed25519 when this library is built without the feature `signatures`.

use xmf_webm::{FrameHasher, FrameSigner, SignatureVerifier};

use super::KEY_LEN;

/// There is never a key, so that no recording is without the signatures that it should have.
#[derive(Debug, Clone)]
pub(crate) struct SigningKey(Never);

pub(crate) struct VerifyingKey(Never);

/// It is private, so that the compiler does not warn about the code that has a key.
#[derive(Debug, Clone)]
enum Never {}

impl SigningKey {
    pub(crate) fn new(_: &[u8; KEY_LEN]) -> Option<Self> {
        None
    }

    pub(crate) fn public_key(&self) -> &[u8; KEY_LEN] {
        match self.0 {}
    }
}

impl FrameHasher for SigningKey {
    fn sha256(&self, _: &[u8]) -> [u8; 32] {
        match self.0 {}
    }
}

impl FrameSigner for SigningKey {
    fn algorithm(&self) -> &str {
        match self.0 {}
    }

    fn sign(&self, _: &[u8]) -> Option<Vec<u8>> {
        match self.0 {}
    }
}

impl VerifyingKey {
    pub(crate) fn new(_: &[u8; KEY_LEN]) -> Option<Self> {
        None
    }
}

impl FrameHasher for VerifyingKey {
    fn sha256(&self, _: &[u8]) -> [u8; 32] {
        match self.0 {}
    }
}

impl SignatureVerifier for VerifyingKey {
    fn verify(&self, _: &str, _: &[u8], _: &[u8]) -> bool {
        match self.0 {}
    }
}
