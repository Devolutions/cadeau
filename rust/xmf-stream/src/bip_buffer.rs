use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard};

use crate::state::State;
use crate::BufferError;

/// A growable byte queue shared by a writer and a reader.
///
/// Cloning gives another handle to the same buffer, which is freed with its last handle.
///
/// The bytes are stored in at most two contiguous blocks (a "bip buffer"), so some of the free space may be unusable
/// until the reader catches up. [`write`](Self::write) can therefore store fewer bytes than `capacity() - len()`.
///
/// Each method takes a lock for its whole duration, so the handles can be used from any thread. The lock is only held to
/// copy bytes, never to wait for the other side.
#[derive(Clone)]
pub struct BipBuffer {
    state: Arc<Mutex<State>>,
}

impl BipBuffer {
    /// Creates a buffer of at least `capacity` bytes.
    ///
    /// # Errors
    ///
    /// Fails if `capacity` is zero, or if the memory cannot be allocated.
    pub fn new(capacity: usize) -> Result<Self, BufferError> {
        let state = State::new(capacity)?;
        Ok(Self {
            state: Arc::new(Mutex::new(state)),
        })
    }

    /// Returns the number of bytes waiting to be read.
    pub fn len(&self) -> usize {
        self.lock().len()
    }

    /// Returns whether there is nothing to read.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns the number of bytes allocated for the buffer.
    pub fn capacity(&self) -> usize {
        self.lock().capacity()
    }

    /// Grows the buffer to at least `capacity` bytes and keeps its content. It never shrinks.
    ///
    /// # Errors
    ///
    /// Fails if the memory cannot be allocated. The buffer is left unchanged.
    pub fn grow(&self, capacity: usize) -> Result<(), BufferError> {
        self.lock().grow(capacity)
    }

    /// Discards the content.
    pub fn clear(&self) {
        self.lock().clear();
    }

    /// Copies as many bytes as possible into the buffer, and returns their number.
    ///
    /// The buffer grows only if `data` is larger than its whole capacity, whatever it already contains. Memory is
    /// therefore bounded by the largest write. Use [`write_all`](Self::write_all) to grow as needed.
    ///
    /// # Errors
    ///
    /// Fails if nothing can be stored because the buffer is full, or if the memory cannot be allocated.
    pub fn write(&self, data: &[u8]) -> Result<usize, BufferError> {
        self.lock().write(data)
    }

    /// Copies all the bytes into the buffer, which grows if needed.
    ///
    /// Memory is only bounded by how far the reader is behind.
    ///
    /// # Errors
    ///
    /// Fails if the memory cannot be allocated. Nothing is written in this case.
    pub fn write_all(&self, data: &[u8]) -> Result<(), BufferError> {
        self.lock().write_all(data)
    }

    /// Moves bytes from the buffer into `out`, and returns their number.
    ///
    /// Returns less than `out.len()` only when the buffer becomes empty.
    pub fn read(&self, out: &mut [u8]) -> usize {
        self.lock().read(out)
    }

    /// Returns the largest block that can be reserved for writing without growing the buffer.
    ///
    /// Reading may increase it. Only writing decreases it.
    pub fn contiguous_space(&self) -> usize {
        self.lock().free_region().size
    }

    /// Copies up to `max` bytes from the first contiguous block, without consuming them. Zero means no limit.
    ///
    /// Returns `None` if the buffer is empty, or if the copy cannot be allocated.
    pub fn peek_block(&self, max: usize) -> Option<Vec<u8>> {
        self.lock().peek_block(max)
    }

    /// Copies exactly `size` bytes without consuming them, after making them contiguous if needed.
    ///
    /// Making them contiguous allows [`consume`](Self::consume) to discard them at once. The capacity does not change.
    ///
    /// Returns `None` if fewer than `size` bytes are available, if `size` is zero, or if the memory cannot be allocated.
    pub fn peek_exact(&self, size: usize) -> Option<Vec<u8>> {
        self.lock().peek_exact(size)
    }

    /// Discards up to `size` bytes, without going past the end of the first contiguous block.
    pub fn consume(&self, size: usize) {
        self.lock().consume(size);
    }

    /// Returns whether there is something to read, or [`set_signaled`](Self::set_signaled) asked for the signal.
    pub fn is_signaled(&self) -> bool {
        self.lock().is_signaled()
    }

    /// Sets the signaled state of an empty buffer, or resets it.
    ///
    /// The state stays signaled as long as there is something to read, so that resetting it cannot hide data that
    /// arrived in the meantime. It is also reset when the buffer becomes empty.
    pub fn set_signaled(&self, signaled: bool) {
        self.lock().set_signaled(signaled);
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("no operation panics while holding the lock")
    }
}

impl fmt::Debug for BipBuffer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = self.lock();
        f.debug_struct("BipBuffer")
            .field("len", &state.len())
            .field("capacity", &state.capacity())
            .field("signaled", &state.is_signaled())
            .finish_non_exhaustive()
    }
}

const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<BipBuffer>();
};
