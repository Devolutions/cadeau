//! Compares the results with the native implementation.
//!
//! These tests do nothing unless `XMF_REFERENCE_LIBRARY` is the path of a native XMF library.

use std::ffi::{c_int, c_void};
use std::{env, ptr, slice};

use libloading::{Library, Symbol};
use xmf_stream::{BipBuffer, BufferError};

use crate::random::{Pattern, Random};

const LIBRARY_VARIABLE: &str = "XMF_REFERENCE_LIBRARY";

type Handle = *mut c_void;
type New = unsafe extern "C" fn(usize) -> Handle;
type OnHandle = unsafe extern "C" fn(Handle);
type GetSize = unsafe extern "C" fn(Handle) -> usize;
type GetFlag = unsafe extern "C" fn(Handle) -> bool;
type SetFlag = unsafe extern "C" fn(Handle, bool);
type Grow = unsafe extern "C" fn(Handle, usize) -> bool;
type Read = unsafe extern "C" fn(Handle, *mut u8, usize) -> c_int;
type Write = unsafe extern "C" fn(Handle, *const u8, usize) -> c_int;
type Reserve = unsafe extern "C" fn(Handle, usize) -> *mut u8;
type TryReserve = unsafe extern "C" fn(Handle, usize, *mut usize) -> *mut u8;
type Commit = unsafe extern "C" fn(Handle, usize);

struct Reference {
    library: Library,
}

/// A buffer of the native library, used from one thread only.
struct NativeBuffer<'lib> {
    library: &'lib Library,
    handle: Handle,
}

impl Reference {
    /// Returns `None` if the tests must be skipped.
    fn open() -> Option<Self> {
        let path = env::var_os(LIBRARY_VARIABLE)?;
        // SAFETY: The variable is set by the developer to a trusted library.
        let library = unsafe { Library::new(&path) };
        Some(Self {
            library: library.unwrap_or_else(|error| panic!("{LIBRARY_VARIABLE} is {path:?}: {error}")),
        })
    }

    fn buffer(&self, size: usize) -> Option<NativeBuffer<'_>> {
        // SAFETY: The type matches the declaration in `XmfBipBuffer.h`.
        let new: Symbol<'_, New> = unsafe { self.library.get(b"XmfBipBuffer_New") }.expect("exported function");
        // SAFETY: There is no precondition.
        let handle = unsafe { new(size) };
        (!handle.is_null()).then_some(NativeBuffer {
            library: &self.library,
            handle,
        })
    }
}

