//! The single-threaded state machine behind [`BipBuffer`](crate::BipBuffer).
//!
//! The placement of the blocks and the capacities are those of `XmfBipBuffer.c`, because they decide how many bytes a
//! partial write stores.

use crate::BufferError;

/// Unit in which the muxer grows the buffer.
const PAGE_SIZE: usize = 4096;

/// A range of the storage.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Region {
    pub(crate) index: usize,
    pub(crate) size: usize,
}

impl Region {
    fn end(self) -> usize {
        self.index + self.size
    }
}

#[derive(Debug)]
pub(crate) struct State {
    /// The part of the buffer that was written at least once. Its allocation has room for `capacity` bytes, so that
    /// extending it never reallocates, and memory is not touched before it is needed.
    storage: Vec<u8>,
    capacity: usize,
    /// The oldest bytes (block A in the C code). At index 0 when empty.
    primary: Region,
    /// Number of bytes that wrapped around to the start of the storage (block B). They follow those of `primary`, and
    /// always end before them in the storage. Zero when `primary` is empty.
    wrapped: usize,
    /// Whether the state was set by the caller. It is reset when the buffer becomes empty.
    forced_signal: bool,
}

impl State {
    pub(crate) fn new(capacity: usize) -> Result<Self, BufferError> {
        if capacity == 0 {
            return Err(BufferError::ZeroCapacity);
        }

        let capacity = padded(capacity)?;
        Ok(Self {
            storage: allocate(capacity)?,
            capacity,
            primary: Region::default(),
            wrapped: 0,
            forced_signal: false,
        })
    }

    pub(crate) fn len(&self) -> usize {
        self.primary.size + self.wrapped
    }

    pub(crate) fn capacity(&self) -> usize {
        self.capacity
    }

    pub(crate) fn clear(&mut self) {
        self.primary = Region::default();
        self.wrapped = 0;
        self.forced_signal = false;
    }

    pub(crate) fn is_signaled(&self) -> bool {
        self.forced_signal || self.len() > 0
    }

    pub(crate) fn set_signaled(&mut self, signaled: bool) {
        self.forced_signal = signaled;
    }

    pub(crate) fn grow(&mut self, capacity: usize) -> Result<(), BufferError> {
        let capacity = padded(capacity)?;
        if capacity <= self.capacity {
            return Ok(());
        }
        self.relocate(capacity)
    }

    /// Moves the content to the start of a new allocation of `capacity` bytes.
    fn relocate(&mut self, capacity: usize) -> Result<(), BufferError> {
        let mut storage = allocate(capacity)?;
        storage.extend_from_slice(self.primary_bytes());
        storage.extend_from_slice(&self.storage[..self.wrapped]);

        self.primary = Region {
            index: 0,
            size: storage.len(),
        };
        self.wrapped = 0;
        self.storage = storage;
        self.capacity = capacity;
        Ok(())
    }

    /// Returns where the next bytes go. It may be empty even if there is unused space elsewhere.
    pub(crate) fn free_region(&self) -> Region {
        if self.wrapped > 0 {
            return Region {
                index: self.wrapped,
                size: self.primary.index - self.wrapped,
            };
        }

        let after = self.capacity - self.primary.end();
        if after >= self.primary.index {
            Region {
                index: self.primary.end(),
                size: after,
            }
        } else {
            Region {
                index: 0,
                size: self.primary.index,
            }
        }
    }

    /// Returns how many bytes two blocks can store without moving the content.
    fn writable(&self) -> usize {
        let region = self.free_region();
        if region.index == self.primary.end() {
            // The space before the content is used next.
            region.size + self.primary.index
        } else {
            region.size
        }
    }

    pub(crate) fn write(&mut self, data: &[u8]) -> Result<usize, BufferError> {
        if data.is_empty() {
            return Ok(0);
        }

        if self.free_region().size < data.len() {
            self.grow(data.len())?;
        }

        match self.push(data) {
            0 => Err(BufferError::Full),
            written => Ok(written),
        }
    }

    pub(crate) fn write_all(&mut self, data: &[u8]) -> Result<(), BufferError> {
        if self.writable() < data.len() {
            self.make_room(data.len())?;
        }

        let written = self.push(data);
        debug_assert_eq!(written, data.len(), "{:?}", self.primary);
        Ok(())
    }

    /// Moves the content to the start of an allocation that has room for `additional` more bytes.
    fn make_room(&mut self, additional: usize) -> Result<(), BufferError> {
        let needed = self
            .len()
            .checked_add(additional)
            .and_then(|size| size.checked_next_multiple_of(PAGE_SIZE))
            .ok_or(BufferError::OutOfMemory)?;

        if needed <= self.capacity {
            return self.relocate(self.capacity);
        }

        // Growing by a constant factor avoids copying the whole backlog for every page when the reader is stalled.
        let comfortable = self.capacity.saturating_add(self.capacity / 2).max(needed);
        self.relocate(comfortable).or_else(|_| self.relocate(needed))
    }

    /// Stores what fits, which takes at most two blocks.
    fn push(&mut self, data: &[u8]) -> usize {
        let written = self.push_block(data);
        written + self.push_block(&data[written..])
    }

    fn push_block(&mut self, data: &[u8]) -> usize {
        let region = self.free_region();
        let data = &data[..data.len().min(region.size)];
        if data.is_empty() {
            return 0;
        }

        // Overwrite the bytes already read, then extend the storage. It cannot leave a gap, because a region starts
        // either at the start of the storage or after bytes already written.
        let overwritten = data.len().min(self.storage.len() - region.index);
        let (over, new) = data.split_at(overwritten);
        self.storage[region.index..region.index + overwritten].copy_from_slice(over);
        self.storage.extend_from_slice(new);

        if region.index == self.primary.end() {
            self.primary.size += data.len();
        } else {
            self.wrapped += data.len();
        }
        data.len()
    }

