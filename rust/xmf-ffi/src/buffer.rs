use core::ffi::c_int;
use core::{ptr, slice};
use std::sync::{Mutex, MutexGuard, PoisonError};

use xmf_stream::BipBuffer;

use crate::guard;

/// Largest size that the result of a read or a write can tell.
#[allow(clippy::cast_sign_loss)] // It is positive.
const MAX_LEN: usize = c_int::MAX as usize;

/// A buffer shared by the recorder, which writes to it, and the application, which reads from it.
///
/// The functions can be called from several threads. Each of the two sides has at most one reserved block, and
/// reserving another one invalidates the previous one.
pub struct XmfBipBuffer {
    buffer: BipBuffer,
    /// Block lent to C by the last write reservation. It is only added to the buffer when it is committed.
    write_block: Mutex<Vec<u8>>,
    /// Copy lent to C by the last read reservation. It stays valid if the buffer grows meanwhile.
    read_block: Mutex<Vec<u8>>,
}

impl XmfBipBuffer {
    pub(crate) fn buffer(&self) -> &BipBuffer {
        &self.buffer
    }

    fn into_raw(buffer: BipBuffer) -> *mut Self {
        Box::into_raw(Box::new(Self {
            buffer,
            write_block: Mutex::default(),
            read_block: Mutex::default(),
        }))
    }

    /// Lends a block of zeros, to be committed later.
    fn reserve_write(&self, size: usize) -> Option<*mut u8> {
        let mut block = lock(&self.write_block);
        block.clear();
        block.try_reserve_exact(size).ok()?;
        block.resize(size, 0);
        Some(block.as_mut_ptr())
    }

    fn lend_read(&self, data: Vec<u8>) -> *mut u8 {
        let mut block = lock(&self.read_block);
        *block = data;
        block.as_mut_ptr()
    }
}

/// The blocks have no invariant that a panic could break.
fn lock(block: &Mutex<Vec<u8>>) -> MutexGuard<'_, Vec<u8>> {
    block.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Runs `body` with the buffer, or returns `error` if `ctx` is null.
///
/// # Safety
///
/// `ctx` must be null or a buffer that is not released before the end of the call.
unsafe fn with<T: Copy>(ctx: *const XmfBipBuffer, error: T, body: impl FnOnce(&XmfBipBuffer) -> T) -> T {
    guard(error, || {
        // SAFETY: Same contract.
        unsafe { ctx.as_ref() }.map_or(error, body)
    })
}

/// Creates a buffer. Returns null if `size` is zero or if there is not enough memory.
#[no_mangle]
pub extern "C" fn XmfBipBuffer_New(size: usize) -> *mut XmfBipBuffer {
    guard(ptr::null_mut(), || {
        BipBuffer::new(size).map_or(ptr::null_mut(), XmfBipBuffer::into_raw)
    })
}

/// Returns another handle to the same content, which must be released too. Not exported.
///
/// # Safety
///
/// `ctx` must be null or a valid buffer.
#[no_mangle]
pub unsafe extern "C" fn XmfBipBuffer_Share(ctx: *const XmfBipBuffer) -> *mut XmfBipBuffer {
    // SAFETY: Same contract.
    unsafe { with(ctx, ptr::null_mut(), |ctx| XmfBipBuffer::into_raw(ctx.buffer.clone())) }
}

/// Releases a buffer. The content is released with its last handle.
///
/// # Safety
///
/// `ctx` must be null or a valid buffer, and must not be used again.
#[no_mangle]
pub unsafe extern "C" fn XmfBipBuffer_Free(ctx: *mut XmfBipBuffer) {
    guard((), || {
        if !ctx.is_null() {
            // SAFETY: `into_raw` made this pointer, and the caller gives up its ownership.
            drop(unsafe { Box::from_raw(ctx) });
        }
    });
}

/// Makes room for a total of `size` bytes.
///
/// # Safety
///
/// `ctx` must be null or a valid buffer.
#[no_mangle]
pub unsafe extern "C" fn XmfBipBuffer_Grow(ctx: *mut XmfBipBuffer, size: usize) -> bool {
    // SAFETY: Same contract.
    unsafe { with(ctx, false, |ctx| ctx.buffer.grow(size).is_ok()) }
}