impl NativeBuffer<'_> {
    /// # Safety
    ///
    /// `T` must be the type of the function in `XmfBipBuffer.h`.
    unsafe fn function<T>(&self, name: &str) -> Symbol<'_, T> {
        // SAFETY: Same precondition.
        unsafe { self.library.get(name.as_bytes()) }.expect("exported function")
    }

    fn len(&self) -> usize {
        // SAFETY: The type matches the declaration.
        let used_size = unsafe { self.function::<GetSize>("XmfBipBuffer_UsedSize") };
        // SAFETY: The handle is valid.
        unsafe { used_size(self.handle) }
    }

    fn capacity(&self) -> usize {
        // SAFETY: The type matches the declaration.
        let buffer_size = unsafe { self.function::<GetSize>("XmfBipBuffer_BufferSize") };
        // SAFETY: The handle is valid.
        unsafe { buffer_size(self.handle) }
    }

    fn grow(&self, size: usize) -> bool {
        // SAFETY: The type matches the declaration.
        let grow = unsafe { self.function::<Grow>("XmfBipBuffer_Grow") };
        // SAFETY: The handle is valid.
        unsafe { grow(self.handle, size) }
    }

    fn clear(&self) {
        // SAFETY: The type matches the declaration.
        let clear = unsafe { self.function::<OnHandle>("XmfBipBuffer_Clear") };
        // SAFETY: The handle is valid.
        unsafe { clear(self.handle) };
    }

    fn is_signaled(&self) -> bool {
        // SAFETY: The type matches the declaration.
        let get = unsafe { self.function::<GetFlag>("XmfBipBuffer_GetSignaledState") };
        // SAFETY: The handle is valid.
        unsafe { get(self.handle) }
    }

    fn set_signaled(&self, signaled: bool) {
        // SAFETY: The type matches the declaration.
        let set = unsafe { self.function::<SetFlag>("XmfBipBuffer_SetSignaledState") };
        // SAFETY: The handle is valid.
        unsafe { set(self.handle, signaled) };
    }

    fn write(&self, data: &[u8]) -> c_int {
        // SAFETY: The type matches the declaration.
        let write = unsafe { self.function::<Write>("XmfBipBuffer_Write") };
        // SAFETY: The handle is valid, and `data` is readable for its length.
        unsafe { write(self.handle, data.as_ptr(), data.len()) }
    }

    fn read(&self, size: usize) -> Vec<u8> {
        // SAFETY: The type matches the declaration.
        let read = unsafe { self.function::<Read>("XmfBipBuffer_Read") };
        let mut out = vec![0; size];
        // SAFETY: The handle is valid, and `out` is writable for its length.
        let status = unsafe { read(self.handle, out.as_mut_ptr(), size) };
        out.truncate(usize::try_from(status).expect("the handle is not null"));
        out
    }

    /// Reserves a block and fills what was reserved with the start of `data`. Returns the reserved size.
    fn write_try_reserve(&self, data: &[u8]) -> usize {
        // SAFETY: The type matches the declaration.
        let reserve = unsafe { self.function::<TryReserve>("XmfBipBuffer_WriteTryReserve") };
        let mut reserved = 0;
        // SAFETY: The handle is valid, and `reserved` is writable.
        let block = unsafe { reserve(self.handle, data.len(), &mut reserved) };
        if block.is_null() {
            return 0;
        }
        assert!(reserved <= data.len());
        // SAFETY: The function gave `reserved` bytes at `block`, and `data` is not shorter.
        unsafe { ptr::copy_nonoverlapping(data.as_ptr(), block, reserved) };
        reserved
    }

    /// Reserves a block of the size of `data`, without writing to it.
    fn write_reserve(&self, size: usize) -> *mut u8 {
        // SAFETY: The type matches the declaration.
        let reserve = unsafe { self.function::<Reserve>("XmfBipBuffer_WriteReserve") };
        // SAFETY: The handle is valid.
        unsafe { reserve(self.handle, size) }
    }

    fn write_commit(&self, size: usize) {
        // SAFETY: The type matches the declaration.
        let commit = unsafe { self.function::<Commit>("XmfBipBuffer_WriteCommit") };
        // SAFETY: The handle is valid.
        unsafe { commit(self.handle, size) };
    }

    fn read_try_reserve(&self, size: usize) -> Option<Vec<u8>> {
        // SAFETY: The type matches the declaration.
        let reserve = unsafe { self.function::<TryReserve>("XmfBipBuffer_ReadTryReserve") };
        let mut reserved = 0;
        // SAFETY: The handle is valid, and `reserved` is writable.
        let block = unsafe { reserve(self.handle, size, &mut reserved) };
        // SAFETY: The function gave `reserved` bytes at `block`.
        (!block.is_null()).then(|| unsafe { slice::from_raw_parts(block, reserved) }.to_vec())
    }

    fn read_reserve(&self, size: usize) -> Option<Vec<u8>> {
        // SAFETY: The type matches the declaration.
        let reserve = unsafe { self.function::<Reserve>("XmfBipBuffer_ReadReserve") };
        // SAFETY: The handle is valid.
        let block = unsafe { reserve(self.handle, size) };
        // SAFETY: The function gave `size` bytes at `block`.
        (!block.is_null()).then(|| unsafe { slice::from_raw_parts(block, size) }.to_vec())
    }

    fn read_commit(&self, size: usize) {
        // SAFETY: The type matches the declaration.
        let commit = unsafe { self.function::<Commit>("XmfBipBuffer_ReadCommit") };
        // SAFETY: The handle is valid.
        unsafe { commit(self.handle, size) };
    }
}

impl Drop for NativeBuffer<'_> {
    fn drop(&mut self) {
        // SAFETY: The type matches the declaration.
        let free = unsafe { self.function::<OnHandle>("XmfBipBuffer_Free") };
        // SAFETY: The handle is valid, and is not used anymore.
        unsafe { free(self.handle) };
    }
}

#[test]
fn random_operations_give_the_same_results() {
    let Some(reference) = Reference::open() else { return };
    for seed in 0..500 {
        check(&reference, seed);
    }
}

