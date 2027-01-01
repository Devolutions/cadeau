//! Signatures of recordings.

use wasm_bindgen::prelude::wasm_bindgen;
use wasm_bindgen::JsError;
use xmf_sign::{SigningKey, VerifyingKey, KEY_LEN};
use xmf_webm::{check_signatures, SignatureCheck, SignatureResult};

use super::js::{js_error, to_ms};
use super::storage::{Input, RecordingSource};

fn key(bytes: &[u8]) -> Result<&[u8; KEY_LEN], JsError> {
    bytes.try_into().map_err(|_| JsError::new("a key has 32 bytes"))
}

/// Computes the public key, which checks the signatures of a private one. Both have 32 bytes, for Ed25519.
#[wasm_bindgen(js_name = publicKey)]
pub fn public_key(private_key: &[u8]) -> Result<Vec<u8>, JsError> {
    let key = SigningKey::new(key(private_key)?).ok_or_else(|| JsError::new("the key is not valid"))?;
    Ok(key.public_key().to_vec())
}

/// What the signatures of a file prove.
#[wasm_bindgen(js_name = SignatureCheck)]
#[derive(Debug)]
pub struct JsSignatureCheck(SignatureCheck);

#[wasm_bindgen(js_class = SignatureCheck)]
impl JsSignatureCheck {
    /// "complete" if the whole recording is as it was signed, "endMissing" if only its end is missing, "notSigned", or "changed" if
    /// something was changed or another key signed it.
    #[wasm_bindgen(getter)]
    pub fn result(&self) -> String {
        match self.0.result {
            SignatureResult::Complete => "complete",
            SignatureResult::EndMissing => "endMissing",
            SignatureResult::NotSigned => "notSigned",
            SignatureResult::Changed => "changed",
        }
        .to_owned()
    }

    /// Nothing was changed before this time, in milliseconds.
    #[wasm_bindgen(getter, js_name = provenTime)]
    pub fn proven_time(&self) -> f64 {
        to_ms(self.0.proven_ns)
    }
}

/// Checks the signatures of a WebM file with a public key of 32 bytes.
#[wasm_bindgen(js_name = checkSignatures)]
pub fn check(source: RecordingSource, public_key: &[u8]) -> Result<JsSignatureCheck, JsError> {
    let key = VerifyingKey::new(key(public_key)?);
    check_signatures(Input::new(source)?, &key)
        .map(JsSignatureCheck)
        .map_err(js_error)
}
