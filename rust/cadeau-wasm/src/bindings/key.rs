//! Keys of encrypted recordings.

#[cfg(any(feature = "convert", feature = "mp4", feature = "record"))]
use core::num::NonZeroU32;

use wasm_bindgen::prelude::wasm_bindgen;
use wasm_bindgen::{JsError, JsValue};
use xmf_aes::Aes128;

/// Prepares a key of AES-128.
pub(super) fn key(bytes: &[u8]) -> Result<Aes128, JsError> {
    let bytes = bytes.try_into().map_err(|_| JsError::new("a key has 16 bytes"))?;
    Ok(Aes128::new(bytes))
}

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = crypto, js_name = getRandomValues, catch)]
    fn get_random_values(bytes: &mut [u8]) -> Result<(), JsValue>;
}

/// Returns a random number for a key.
pub(super) fn random_u64() -> Result<u64, JsError> {
    let mut bytes = [0; 8];
    get_random_values(&mut bytes).map_err(|_| JsError::new("the browser gave no random number"))?;
    Ok(u64::from_ne_bytes(bytes))
}

/// Returns a random number for the first track of a file.
#[cfg(any(feature = "convert", feature = "mp4", feature = "record"))]
pub(super) fn random_uid() -> Result<NonZeroU32, JsError> {
    #[allow(clippy::cast_possible_truncation)] // All the bits are random.
    let random = random_u64()? as u32;
    Ok(NonZeroU32::new(random).unwrap_or(NonZeroU32::MIN))
}
