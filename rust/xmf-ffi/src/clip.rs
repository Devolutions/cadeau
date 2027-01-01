//! Saves the clips of `xmf-record`.

use core::ffi::c_int;
use std::fs;
use std::path::Path;

use xmf_media::{EncodeError, MaxSize, Preview};
use xmf_record::{write_clip, ClipError};

use crate::decode_error::{ERROR_NO_MEMORY, ERROR_TOO_LARGE};
use crate::destination::{date_utc_ns, Destination};
use crate::encryption::{Aes128, FileKey, Key};
use crate::media_error::to_code;
use crate::webm_types::{ERROR_ARGUMENT, ERROR_INTERNAL, ERROR_WRITE};

/// What to put in the clip.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ClipSettings {
    pub(crate) pictures: u32,
    /// How long each picture is shown.
    pub(crate) duration_ns: u64,
    pub(crate) limits: MaxSize,
}

fn clip_code(error: &ClipError) -> c_int {
    match error {
        ClipError::InvalidSettings => ERROR_ARGUMENT,
        ClipError::Read(error) => to_code(error),
        ClipError::TooLarge => ERROR_TOO_LARGE,
        // The encoder refuses a size that is too large.
        ClipError::OutOfMemory | ClipError::Encode(EncodeError::OutOfMemory | EncodeError::Unsupported(_)) => {
            ERROR_NO_MEMORY
        }
        ClipError::Open(_) | ClipError::Write(_) => ERROR_WRITE,
        _ => ERROR_INTERNAL,
    }
}

/// Returns the encryption of a clip, which is the one of its recording. Without its key, there must be no clip: it would be in clear.
fn clip_encryption(preview: &Preview, cipher: Option<&Aes128>) -> Result<Option<FileKey>, c_int> {
    let Some(id) = preview.file().key_id() else {
        return Ok(None);
    };
    let key = Key::of_file(cipher.ok_or(ERROR_INTERNAL)?.clone(), id);
    key.for_new_file().map(Some).ok_or(ERROR_INTERNAL)
}

/// Writes a clip to a file, which is created or replaced. After an error, there is no file.
///
/// `cipher` is the one that reads the recording.
pub(crate) fn save_clip(
    preview: &mut Preview,
    cipher: Option<&Aes128>,
    path: &Path,
    settings: ClipSettings,
) -> Result<(), c_int> {
    let mut settings = xmf_record::ClipSettings {
        pictures: settings.pictures,
        picture_duration_ns: settings.duration_ns,
        max_size: settings.limits,
        encryption: None,
        date_utc_ns: date_utc_ns(),
        first_track_uid: None,
    };
    if !settings.is_valid() {
        return Err(ERROR_ARGUMENT);
    }
    let other = preview.file().check_is_other(path);
    other.map_err(|error| to_code(&error))?;
    settings.encryption = clip_encryption(preview, cipher)?.map(Into::into);
    let mut is_created = false;
    let result = write_clip(preview, settings, || {
        let output = Destination::File(path.to_owned()).open()?;
        is_created = true;
        Ok(output)
    });
    // The file is closed here, so it can be deleted.
    let result = result.map(drop).map_err(|error| clip_code(&error));
    if result.is_err() && is_created {
        let _ = fs::remove_file(path);
    }
    result
}

#[cfg(all(test, feature = "encryption"))]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::ffi::CString;
    use std::{env, process};

    use super::*;
    use crate::{
        XmfRecorder_Free, XmfRecorder_Init, XmfRecorder_New, XmfRecorder_SetEncryptionKey, XmfRecorder_SetFileName,
        XmfRecorder_SetFrameSize, XmfRecorder_Uninit, XmfRecorder_UpdateFrame,
    };

    #[test]
    #[expect(clippy::multiple_unsafe_ops_per_block, reason = "one recorder, for a few calls")]
    fn there_is_no_clip_without_the_key_of_the_recording() {
        let path = |name: &str| env::temp_dir().join(format!("xmf-ffi-clip-{}-{name}.webm", process::id()));
        let (input, output) = (path("input"), path("output"));
        let text = CString::new(input.to_str().unwrap()).unwrap();
        // SAFETY: The recorder is valid until it is freed, and the pointers come from live variables that are large enough.
        unsafe {
            let recorder = XmfRecorder_New();
            XmfRecorder_SetFrameSize(recorder, 16, 16);
            XmfRecorder_SetFileName(recorder, text.as_ptr());
            assert!(XmfRecorder_SetEncryptionKey(
                recorder,
                [7; 16].as_ptr(),
                b"id".as_ptr(),
                2
            ));
            assert!(XmfRecorder_Init(recorder));
            XmfRecorder_UpdateFrame(recorder, [99; 1024].as_ptr(), 0, 0, 16, 16, 64);
            XmfRecorder_Uninit(recorder);
            XmfRecorder_Free(recorder);
        }
        let cipher = Aes128::new(&[7; 16]).unwrap();
        let mut preview = Preview::open_with_cipher(&input, cipher.clone()).unwrap();
        let settings = ClipSettings {
            pictures: 1,
            duration_ns: 20_000_000,
            limits: MaxSize::default(),
        };
        let without = save_clip(&mut preview, None, &output, settings);
        let is_absent = !output.exists();
        let with = save_clip(&mut preview, Some(&cipher), &output, settings);
        drop(preview);
        let _ = fs::remove_file(&input);
        let _ = fs::remove_file(&output);
        assert_eq!(without, Err(ERROR_INTERNAL));
        assert!(is_absent);
        assert_eq!(with, Ok(()));
    }
}
