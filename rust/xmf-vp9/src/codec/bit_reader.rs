//! Reader for the uncompressed header.

use crate::error::{corrupt, Result};

/// Reads big-endian bit fields. Reading past the end is an error.
pub(crate) struct BitReader<'a> {
    data: &'a [u8],
    /// Position in bits.
    pos: usize,
}

impl<'a> BitReader<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    /// Number of bytes read so far, including the last one if it was only read in part.
    pub(crate) fn bytes_read(&self) -> usize {
        self.pos.div_ceil(8)
    }

    /// Reads `n` bits, at most 32.
    pub(crate) fn read_bits(&mut self, n: u32) -> Result<u32> {
        let mut value = 0;
        for _ in 0..n {
            value = (value << 1) | u32::from(self.read_flag()?);
        }
        Ok(value)
    }

    pub(crate) fn read_flag(&mut self) -> Result<bool> {
        let Some(byte) = self.data.get(self.pos / 8) else {
            return Err(corrupt("truncated frame header"));
        };
        let bit = (byte >> (7 - self.pos % 8)) & 1;
        self.pos += 1;
        Ok(bit == 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_big_endian_fields() {
        let mut r = BitReader::new(&[0b1010_0110, 0x5a]);
        assert_eq!(r.read_bits(3), Ok(0b101));
        assert_eq!(r.bytes_read(), 1);
        assert_eq!(r.read_flag(), Ok(false));
        assert_eq!(r.read_bits(8), Ok(0b0110_0101));
        assert_eq!(r.bytes_read(), 2);
        assert_eq!(r.read_bits(4), Ok(0xa));
        assert!(r.read_flag().is_err());
        assert_eq!(r.bytes_read(), 2);
    }
}
