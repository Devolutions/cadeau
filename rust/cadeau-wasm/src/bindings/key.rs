//! Keys of encrypted recordings.

use wasm_bindgen::JsError;
use xmf_aes::Aes128;

/// Prepares a key of AES-128.
pub(super) fn key(bytes: &[u8]) -> Result<Aes128, JsError> {
    let bytes = bytes.try_into().map_err(|_| JsError::new("a key has 16 bytes"))?;
    Ok(Aes128::new(bytes))
}
