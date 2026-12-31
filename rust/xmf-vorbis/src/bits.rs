//! Reads the bits of a packet, the lowest one of each byte first.

#[derive(Clone, Debug)]
pub(crate) struct BitReader<'a> {
    /// What is not in `buffer` yet.
    rest: &'a [u8],
    /// The next bits. Those after `len` are zero, or the right ones.
    buffer: u64,
    len: u32,
}

impl<'a> BitReader<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Self {
        Self {
            rest: data,
            buffer: 0,
            len: 0,
        }
    }

    /// Makes sure that `buffer` has 32 bits, or all those that are left.
    #[inline]
    fn fill(&mut self) {
        if self.len < 32 {
            if let Some(next) = self.rest.get(..8) {
                let next = u64::from_le_bytes(next.try_into().expect("eight bytes"));
                self.buffer |= next << self.len;
                self.rest = &self.rest[((63 - self.len) >> 3) as usize..];
                self.len |= 56;
            } else {
                self.fill_at_end();
            }
        }
    }

    #[cold]
    fn fill_at_end(&mut self) {
        while self.len <= 56 {
            let Some((&byte, rest)) = self.rest.split_first() else {
                break;
            };
            self.buffer |= u64::from(byte) << self.len;
            self.len += 8;
            self.rest = rest;
        }
    }

    /// Returns the next 32 bits, with zeros after the end.
    #[inline]
    pub(crate) fn peek(&mut self) -> u32 {
        self.fill();
        self.buffer as u32
    }

    /// Skips bits that [`peek`](Self::peek) gave. Returns `None` if there are not enough, and nothing is left then.
    #[inline]
    pub(crate) fn skip(&mut self, count: u32) -> Option<()> {
        debug_assert!(count <= 32, "{count} bits");
        if count > self.len {
            *self = Self::new(&[]);
            return None;
        }
        self.buffer >>= count;
        self.len -= count;
        Some(())
    }

    /// Reads up to 32 bits. Returns `None` if there are not enough, and nothing is left then.
    #[inline]
    pub(crate) fn read(&mut self, count: u32) -> Option<u32> {
        let bits = self.peek();
        self.skip(count)?;
        Some(if count < 32 { bits & ((1 << count) - 1) } else { bits })
    }

    pub(crate) fn read_flag(&mut self) -> Option<bool> {
        Some(self.read(1)? != 0)
    }

    /// Reads up to 16 bits.
    pub(crate) fn read_usize(&mut self, count: u32) -> Option<usize> {
        self.read(count).map(|value| value as usize)
    }

    pub(crate) fn bits_left(&self) -> usize {
        self.rest.len().saturating_mul(8).saturating_add(self.len as usize)
    }
}

/// The number of bits that `value` needs, `ilog` of the specification.
pub(crate) fn bit_width(value: u32) -> u32 {
    u32::BITS - value.leading_zeros()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bits_come_from_the_lowest() {
        let data: Vec<u8> = (0..40).map(|i: u8| i.wrapping_mul(37) ^ 0x5a).collect();
        let bit = |at: usize| u32::from(data[at / 8] >> (at % 8) & 1);
        for step in 1..=32 {
            let mut reader = BitReader::new(&data);
            let mut at = 0;
            while at + step <= data.len() * 8 {
                let expected = (0..step).fold(0, |value, i| value | bit(at + i) << i);
                assert_eq!(reader.read(step as u32), Some(expected), "{step} bits at {at}");
                at += step;
                assert_eq!(reader.bits_left(), data.len() * 8 - at);
            }
            if at < data.len() * 8 {
                assert_eq!(reader.read(step as u32), None);
                assert_eq!(reader.read(1), None, "nothing is left");
            }
        }
    }
}
