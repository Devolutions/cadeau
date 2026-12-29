use std::fmt;
use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicUsize, Ordering};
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
/// Every method is atomic, so the handles can be used from any thread. The methods that change the content take a lock,
/// which is only held to copy bytes, never to wait for the other side. [`len`](Self::len), [`capacity`](Self::capacity),
/// [`is_signaled`](Self::is_signaled) and reading from an empty buffer take none, so polling does not slow the writer.
#[derive(Clone)]
pub struct BipBuffer {
    shared: Arc<Shared>,
}

struct Shared {
    state: Mutex<State>,
    /// What can be known without the lock, updated each time it is released.
    summary: Summary,
}

struct Summary {
    /// The length, and the signaled state in the lowest bit. A single value, so that both are always from the same time.
    /// Nothing is lost, as an allocation has at most `isize::MAX` bytes.
    len_and_signal: AtomicUsize,
    capacity: AtomicUsize,
}

impl Summary {
    fn new(state: &State) -> Self {
        Self {
            len_and_signal: AtomicUsize::new(Self::len_and_signal(state)),
            capacity: AtomicUsize::new(state.capacity()),
        }
    }

    fn update(&self, state: &State) {
        self.len_and_signal
            .store(Self::len_and_signal(state), Ordering::Release);
        self.capacity.store(state.capacity(), Ordering::Release);
    }

    fn len_and_signal(state: &State) -> usize {
        state.len() << 1 | usize::from(state.is_signaled())
    }
}

/// The locked state. Updates the summary when dropped, before the lock is released.
struct Locked<'a> {
    state: MutexGuard<'a, State>,
    summary: &'a Summary,
}

impl Deref for Locked<'_> {
    type Target = State;

    fn deref(&self) -> &State {
        &self.state
    }
}

impl DerefMut for Locked<'_> {
    fn deref_mut(&mut self) -> &mut State {
        &mut self.state
    }
}

impl Drop for Locked<'_> {
    fn drop(&mut self) {
        self.summary.update(&self.state);
    }
}

impl BipBuffer {
    /// Creates a buffer of at least `capacity` bytes.
    ///
    /// # Errors
    ///
    /// Fails if `capacity` is zero, or if the memory cannot be allocated.
    pub fn new(capacity: usize) -> Result<Self, BufferError> {
        let state = State::new(capacity)?;
        let summary = Summary::new(&state);
        Ok(Self {
            shared: Arc::new(Shared {
                state: Mutex::new(state),
                summary,
            }),
        })
    }

    /// Returns the number of bytes waiting to be read.
    pub fn len(&self) -> usize {
        self.shared.summary.len_and_signal.load(Ordering::Acquire) >> 1
    }

    /// Returns whether there is nothing to read.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns the number of bytes allocated for the buffer.
    pub fn capacity(&self) -> usize {
        self.shared.summary.capacity.load(Ordering::Acquire)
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
        if self.is_empty() {
            return 0;
        }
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
        copy(self.lock().peek_block(max)?)
    }

    /// Same as [`peek_block`](Self::peek_block), but replaces the content of `block`, to reuse its memory.
    ///
    /// Returns whether it was possible. If not, `block` is left empty.
    pub fn peek_block_into(&self, max: usize, block: &mut Vec<u8>) -> bool {
        copy_into(self.lock().peek_block(max), block)
    }

    /// Copies exactly `size` bytes without consuming them, after making them contiguous if needed.
    ///
    /// Making them contiguous allows [`consume`](Self::consume) to discard them at once. The capacity does not change.
    ///
    /// Returns `None` if fewer than `size` bytes are available, if `size` is zero, or if the memory cannot be allocated.
    pub fn peek_exact(&self, size: usize) -> Option<Vec<u8>> {
        copy(self.lock().peek_exact(size)?)
    }

    /// Same as [`peek_exact`](Self::peek_exact), but replaces the content of `block`, to reuse its memory.
    ///
    /// Returns whether it was possible. If not, `block` is left empty.
    pub fn peek_exact_into(&self, size: usize, block: &mut Vec<u8>) -> bool {
        copy_into(self.lock().peek_exact(size), block)
    }

    /// Discards up to `size` bytes, without going past the end of the first contiguous block.
    pub fn consume(&self, size: usize) {
        self.lock().consume(size);
    }

    /// Returns whether there is something to read, or [`set_signaled`](Self::set_signaled) asked for the signal.
    pub fn is_signaled(&self) -> bool {
        self.shared.summary.len_and_signal.load(Ordering::Acquire) & 1 != 0
    }

    /// Sets the signaled state of an empty buffer, or resets it.
    ///
    /// The state stays signaled as long as there is something to read, so that resetting it cannot hide data that
    /// arrived in the meantime. It is also reset when the buffer becomes empty.
    pub fn set_signaled(&self, signaled: bool) {
        self.lock().set_signaled(signaled);
    }

    fn lock(&self) -> Locked<'_> {
        Locked {
            state: self
                .shared
                .state
                .lock()
                .expect("no operation panics while holding the lock"),
            summary: &self.shared.summary,
        }
    }
}

/// Returns `None` if there is not enough memory.
fn copy(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut block = Vec::new();
    copy_into(Some(bytes), &mut block).then_some(block)
}

fn copy_into(bytes: Option<&[u8]>, block: &mut Vec<u8>) -> bool {
    block.clear();
    let Some(bytes) = bytes else {
        return false;
    };
    if block.try_reserve_exact(bytes.len()).is_err() {
        return false;
    }
    block.extend_from_slice(bytes);
    true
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
