//! See `XmfLiveStream.h`.

use core::ffi::c_int;
use core::{ptr, slice};

use xmf_webm::{LiveStart, LiveStream};

use crate::guard;
use crate::webm_reader::to_code;
use crate::webm_types::{ERROR_ARGUMENT, ERROR_INTERNAL};

/// Gives a start to the viewers that join a live recording late.
#[derive(Debug)]
pub struct XmfLiveStream(LiveStream);

/// Waits for a stream. Returns null after an error.
#[no_mangle]
pub extern "C" fn XmfLiveStream_New(max_size: usize) -> *mut XmfLiveStream {
    guard(ptr::null_mut(), || {
        let stream = match max_size {
            0 => LiveStream::new(),
            _ => LiveStream::with_max_size(max_size),
        };
        Box::into_raw(Box::new(XmfLiveStream(stream)))
    })
}

/// Frees the stream.
///
/// # Safety
///
/// `stream` must be null or come from [`XmfLiveStream_New`]. It cannot be used any more.
#[no_mangle]
pub unsafe extern "C" fn XmfLiveStream_Free(stream: *mut XmfLiveStream) {
    if !stream.is_null() {
        guard((), || {
            // SAFETY: The caller gives back the box that `XmfLiveStream_New` returned.
            drop(unsafe { Box::from_raw(stream) });
        });
    }
}

/// Adds the next bytes. Returns 0 or an error.
///
/// # Safety
///
/// `stream` must be null or valid, and not be in use elsewhere. `data` must be null or readable for `size` bytes.
#[no_mangle]
pub unsafe extern "C" fn XmfLiveStream_Write(stream: *mut XmfLiveStream, data: *const u8, size: usize) -> c_int {
    guard(ERROR_INTERNAL, || {
        // SAFETY: Same contract.
        let Some(XmfLiveStream(stream)) = (unsafe { stream.as_mut() }) else {
            return ERROR_ARGUMENT;
        };
        let data = match (data.is_null(), size) {
            (_, 0) => &[],
            (true, _) => return ERROR_ARGUMENT,
            // SAFETY: It is not null, and the caller guarantees the rest.
            (false, _) => unsafe { slice::from_raw_parts(data, size) },
        };
        stream.write(data).map_or_else(|error| to_code(&error), |()| 0)
    })
}

/// Gives what a new viewer must receive first. Returns 1, or 0 if there is no keyframe yet, or an error.
///
/// # Safety
///
/// `stream` must be null or valid, and not be in use elsewhere. `data` and `size` must be null or writable, and `time` too.
#[no_mangle]
pub unsafe extern "C" fn XmfLiveStream_GetStart(
    stream: *const XmfLiveStream,
    data: *mut *const u8,
    size: *mut usize,
    time: *mut u64,
) -> c_int {
    if data.is_null() || size.is_null() {
        return ERROR_ARGUMENT;
    }
    let start = guard(Err(ERROR_INTERNAL), || {
        // SAFETY: Same contract.
        let XmfLiveStream(stream) = unsafe { stream.as_ref() }.ok_or(ERROR_ARGUMENT)?;
        stream.start().map_err(|error| to_code(&error))
    });
    let (result, bytes, time_ns) = match start {
        Ok(Some(LiveStart { data, time_ns })) => (1, data, time_ns),
        Ok(None) => (0, &[][..], 0),
        Err(code) => (code, &[][..], 0),
    };
    let pointer = if bytes.is_empty() { ptr::null() } else { bytes.as_ptr() };
    // SAFETY: It is not null, and the caller guarantees that it is writable.
    unsafe { data.write(pointer) };
    // SAFETY: Same reason.
    unsafe { size.write(bytes.len()) };
    if !time.is_null() {
        // SAFETY: The caller guarantees that it is writable.
        unsafe { time.write(time_ns) };
    }
    result
}
