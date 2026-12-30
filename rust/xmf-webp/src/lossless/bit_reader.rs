//! Reads numbers of a few bits, from the least significant bit.

/// After the end of the data, reads zeros.
#[derive(Debug, Clone)]
pub(super) struct BitReader<'a> {
    /// What is not in `bits` yet.
    data: &'a [u8],
    /// The next bits. Those after the first `count` ones are either zeros or the next ones of the data.
    bits: u64,
    count: u32,
    /// How many of the bits that were ever added are not in the data.
    padding: u32,
}

impl<'a> BitReader<'a> {
    /// Number of bits that can be read after a refill.
    pub(super) const REFILLED: u32 = 56;

    pub(super) fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            bits: 0,
            count: 0,
            padding: 0,
        }
    }

    /// Makes at least [`REFILLED`](Self::REFILLED) bits available.
    #[inline]
    pub(super) fn refill(&mut self) {
        if let Some(&[a, b, c, d, e, f, g, h]) = self.data.get(..8) {
            self.bits |= u64::from_le_bytes([a, b, c, d, e, f, g, h]) << self.count;
            let len = (63 - self.count) >> 3;
            self.data = &self.data[len as usize..];
            self.count |= 56;
        } else {
            self.refill_from_last_bytes();
        }
    }

    #[cold]
    fn refill_from_last_bytes(&mut self) {
        while self.count < Self::REFILLED {
            if let Some((&byte, rest)) = self.data.split_first() {
                self.bits |= u64::from(byte) << self.count;
                self.data = rest;
            } else {
                // Only grows for as long as something reads, and what reads checks `is_past_end`.
                self.padding = self.padding.saturating_add(8);
            }
            self.count += 8;
        }
    }

    /// Same as [`refill`](Self::refill), only if there are fewer than `count` bits.
    #[inline]
    pub(super) fn ensure(&mut self, count: u32) {
        if self.count < count {
            self.refill();
        }
    }

    /// The next bits. Only those made available are right.
    #[inline]
    pub(super) fn peek(&self) -> u32 {
        self.bits as u32
    }

    /// Skips bits that are available.
    #[inline]
    pub(super) fn skip(&mut self, count: u32) {
        self.bits >>= count;
        self.count -= count;
    }

    /// Reads a number of bits that are available, at most 24.
    #[inline]
    pub(super) fn take(&mut self, count: u32) -> u32 {
        let value = self.peek() & ((1 << count) - 1);
        self.skip(count);
        value
    }

    /// Reads a number of at most 24 bits.
    pub(super) fn read(&mut self, count: u32) -> u32 {
        self.ensure(count);
        self.take(count)
    }

    /// Whether more was read than what the data has.
    #[inline]
    pub(super) fn is_past_end(&self) -> bool {
        self.padding > self.count
    }
}
