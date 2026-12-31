//! See `XmfPreview.h`.

use core::ffi::{c_char, c_int};
use core::ptr;

use xmf_media::{Error, MaxSize, Preview, PreviewMode, PreviewPicture};

use crate::clip::{save_clip, ClipSettings};
use crate::media_error::to_code;
use crate::webm_types::{checked_size, ERROR_ARGUMENT, ERROR_INTERNAL};
use crate::{guard, path};

/// Picture for the caller.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct XmfPreviewPicture {
    pub struct_size: u32,
    pub width: u32,
    pub height: u32,
    pub step: u32,
    pub time: u64,
    pub data: *const u8,
}

fn mode_from_c(mode: u32) -> Option<PreviewMode> {
    match mode {
        0 => Some(PreviewMode::KeyFrame),
        1 => Some(PreviewMode::Exact),
        _ => None,
    }
}

/// A limit of 0 is none.
fn max_size_from_c(width: u32, height: u32) -> MaxSize {
    let limit = |side: u32| (side != 0).then_some(side);
    MaxSize {
        width: limit(width),
        height: limit(height),
    }
}

/// Makes pictures of a recording.
#[derive(Debug)]
pub struct XmfPreview(Preview);

/// Runs `body` with the preview, and writes its picture. Returns 0 or an error.
///
/// # Safety
///
/// `preview` must be null or a preview that nothing else uses during the call. `picture` must be null or writable for the size
/// at its start.
unsafe fn with(
    preview: *mut XmfPreview,
    picture: *mut XmfPreviewPicture,
    body: impl FnOnce(&mut Preview) -> Result<PreviewPicture<'_>, Error>,
) -> c_int {
    // SAFETY: Same contract.
    let preview = unsafe { preview.as_mut() };
    // SAFETY: Same contract.
    let struct_size = unsafe { checked_size(picture) };
    let (Some(preview), Some(struct_size)) = (preview, struct_size) else {
        return ERROR_ARGUMENT;
    };
    let preview = &mut preview.0;
    let result = guard(None, || {
        let made = body(preview).map(|made| XmfPreviewPicture {
            struct_size,
            width: made.width,
            height: made.height,
            step: made.step,
            time: made.time_ns,
            data: made.data.as_ptr(),
        });
        Some(made.map_err(|error| to_code(&error)))
    });
    let result = result.unwrap_or_else(|| {
        // The decoder stopped in the middle of something, so it must start again.
        preview.reset();
        Err(ERROR_INTERNAL)
    });
    match result {
        Ok(made) => {
            // SAFETY: It has room for the structure.
            unsafe { picture.write(made) };
            0
        }
        Err(error) => error,
    }
}

/// Opens a file. Returns null after an error.
///
/// # Safety
///
/// `path` must be null or a null-terminated string. `error` must be null or writable.
#[no_mangle]
pub unsafe extern "C" fn XmfPreview_Open(path: *const c_char, error: *mut c_int) -> *mut XmfPreview {
    let result = guard(Err(ERROR_INTERNAL), || {
        // SAFETY: Same contract.
        let path = unsafe { path::from_c(path) }.ok_or(ERROR_ARGUMENT)?;
        let preview = Preview::open(path).map_err(|error| to_code(&error))?;
        Ok(Box::into_raw(Box::new(XmfPreview(preview))))
    });
    let (preview, code) = match result {
        Ok(preview) => (preview, 0),
        Err(code) => (ptr::null_mut(), code),
    };
    if !error.is_null() {
        // SAFETY: The caller guarantees that it is writable.
        unsafe { error.write(code) };
    }
    preview
}

/// Closes the file and frees the preview.
///
/// # Safety
///
/// `preview` must be null or come from [`XmfPreview_Open`]. It cannot be used any more, nor its last picture.
#[no_mangle]
pub unsafe extern "C" fn XmfPreview_Close(preview: *mut XmfPreview) {
    if !preview.is_null() {
        guard((), || {
            // SAFETY: The caller gives back the box that `XmfPreview_Open` returned.
            drop(unsafe { Box::from_raw(preview) });
        });
    }
}

/// Returns the duration in nanoseconds, or 0 if it is unknown.
///
/// # Safety
///
/// `preview` must be null or valid, and not be in use elsewhere.
#[no_mangle]
pub unsafe extern "C" fn XmfPreview_GetDuration(preview: *const XmfPreview) -> u64 {
    // SAFETY: Same contract.
    let preview = unsafe { preview.as_ref() };
    preview.and_then(|preview| preview.0.duration_ns()).unwrap_or(0)
}

/// Makes a picture of what is shown at a time. Returns 0 or an error.
///
/// # Safety
///
/// `preview` must be null or valid, and not be in use elsewhere. `picture` must be null or writable for the size at its start.
#[no_mangle]
pub unsafe extern "C" fn XmfPreview_GetPicture(
    preview: *mut XmfPreview,
    time: u64,
    mode: u32,
    max_width: u32,
    max_height: u32,
    picture: *mut XmfPreviewPicture,
) -> c_int {
    let Some(mode) = mode_from_c(mode) else {
        return ERROR_ARGUMENT;
    };
    let max = max_size_from_c(max_width, max_height);
    // SAFETY: Same contract.
    unsafe { with(preview, picture, |preview| preview.picture(time, mode, max)) }
}

/// Makes a picture of the first one that shows something. Returns 0 or an error.
///
/// # Safety
///
/// `preview` must be null or valid, and not be in use elsewhere. `picture` must be null or writable for the size at its start.
#[no_mangle]
pub unsafe extern "C" fn XmfPreview_GetFirstPicture(
    preview: *mut XmfPreview,
    max_width: u32,
    max_height: u32,
    picture: *mut XmfPreviewPicture,
) -> c_int {
    let max = max_size_from_c(max_width, max_height);
    // SAFETY: Same contract.
    unsafe { with(preview, picture, |preview| preview.first_picture(max)) }
}

/// Makes a short video of pictures that are spread over the recording. Returns 0 or an error.
///
/// # Safety
///
/// `preview` must be null or valid, and not be in use elsewhere. `path` must be null or a null-terminated string.
#[no_mangle]
pub unsafe extern "C" fn XmfPreview_SaveClip(
    preview: *mut XmfPreview,
    path: *const c_char,
    pictures: u32,
    picture_duration: u64,
    max_width: u32,
    max_height: u32,
) -> c_int {
    // SAFETY: Same contract.
    let preview = unsafe { preview.as_mut() };
    // SAFETY: Same contract.
    let path = guard(None, || unsafe { path::from_c(path) });
    let (Some(preview), Some(path)) = (preview, path) else {
        return ERROR_ARGUMENT;
    };
    let preview = &mut preview.0;
    let settings = ClipSettings {
        pictures,
        duration_ns: picture_duration,
        limits: max_size_from_c(max_width, max_height),
    };
    let result = guard(None, || Some(save_clip(preview, &path, settings))).unwrap_or_else(|| {
        // The decoder stopped in the middle of something, so it must start again.
        preview.reset();
        Err(ERROR_INTERNAL)
    });
    result.map_or_else(|error| error, |()| 0)
}