/// Removes the content.
///
/// # Safety
///
/// `ctx` must be null or a valid buffer.
#[no_mangle]
pub unsafe extern "C" fn XmfBipBuffer_Clear(ctx: *mut XmfBipBuffer) {
    let body = |ctx: &XmfBipBuffer| {
        lock(&ctx.write_block).clear();
        ctx.buffer.clear();
    };
    // SAFETY: Same contract.
    unsafe { with(ctx, (), body) };
}

/// Returns the number of bytes to read.
///
/// # Safety
///
/// `ctx` must be null or a valid buffer.
#[no_mangle]
pub unsafe extern "C" fn XmfBipBuffer_UsedSize(ctx: *mut XmfBipBuffer) -> usize {
    // SAFETY: Same contract.
    unsafe { with(ctx, 0, |ctx| ctx.buffer.len()) }
}

/// Returns the capacity in bytes.
///
/// # Safety
///
/// `ctx` must be null or a valid buffer.
#[no_mangle]
pub unsafe extern "C" fn XmfBipBuffer_BufferSize(ctx: *mut XmfBipBuffer) -> usize {
    // SAFETY: Same contract.
    unsafe { with(ctx, 0, |ctx| ctx.buffer.capacity()) }
}

/// Reserves exactly `size` bytes, to write to until the next reservation or commit.
///
/// # Safety
///
/// `ctx` must be null or a valid buffer.
#[no_mangle]
pub unsafe extern "C" fn XmfBipBuffer_WriteReserve(ctx: *mut XmfBipBuffer, size: usize) -> *mut u8 {
    let body = |ctx: &XmfBipBuffer| {
        if ctx.buffer.contiguous_space() < size {
            let capacity = ctx.buffer.len().checked_add(size);
            if !capacity.is_some_and(|capacity| ctx.buffer.grow(capacity).is_ok()) {
                return ptr::null_mut();
            }
        }
        ctx.reserve_write(size).unwrap_or(ptr::null_mut())
    };
    // SAFETY: Same contract.
    unsafe { with(ctx, ptr::null_mut(), body) }
}

/// Reserves up to `size` bytes, to write to until the next reservation or commit, without growing the buffer.
///
/// # Safety
///
/// `ctx` must be null or a valid buffer, and `reserved` must be null or writable.
#[no_mangle]
pub unsafe extern "C" fn XmfBipBuffer_WriteTryReserve(
    ctx: *mut XmfBipBuffer,
    size: usize,
    reserved: *mut usize,
) -> *mut u8 {
    let body = |ctx: &XmfBipBuffer| {
        let space = ctx.buffer.contiguous_space();
        if reserved.is_null() || space == 0 {
            return ptr::null_mut();
        }
        let size = size.min(space);
        let Some(block) = ctx.reserve_write(size) else {
            return ptr::null_mut();
        };
        // SAFETY: `reserved` is not null, so the caller guarantees that it is writable.
        unsafe { reserved.write(size) };
        block
    };
    // SAFETY: Same contract.
    unsafe { with(ctx, ptr::null_mut(), body) }
}

/// Adds the first `size` bytes of the reserved block to the buffer.
///
/// # Safety
///
/// `ctx` must be null or a valid buffer.
#[no_mangle]
pub unsafe extern "C" fn XmfBipBuffer_WriteCommit(ctx: *mut XmfBipBuffer, size: usize) {
    let body = |ctx: &XmfBipBuffer| {
        let mut block = lock(&ctx.write_block);
        let size = size.min(block.len());
        // There is no way to report an error. It can only be a lack of memory.
        let _ = ctx.buffer.write_all(&block[..size]);
        block.clear();
    };
    // SAFETY: Same contract.
    unsafe { with(ctx, (), body) };
}

/// Returns exactly `size` bytes without removing them, or null if there are fewer. They are valid until the next read
/// reservation.
///
/// # Safety
///
/// `ctx` must be null or a valid buffer.
#[no_mangle]
pub unsafe extern "C" fn XmfBipBuffer_ReadReserve(ctx: *mut XmfBipBuffer, size: usize) -> *mut u8 {
    let body = |ctx: &XmfBipBuffer| {
        ctx.buffer
            .peek_exact(size)
            .map_or(ptr::null_mut(), |data| ctx.lend_read(data))
    };
    // SAFETY: Same contract.
    unsafe { with(ctx, ptr::null_mut(), body) }
}

