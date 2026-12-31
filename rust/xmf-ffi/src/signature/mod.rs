//! Keys and signatures of the signed WebM files. See `XmfRecorder_SetSigningKey`, and `XmfWebMSignature.h`.

#[cfg(feature = "signatures")]
#[path = "ed25519.rs"]
mod key;
#[cfg(not(feature = "signatures"))]
#[path = "absent.rs"]
mod key;

use core::ffi::{c_char, c_int};
use std::fs::File;

use xmf_webm::{check_signatures, SignatureResult};

pub(crate) use self::key::SigningKey;
use self::key::VerifyingKey;
use crate::webm_reader::to_code;
use crate::webm_types::{checked_size, ERROR_ARGUMENT, ERROR_INTERNAL, ERROR_OPEN, ERROR_SIGNATURE, ERROR_UNSUPPORTED};
use crate::{guard, path};

pub(crate) const KEY_LEN: usize = 32;

/// What the signatures of a file prove.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct XmfWebMSignatureInfo {
    pub struct_size: u32,
    pub has_end: u32,
    pub time: u64,
}

/// # Safety
///
/// `key` must be null or readable for 32 bytes, which do not change during `'a`.
unsafe fn key_from_c<'a>(key: *const u8) -> Option<&'a [u8; KEY_LEN]> {
    // SAFETY: An array of bytes needs no alignment, and the caller guarantees the rest.
    unsafe { key.cast::<[u8; KEY_LEN]>().as_ref() }
}

/// Returns an error if the key is null, or if this library was built without signatures. It is in a box, since it is large.
///
/// # Safety
///
/// `key` must be null or readable for 32 bytes, which do not change meanwhile.
pub(crate) unsafe fn signing_key_from_c(key: *const u8) -> Result<Box<SigningKey>, c_int> {
    // SAFETY: Same contract.
    let key = unsafe { key_from_c(key) }.ok_or(ERROR_ARGUMENT)?;
    SigningKey::new(key).map(Box::new).ok_or(ERROR_UNSUPPORTED)
}

/// Computes the public key of a private key. Returns 0 or an error.
///
/// # Safety
///
/// `key` must be null or readable for 32 bytes, and `public_key` null or writable for 32 bytes.
#[no_mangle]
pub unsafe extern "C" fn XmfWebM_GetPublicKey(key: *const u8, public_key: *mut u8) -> c_int {
    let result = guard(Err(ERROR_INTERNAL), || {
        if public_key.is_null() {
            return Err(ERROR_ARGUMENT);
        }
        // SAFETY: Same contract.
        let key = unsafe { signing_key_from_c(key) }?;
        Ok(*key.public_key())
    });
    match result {
        Ok(key) => {
            // SAFETY: It is not null, an array of bytes needs no alignment, and the caller guarantees the rest.
            unsafe { public_key.cast::<[u8; KEY_LEN]>().write(key) };
            0
        }
        Err(code) => code,
    }
}

/// Checks the signatures of a file with a public key. Returns 0 or an error, and what is proven in `info` in both cases.
///
/// # Safety
///
/// `path` must be null or a null-terminated string, `public_key` null or readable for 32 bytes, and `info` null or a valid
/// structure whose first field is its size.
#[no_mangle]
pub unsafe extern "C" fn XmfWebM_CheckSignature(
    path: *const c_char,
    public_key: *const u8,
    info: *mut XmfWebMSignatureInfo,
) -> c_int {
    // SAFETY: Same contract.
    let struct_size = unsafe { checked_size(info) };
    let result = guard(Err(ERROR_INTERNAL), || {
        // SAFETY: Same contract.
        let path = unsafe { path::from_c(path) }.ok_or(ERROR_ARGUMENT)?;
        // SAFETY: Same contract.
        let key = unsafe { key_from_c(public_key) }.ok_or(ERROR_ARGUMENT)?;
        if struct_size.is_none() && !info.is_null() {
            return Err(ERROR_ARGUMENT);
        }
        let key = VerifyingKey::new(key).ok_or(ERROR_UNSUPPORTED)?;
        let file = File::open(path).map_err(|_| ERROR_OPEN)?;
        check_signatures(file, &key).map_err(|error| to_code(&error))
    });
    let (code, has_end, time) = match result {
        Ok(check) => {
            let code = match check.result {
                SignatureResult::Complete | SignatureResult::EndMissing => 0,
                SignatureResult::NotSigned | SignatureResult::Changed => ERROR_SIGNATURE,
            };
            let has_end = check.result == SignatureResult::Complete;
            (code, has_end, check.proven_ns)
        }
        Err(code) => (code, false, 0),
    };
    if let Some(struct_size) = struct_size {
        let new = XmfWebMSignatureInfo {
            struct_size,
            has_end: has_end.into(),
            time,
        };
        // SAFETY: It is not null and has room for the structure, and the caller guarantees the rest.
        unsafe { info.write(new) };
    }
    code
}
