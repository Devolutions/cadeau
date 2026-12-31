//! Writes bits, from the lowest one of each byte.

use crate::error::OutOfMemory;

/// Most bytes that [`BitWriter::put`] can add.
const PUT_LEN: usize = 4;

#[derive(Debug, Clone, Default)]
pub(super) struct BitWriter {
    bytes: Vec<u8>,
    /// Bits that are not in `bytes` yet.
    pending: u64,
    /// Number of pending bits, less than 32.
    pending_len: u32,
}

impl BitWriter {
    /// Makes room for some calls of [`put`](Self::put).
    pub(super) fn reserve(&mut self, puts: usize) -> Result<(), OutOfMemory> {
        self.bytes.try_reserve(puts * PUT_LEN).map_err(|_| OutOfMemory)
    }

    /// Writes the `len` lowest bits, at most 32. The other ones must be zeros.
    #[inline]
    pub(super) fn put(&mut self, bits: u32, len: u32) {
        self.pending |= u64::from(bits) << self.pending_len;
        self.pending_len += len;
        if self.pending_len >= 32 {
            self.bytes.extend_from_slice(&(self.pending as u32).to_le_bytes());
            self.pending >>= 32;
            self.pending_len -= 32;
        }
    }

    /// Number of bytes, with the last one that can be incomplete.
    pub(super) fn len(&self) -> usize {
        self.bytes.len() + self.pending_len.div_ceil(8) as usize
    }

    pub(super) fn into_bytes(mut self) -> Vec<u8> {
        let len = self.pending_len.div_ceil(8) as usize;
        self.bytes.extend_from_slice(&self.pending.to_le_bytes()[..len]);
        self.bytes
    }
}
