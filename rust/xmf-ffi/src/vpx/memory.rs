use core::ffi::c_void;
use core::ptr;

extern "C" {
    fn malloc(size: usize) -> *mut c_void;
    fn free(data: *mut c_void);
}

/// Copies data to a buffer of the C runtime of this library. Returns null if there is not enough memory.
pub(super) fn copy_to_c(data: &[u8]) -> *mut u8 {
    // SAFETY: No precondition.
    let buffer = unsafe { malloc(data.len()) }.cast::<u8>();
    if !buffer.is_null() {
        // SAFETY: The new buffer has the length of `data`.
        unsafe { ptr::copy_nonoverlapping(data.as_ptr(), buffer, data.len()) };
    }
    buffer
}

/// Releases a buffer.
///
/// # Safety
///
/// `buffer` must be null or come from [`copy_to_c`], and must not be used again.
pub(super) unsafe fn free_from_c(buffer: *mut u8) {
    // SAFETY: Same contract.
    unsafe { free(buffer.cast()) };
}
