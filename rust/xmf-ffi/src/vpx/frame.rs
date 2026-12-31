use core::ffi::{c_int, c_ulong};
use core::ptr;
use std::sync::Arc;

use crate::guard;
use crate::vpx::memory;

/// An encoded frame. It does not depend on the encoder, and lives as long as one of its handles.
#[derive(Debug)]
pub struct XmfVpxFrame {
    pub(super) data: Vec<u8>,
    /// The frame of its transparency. It is empty if the images are opaque.
    pub(super) alpha: Vec<u8>,
    pub(super) timestamp: i64,
    pub(super) duration: c_ulong,
    pub(super) flags: u32,
    pub(super) width: u32,
    pub(super) height: u32,
}

/// Runs `body` with the frame, or returns `error` if `frame` is null.
///
/// # Safety
///
/// `frame` must be null or a frame that is not released before the end of the call.
unsafe fn with<T: Copy>(frame: *const XmfVpxFrame, error: T, body: impl FnOnce(&XmfVpxFrame) -> T) -> T {
    guard(error, || {
        // SAFETY: Same contract.
        unsafe { frame.as_ref() }.map_or(error, body)
    })
}

/// Releases a frame.
///
/// # Safety
///
/// `frame` must be null or come from [`XmfVpxPacket_GetFrame`](crate::XmfVpxPacket_GetFrame), and must not be used
/// again.
#[no_mangle]
pub unsafe extern "C" fn XmfVpxFrame_Destroy(frame: *mut XmfVpxFrame) {
    guard((), || {
        if !frame.is_null() {
            // SAFETY: `Arc::into_raw` made this pointer, and the caller gives up its ownership.
            drop(unsafe { Arc::from_raw(frame.cast_const()) });
        }
    });
}

/// Returns the length of the compressed data, or 0 if `frame` is null.
///
/// # Safety
///
/// `frame` must be null or a valid frame.
#[no_mangle]
pub unsafe extern "C" fn XmfVpxFrame_GetSize(frame: *const XmfVpxFrame) -> usize {
    // SAFETY: Same contract.
    unsafe { with(frame, 0, |frame| frame.data.len()) }
}

/// Returns the timestamp, or 0 if `frame` is null.
///
/// # Safety
///
/// `frame` must be null or a valid frame.
#[no_mangle]
pub unsafe extern "C" fn XmfVpxFrame_GetPts(frame: *const XmfVpxFrame) -> i64 {
    // SAFETY: Same contract.
    unsafe { with(frame, 0, |frame| frame.timestamp) }
}

/// Returns the duration, or 0 if `frame` is null.
///
/// # Safety
///
/// `frame` must be null or a valid frame.
#[no_mangle]
pub unsafe extern "C" fn XmfVpxFrame_GetDuration(frame: *const XmfVpxFrame) -> c_ulong {
    // SAFETY: Same contract.
    unsafe { with(frame, 0, |frame| frame.duration) }
}

/// Returns the `VPX_FRAME_IS_*` flags, or 0 if `frame` is null.
///
/// # Safety
///
/// `frame` must be null or a valid frame.
#[no_mangle]
pub unsafe extern "C" fn XmfVpxFrame_GetFlags(frame: *const XmfVpxFrame) -> u32 {
    // SAFETY: Same contract.
    unsafe { with(frame, 0, |frame| frame.flags) }
}

/// Returns -1: the frames are complete, and not one of their partitions.
#[no_mangle]
pub extern "C" fn XmfVpxFrame_GetPartitionId(_frame: *const XmfVpxFrame) -> c_int {
    -1
}

/// Returns the width of a spatial layer, or 0 if it does not exist. The only layer is 0.
///
/// # Safety
///
/// `frame` must be null or a valid frame.
#[no_mangle]
pub unsafe extern "C" fn XmfVpxFrame_GetWidth(frame: *const XmfVpxFrame, layer: c_int) -> u32 {
    // SAFETY: Same contract.
    unsafe { with(frame, 0, |frame| if layer == 0 { frame.width } else { 0 }) }
}

/// Returns the height of a spatial layer, or 0 if it does not exist. The only layer is 0.
///
/// # Safety
///
/// `frame` must be null or a valid frame.
#[no_mangle]
pub unsafe extern "C" fn XmfVpxFrame_GetHeight(frame: *const XmfVpxFrame, layer: c_int) -> u32 {
    // SAFETY: Same contract.
    unsafe { with(frame, 0, |frame| if layer == 0 { frame.height } else { 0 }) }
}

/// Returns 1 if the frame has this spatial layer, or 0. The only layer is 0.
///
/// # Safety
///
/// `frame` must be null or a valid frame.
#[no_mangle]
pub unsafe extern "C" fn XmfVpxFrame_GetSpatialLayerEncoded(frame: *const XmfVpxFrame, layer: c_int) -> u8 {
    // SAFETY: Same contract.
    unsafe { with(frame, 0, |_| u8::from(layer == 0)) }
}

/// Copies the compressed data to a new buffer, which the caller must release with
/// [`XmfVpxEncoder_FreeEncodedFrame`](crate::XmfVpxEncoder_FreeEncodedFrame).
///
/// The `free` of the caller may be the one of another C runtime.
///
/// Returns 0, or -1 if an argument is null or if there is not enough memory.
///
/// # Safety
///
/// `frame` must be null or a valid frame, and the other pointers must be null or writable.
#[no_mangle]
pub unsafe extern "C" fn XmfVpxFrame_GetBuffer(
    frame: *const XmfVpxFrame,
    buffer: *mut *const u8,
    size: *mut usize,
) -> c_int {
    let body = |frame: &XmfVpxFrame| {
        // SAFETY: Same contract.
        unsafe { copy(&frame.data, buffer, size) }
    };
    // SAFETY: Same contract.
    unsafe { with(frame, -1, body) }
}

/// Same as [`XmfVpxFrame_GetBuffer`], with the frame of the transparency. This gives null and 0 if the images are opaque.
///
/// # Safety
///
/// `frame` must be null or a valid frame, and the other pointers must be null or writable.
#[no_mangle]
pub unsafe extern "C" fn XmfVpxFrame_GetAlpha(
    frame: *const XmfVpxFrame,
    buffer: *mut *const u8,
    size: *mut usize,
) -> c_int {
    let body = |frame: &XmfVpxFrame| {
        if frame.alpha.is_empty() && !buffer.is_null() && !size.is_null() {
            // SAFETY: The pointer is not null, so the caller guarantees that it is writable.
            unsafe { buffer.write(ptr::null()) };
            // SAFETY: Same as above.
            unsafe { size.write(0) };
            return 0;
        }
        // SAFETY: Same contract.
        unsafe { copy(&frame.alpha, buffer, size) }
    };
    // SAFETY: Same contract.
    unsafe { with(frame, -1, body) }
}

/// Gives a copy of the data, which is not empty. Returns 0, or -1 if a pointer is null or if there is not enough memory.
///
/// # Safety
///
/// The pointers must be null or writable.
unsafe fn copy(data: &[u8], buffer: *mut *const u8, size: *mut usize) -> c_int {
    if buffer.is_null() || size.is_null() {
        return -1;
    }
    let copy = memory::copy_to_c(data);
    // SAFETY: The pointer is not null, so the caller guarantees that it is writable.
    unsafe { buffer.write(copy) };
    if copy.is_null() {
        return -1;
    }
    // SAFETY: Same as above.
    unsafe { size.write(data.len()) };
    0
}