    pub(crate) fn read(&mut self, out: &mut [u8]) -> usize {
        let read = self.pop_block(out);
        read + self.pop_block(&mut out[read..])
    }

    fn pop_block(&mut self, out: &mut [u8]) -> usize {
        let size = out.len().min(self.primary.size);
        out[..size].copy_from_slice(&self.primary_bytes()[..size]);
        self.consume(size);
        size
    }

    pub(crate) fn consume(&mut self, size: usize) {
        if self.primary.size == 0 {
            return;
        }

        if size < self.primary.size {
            self.primary.index += size;
            self.primary.size -= size;
            return;
        }

        self.primary = Region {
            index: 0,
            size: self.wrapped,
        };
        self.wrapped = 0;
        if self.primary.size == 0 {
            self.forced_signal = false;
        }
    }

    pub(crate) fn peek_block(&self, max: usize) -> Option<Vec<u8>> {
        if self.primary.size == 0 {
            return None;
        }

        let size = match max {
            0 => self.primary.size,
            max => max.min(self.primary.size),
        };
        let mut block = allocate(size).ok()?;
        block.extend_from_slice(&self.primary_bytes()[..size]);
        Some(block)
    }

    pub(crate) fn peek_exact(&mut self, size: usize) -> Option<Vec<u8>> {
        if size == 0 || self.len() < size {
            return None;
        }

        if self.primary.size < size {
            self.relocate(self.capacity).ok()?;
        }
        self.peek_block(size)
    }

    fn primary_bytes(&self) -> &[u8] {
        &self.storage[self.primary.index..self.primary.end()]
    }
}

/// Returns the capacity that the C code allocates for a request.
///
/// It was probably meant to round up to a page, but callers can observe the capacity, so the formula is kept.
fn padded(size: usize) -> Result<usize, BufferError> {
    size.checked_add(size % PAGE_SIZE).ok_or(BufferError::OutOfMemory)
}

fn allocate(capacity: usize) -> Result<Vec<u8>, BufferError> {
    let mut storage = Vec::new();
    storage
        .try_reserve_exact(capacity)
        .map_err(|_| BufferError::OutOfMemory)?;
    Ok(storage)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A full buffer of 4096 bytes, with `read` bytes consumed.
    fn partly_read(read: usize) -> State {
        let mut state = State::new(PAGE_SIZE).expect("small buffer");
        assert_eq!(state.write(&[1; PAGE_SIZE]), Ok(PAGE_SIZE));
        state.consume(read);
        state
    }

    #[test]
    fn capacity_is_padded_like_the_c_code() {
        for (requested, expected) in [(1, 2), (4095, 8190), (4096, 4096), (4097, 4098), (8192, 8192)] {
            let state = State::new(requested).expect("small buffer");
            assert_eq!(state.capacity(), expected, "requested {requested}");
        }
    }

    #[test]
    fn writes_wrap_around() {
        let mut state = partly_read(1000);
        assert_eq!(state.write(&[2; 300]), Ok(300));
        assert_eq!((state.wrapped, state.len()), (300, 3396));
        assert_eq!(state.free_region(), Region { index: 300, size: 700 });

        let mut out = [0; PAGE_SIZE];
        assert_eq!(state.read(&mut out), 3396);
        assert_eq!(out[..3096], [1; 3096]);
        assert_eq!(out[3096..3396], [2; 300]);
        assert_eq!(state.primary, Region::default());
    }

    #[test]
    fn extending_the_storage_never_reallocates() {
        let mut state = State::new(PAGE_SIZE).expect("small buffer");
        let allocation = state.storage.as_ptr();
        for _ in 0..100 {
            assert_eq!(state.write(&[3; 700]), Ok(700));
            state.consume(650);
            state.consume(650);
        }
        assert_eq!(state.storage.as_ptr(), allocation);
        assert!(state.storage.len() <= state.capacity());
    }

    #[test]
    fn write_all_moves_the_content_when_free_space_is_split() {
        // 100 bytes are free after the content, and 3000 before it. The C code only uses the largest of the two.
        let mut state = State::new(PAGE_SIZE).expect("small buffer");
        state.write(&[1; 3996]).expect("room");
        state.consume(3000);
        assert_eq!(state.writable(), 3000);

        state.write_all(&[2; 3100]).expect("room");
        assert_eq!((state.capacity(), state.len()), (PAGE_SIZE, PAGE_SIZE));

        let mut out = [0; PAGE_SIZE];
        assert_eq!(state.read(&mut out), PAGE_SIZE);
        assert_eq!(out[..996], [1; 996]);
        assert_eq!(out[996..], [2; 3100]);
    }

    #[test]
    fn write_all_grows_by_a_constant_factor() {
        let mut state = State::new(PAGE_SIZE).expect("small buffer");
        let mut allocations = 0;
        for _ in 0..4096 {
            let capacity = state.capacity();
            state.write_all(&[0; 1024]).expect("memory");
            allocations += usize::from(state.capacity() != capacity);
        }
        assert_eq!(state.len(), 4 << 20);
        assert!(allocations < 25, "{allocations} allocations");
        assert!(state.capacity() <= state.len() / 2 * 3 + PAGE_SIZE);
    }
}