fn check(reference: &Reference, seed: u64) {
    let mut random = Random::new(seed);
    let capacity = 1 + random.up_to(9000);
    let native = reference.buffer(capacity).expect("small buffer");
    let buffer = BipBuffer::new(capacity).expect("small buffer");
    let mut pattern = Pattern::new();

    for step in 0..400 {
        let context = format!("seed {seed}, step {step}, {buffer:?}");
        // Zero is covered by `known_differences`, except for `XmfBipBuffer_ReadTryReserve`.
        let size = 1 + random.up_to(6000);

        match random.up_to(9) {
            0..=2 => {
                let data = pattern.take(size);
                let written = buffer
                    .write(&data)
                    .ok()
                    .map(|size| c_int::try_from(size).expect("small write"));
                assert_eq!(native.write(&data), written.unwrap_or(-1), "{context}");
            }
            3 => {
                let data = pattern.take(size);
                let reserved = native.write_try_reserve(&data);
                assert_eq!(reserved, size.min(buffer.contiguous_space()), "{context}");
                // Committing nothing is allowed, and committing too much is clamped.
                let committed = random.up_to(size);
                native.write_commit(committed);
                let written = committed.min(reserved);
                assert_eq!(buffer.write(&data[..written]), Ok(written), "{context}");
            }
            4..=6 => {
                let mut out = vec![0; size];
                let read = buffer.read(&mut out);
                assert_eq!(native.read(size), out[..read], "{context}");
            }
            7 => {
                let is_split = size <= buffer.len() && buffer.peek_block(0).is_some_and(|block| block.len() < size);
                assert_eq!(native.read_reserve(size), buffer.peek_exact(size), "{context}");
                if is_split {
                    // Only the C code grows to join the blocks. Do the same, to compare what follows.
                    buffer.grow(buffer.capacity() + 1).expect("memory");
                }
                let consumed = random.up_to(size);
                native.read_commit(consumed);
                buffer.consume(consumed);
            }
            8 => {
                let size = size * random.up_to(1);
                assert_eq!(native.read_try_reserve(size), buffer.peek_block(size), "{context}");
                native.read_commit(size);
                buffer.consume(size);
            }
            _ if random.up_to(9) == 0 => {
                native.clear();
                buffer.clear();
            }
            _ => assert_eq!(native.grow(size), buffer.grow(size).is_ok(), "{context}"),
        }

        assert_eq!(native.len(), buffer.len(), "{context}");
        assert_eq!(native.capacity(), buffer.capacity(), "{context}");
    }
}

/// Pins the bugs of the C code that this crate does not reproduce.
#[test]
fn known_differences() {
    let Some(reference) = Reference::open() else { return };
    assert!(reference.buffer(0).is_none());

    // The signaled state can be set, but never reset.
    let native = reference.buffer(4096).expect("small buffer");
    assert!(!native.is_signaled());
    native.set_signaled(false);
    assert!(native.is_signaled());

    // Writing nothing fails when the buffer is full.
    assert_eq!(native.write(&[]), 0);
    assert_eq!(native.write(&[1; 4096]), 4096);
    assert_eq!(native.write(&[]), -1);

    // A size close to the limit wraps around, and is reported as a success.
    assert!(native.grow(usize::MAX));
    assert_eq!(native.capacity(), 4096);

    // Joining the blocks grows the buffer each time, even if there is always room.
    let growing = reference.buffer(4096).expect("small buffer");
    for _ in 0..1000 {
        while growing.read_try_reserve(0).map_or(0, |block| block.len()) == growing.len() {
            growing.write(&[1; 1000]);
            growing.read_commit(900);
        }
        let len = growing.len();
        assert!(growing.read_reserve(len).is_some());
        growing.read_commit(len);
    }
    assert!(growing.capacity() > 1_000_000, "{}", growing.capacity());

    // Reserving nothing for reading fails, but grows the buffer.
    assert_eq!(native.read_reserve(0), None);
    assert_eq!(native.capacity(), 4098);
}

/// `XmfBipBuffer_WriteReserve` does not tell that the block is smaller than requested, so that filling it overflows.
#[test]
fn native_write_reserve_returns_short_blocks() {
    let Some(reference) = Reference::open() else { return };
    let native = reference.buffer(4096).expect("small buffer");
    assert_eq!(native.write(&[1; 4000]), 4000);

    assert!(!native.write_reserve(4096).is_null());
    assert_eq!((native.len(), native.capacity()), (4000, 4096));
    native.write_commit(4096);
    assert_eq!(native.len(), 4096, "only 96 bytes were reserved");
}

/// `XmfMkvWriter_Write` grows the buffer by the total free space it needs, which may be split in unusable parts.
#[test]
fn native_muxer_truncates_a_write_when_free_space_is_split() {
    let Some(reference) = Reference::open() else { return };
    let data = [2; 4150];

    let native = reference.buffer(8192).expect("small buffer");
    assert_eq!(native.write(&[1; 8142]), 8142);
    native.read_commit(4100);
    assert!(native.grow((native.len() + data.len()).next_multiple_of(4096)));
    assert_eq!(native.write(&data), 4100, "50 bytes are lost");

    let buffer = BipBuffer::new(8192).expect("small buffer");
    buffer.write_all(&[1; 8142]).expect("room");
    buffer.consume(4100);
    assert_eq!(buffer.write_all(&data), Ok::<_, BufferError>(()));
    assert_eq!((buffer.len(), buffer.capacity()), (4042 + 4150, 8192));
}
