//! Reader of the headers of packets.

/// Reads bits, from the highest one of each byte.
#[derive(Debug, Clone)]
pub(crate) struct Bits<'data> {
    data: &'data [u8],
    position: usize,
}

impl<'data> Bits<'data> {
    pub(crate) fn new(data: &'data [u8]) -> Self {
        Self { data, position: 0 }
    }

    pub(crate) fn flag(&mut self) -> Option<bool> {
        let byte = self.data.get(self.position / 8)?;
        let bit = byte >> (7 - self.position % 8) & 1;
        self.position += 1;
        Some(bit == 1)
    }

    /// Reads an integer of at most 32 bits.
    pub(crate) fn read(&mut self, count: u32) -> Option<u32> {
        (0..count).try_fold(0, |value, _| Some(value << 1 | u32::from(self.flag()?)))
    }

    /// Reads an integer of at most 8 bits.
    pub(crate) fn byte(&mut self, count: u32) -> Option<u8> {
        self.read(count)?.try_into().ok()
    }

    pub(crate) fn skip(&mut self, count: u32) -> Option<()> {
        (0..count).try_for_each(|_| self.flag().map(drop))
    }

    /// Reads an integer that starts with as many zeros as it has other bits, after a one.
    pub(crate) fn exp_golomb(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while !self.flag()? {
            zeros += 1;
        }
        // With more zeros, there is no other bit, and the value is the largest one.
        if zeros >= 32 {
            return Some(u32::MAX);
        }
        Some(self.read(zeros)? + ((1 << zeros) - 1))
    }
}
