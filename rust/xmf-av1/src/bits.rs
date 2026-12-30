//! Bits of the headers: section 4.10 of the specification.

use crate::error::{DecodeError, Result};

/// Reads the values of a header, from the highest bit of each byte.
#[derive(Debug, Clone)]
pub struct BitReader<'data> {
    data: &'data [u8],
    position: usize,
}

impl<'data> BitReader<'data> {
    pub fn new(data: &'data [u8]) -> Self {
        Self { data, position: 0 }
    }

    pub fn flag(&mut self) -> Result<bool> {
        let byte = self
            .data
            .get(self.position / 8)
            .ok_or(DecodeError::Corrupt("a header is cut"))?;
        let bit = byte >> (7 - self.position % 8) & 1;
        self.position += 1;
        Ok(bit == 1)
    }

    /// `f(n)`, for at most 32 bits.
    pub fn bits(&mut self, count: u32) -> Result<u32> {
        (0..count).try_fold(0, |value, _| Ok(value << 1 | u32::from(self.flag()?)))
    }

    /// `f(n)`, for at most 8 bits.
    pub fn byte(&mut self, count: u32) -> Result<u8> {
        debug_assert!(count <= 8);
        Ok(self.bits(count)? as u8)
    }

    /// `su(n)`: signed integer on `count` bits, with its sign.
    pub fn signed(&mut self, count: u32) -> Result<i32> {
        let value = self.bits(count)? as i32;
        let sign = 1 << (count - 1);
        Ok(if value & sign == 0 { value } else { value - 2 * sign })
    }

    /// `ns(n)`: integer below `limit`.
    pub fn below(&mut self, limit: u32) -> Result<u32> {
        let width = u32::BITS - limit.leading_zeros();
        let short_count = (1 << width) - limit;
        let value = self.bits(width - 1)?;
        if value < short_count {
            return Ok(value);
        }
        Ok((value << 1) - short_count + self.bits(1)?)
    }

    /// `uvlc()`
    pub fn variable(&mut self) -> Result<u32> {
        let mut zeros = 0;
        while !self.flag()? {
            zeros += 1;
        }
        if zeros >= 32 {
            return Ok(u32::MAX);
        }
        Ok(self.bits(zeros)? + ((1 << zeros) - 1))
    }

    /// Skips to the start of the next byte, and returns its index.
    pub fn align(&mut self) -> usize {
        self.position = self.position.next_multiple_of(8);
        self.position / 8
    }
}

/// Writes the values of a header.
#[derive(Debug, Clone, Default)]
pub struct BitWriter {
    data: Vec<u8>,
    /// Bits used in the last byte. 0 when it is full.
    used: u32,
}

impl BitWriter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn flag(&mut self, value: bool) {
        if self.used == 0 {
            self.data.push(0);
        }
        if let Some(byte) = self.data.last_mut() {
            *byte |= u8::from(value) << (7 - self.used);
        }
        self.used = (self.used + 1) % 8;
    }

    /// `f(n)`, for at most 32 bits.
    pub fn bits(&mut self, value: u32, count: u32) {
        debug_assert!(count == 32 || value < 1 << count);
        for shift in (0..count).rev() {
            self.flag(value >> shift & 1 == 1);
        }
    }

    /// `su(n)`: signed integer on `count` bits, with its sign.
    pub fn signed(&mut self, value: i32, count: u32) {
        self.bits(value as u32 & ((1 << count) - 1), count);
    }

    /// `ns(n)`: integer below `limit`.
    pub fn below(&mut self, value: u32, limit: u32) {
        let width = u32::BITS - limit.leading_zeros();
        let short_count = (1 << width) - limit;
        if value < short_count {
            self.bits(value, width - 1);
        } else {
            self.bits(value + short_count, width);
        }
    }

    /// Fills the last byte with zeros.
    pub fn align(&mut self) {
        self.used = 0;
    }

    /// Ends the payload of a unit: a one, then zeros.
    pub fn finish_with_trailing_bits(mut self) -> Vec<u8> {
        self.flag(true);
        self.data
    }

    /// Returns the bytes, with zeros in what is left of the last one.
    pub fn finish(self) -> Vec<u8> {
        self.data
    }
}

/// `leb128()`: returns an integer, and how many bytes it takes.
pub fn read_leb128(data: &[u8]) -> Result<(u32, usize)> {
    let mut value = 0;
    for (index, byte) in data.iter().take(8).enumerate() {
        value |= u64::from(byte & 0x7F) << (7 * index);
        if byte & 0x80 == 0 {
            let value = u32::try_from(value).map_err(|_| DecodeError::Corrupt("a size is too large"))?;
            return Ok((value, index + 1));
        }
    }
    Err(DecodeError::Corrupt("a size has no end"))
}

/// Writes an integer as `leb128()`.
pub fn write_leb128(mut value: u32, out: &mut Vec<u8>) {
    while value >= 0x80 {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_are_read_as_written() {
        let mut writer = BitWriter::new();
        writer.flag(true);
        writer.bits(0xDEAD_BEEF, 32);
        writer.signed(-5, 7);
        writer.signed(63, 7);
        for limit in 1..20 {
            for value in 0..limit {
                writer.below(value, limit);
            }
        }
        let data = writer.finish_with_trailing_bits();
        let mut reader = BitReader::new(&data);
        assert_eq!(reader.flag(), Ok(true));
        assert_eq!(reader.bits(32), Ok(0xDEAD_BEEF));
        assert_eq!(reader.signed(7), Ok(-5));
        assert_eq!(reader.signed(7), Ok(63));
        for limit in 1..20 {
            for value in 0..limit {
                assert_eq!(reader.below(limit), Ok(value));
            }
        }
        assert_eq!(reader.flag(), Ok(true));
        assert_eq!(reader.align(), data.len());
        assert!(reader.flag().is_err());
    }

    #[test]
    fn variable_length_integers() {
        assert_eq!(BitReader::new(&[0b1000_0000]).variable(), Ok(0));
        assert_eq!(BitReader::new(&[0b0110_0000]).variable(), Ok(2));
        assert_eq!(BitReader::new(&[0b0010_1000]).variable(), Ok(4));
        assert_eq!(BitReader::new(&[0, 0, 0, 0, 0x80]).variable(), Ok(u32::MAX));

        for value in [0, 1, 127, 128, 300, u32::MAX] {
            let mut data = Vec::new();
            write_leb128(value, &mut data);
            assert_eq!(read_leb128(&data), Ok((value, data.len())));
        }
        assert!(read_leb128(&[0x80; 9]).is_err());
        assert!(read_leb128(&[0xFF, 0xFF, 0xFF, 0xFF, 0x7F]).is_err());
        assert!(read_leb128(&[]).is_err());
    }
}