/// Returns up to `size` contiguous bytes without removing them, or as many as possible if `size` is zero. They are valid
/// until the next read reservation.
///
/// The bytes are a copy, so ask only for what will be committed.
///
/// # Safety
///
/// `ctx` must be null or a valid buffer, and `reserved` must be null or writable.
#[no_mangle]
pub unsafe extern "C" fn XmfBipBuffer_ReadTryReserve(
    ctx: *mut XmfBipBuffer,
    size: usize,
    reserved: *mut usize,
) -> *mut u8 {
    let body = |ctx: &XmfBipBuffer| {
        if reserved.is_null() {
            return ptr::null_mut();
        }
        let data = ctx.buffer.peek_block(size);
        // SAFETY: `reserved` is not null, so the caller guarantees that it is writable.
        unsafe { reserved.write(data.as_ref().map_or(0, Vec::len)) };
        data.map_or(ptr::null_mut(), |data| ctx.lend_read(data))
    };
    // SAFETY: Same contract.
    unsafe { with(ctx, ptr::null_mut(), body) }
}

/// Removes the first `size` bytes.
///
/// # Safety
///
/// `ctx` must be null or a valid buffer.
#[no_mangle]
pub unsafe extern "C" fn XmfBipBuffer_ReadCommit(ctx: *mut XmfBipBuffer, size: usize) {
    // SAFETY: Same contract.
    unsafe { with(ctx, (), |ctx| ctx.buffer.consume(size)) };
}

/// Moves up to `size` bytes to `data`. Returns how many, which is 0 if the buffer is empty for now, or -1.
///
/// # Safety
///
/// `ctx` must be null or a valid buffer, and `data` must be null or writable for `size` bytes.
#[no_mangle]
pub unsafe extern "C" fn XmfBipBuffer_Read(ctx: *mut XmfBipBuffer, data: *mut u8, size: usize) -> c_int {
    let body = |ctx: &XmfBipBuffer| {
        if size == 0 {
            return 0;
        }
        if data.is_null() {
            return -1;
        }
        // The size is at most the number of bytes to read, as C code can give more than what is writable.
        let size = size.min(MAX_LEN).min(ctx.buffer.len());
        // SAFETY: `data` is not null, and the caller guarantees the rest.
        let out = unsafe { slice::from_raw_parts_mut(data, size) };
        c_int::try_from(ctx.buffer.read(out)).unwrap_or(-1)
    };
    // SAFETY: Same contract.
    unsafe { with(ctx, -1, body) }
}

/// Adds up to `size` bytes from `data`. Returns how many were added, or -1 if there is no room.
///
/// # Safety
///
/// `ctx` must be null or a valid buffer, and `data` must be null or readable for `size` bytes.
#[no_mangle]
pub unsafe extern "C" fn XmfBipBuffer_Write(ctx: *mut XmfBipBuffer, data: *const u8, size: usize) -> c_int {
    let body = |ctx: &XmfBipBuffer| {
        if size == 0 {
            return 0;
        }
        if data.is_null() {
            return -1;
        }
        // SAFETY: `data` is not null, and the caller guarantees the rest.
        let data = unsafe { slice::from_raw_parts(data, size.min(MAX_LEN)) };
        ctx.buffer
            .write(data)
            .map_or(-1, |written| c_int::try_from(written).unwrap_or(-1))
    };
    // SAFETY: Same contract.
    unsafe { with(ctx, -1, body) }
}

/// Changes the state returned by [`XmfBipBuffer_GetSignaledState`], which stays `true` while there are bytes to read.
///
/// # Safety
///
/// `ctx` must be null or a valid buffer.
#[no_mangle]
pub unsafe extern "C" fn XmfBipBuffer_SetSignaledState(ctx: *mut XmfBipBuffer, signaled: bool) {
    // SAFETY: Same contract.
    unsafe { with(ctx, (), |ctx| ctx.buffer.set_signaled(signaled)) };
}

/// Returns `true` if there are bytes to read, or if the state was set.
///
/// # Safety
///
/// `ctx` must be null or a valid buffer.
#[no_mangle]
pub unsafe extern "C" fn XmfBipBuffer_GetSignaledState(ctx: *mut XmfBipBuffer) -> bool {
    // SAFETY: Same contract.
    unsafe { with(ctx, false, |ctx| ctx.buffer.is_signaled()) }
}
