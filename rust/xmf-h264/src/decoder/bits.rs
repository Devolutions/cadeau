use crate::error::{corrupt, DecodeError, Result};

/// Zeros after the data of a [`Payload`], so that reads near the end need no special case.
const PADDING: usize = 8;

/// Data of a NAL unit (RBSP): without its header and without emulation prevention bytes.
#[derive(Debug, Default)]
pub struct Payload {
    /// The data, then [`PADDING`] zeros.
    bytes: Vec<u8>,
    /// Position of the stop bit, after the last bit of data.
    end: usize,
}

impl Payload {
    /// Replaces the data with that of a NAL unit. `escaped` starts after the header of the unit.
    pub fn set(&mut self, escaped: &[u8]) -> Result<()> {
        self.bytes.clear();
        self.end = 0;
        self.bytes
            .try_reserve(escaped.len() + PADDING)
            .map_err(|_| DecodeError::OutOfMemory)?;
        let mut copied = 0;
        let mut at = 2;
        // Looks at one byte of three as long as it cannot be in 0, 0, 3.
        while at < escaped.len() {
            if escaped[at] > 3 {
                at += 3;
            } else if escaped[at] == 3 && escaped[at - 1] == 0 && escaped[at - 2] == 0 {
                self.bytes.extend_from_slice(&escaped[copied..at]);
                copied = at + 1;
                at += 3;
            } else {
                at += 1;
            }
        }
        self.bytes.extend_from_slice(&escaped[copied..]);
        self.end = match self.bytes.iter().rposition(|&byte| byte != 0) {
            Some(last) => last * 8 + 7 - self.bytes[last].trailing_zeros() as usize,
            None => 0,
        };
        self.bytes.extend_from_slice(&[0; PADDING]);
        Ok(())
    }

    pub fn reader(&self) -> BitReader<'_> {
        BitReader {
            bytes: &self.bytes,
            at: 0,
            end: self.end,
        }
    }
}

/// Reads bits, from the most significant one of each byte.
///
/// There are zeros after the end. The reads do not fail: [`check`](Self::check) tells if they went too far.
#[derive(Debug, Clone)]
pub struct BitReader<'a> {
    bytes: &'a [u8],
    at: usize,
    end: usize,
}

impl<'a> BitReader<'a> {
    /// The next 32 bits.
    #[inline(always)]
    pub fn peek(&self) -> u32 {
        let next = match self.bytes.get(self.at / 8..self.at / 8 + 8) {
            Some(bytes) => u64::from_be_bytes(bytes.try_into().expect("the slice has this length")),
            None => 0,
        };
        ((next << (self.at % 8)) >> 32) as u32
    }

    #[inline(always)]
    pub fn skip(&mut self, count: usize) {
        self.at += count;
    }

    /// Reads up to 32 bits.
    #[inline(always)]
    pub fn bits(&mut self, count: u32) -> u32 {
        let value = (u64::from(self.peek()) >> (32 - count)) as u32;
        self.at += count as usize;
        value
    }

    #[inline(always)]
    pub fn flag(&mut self) -> bool {
        self.bits(1) != 0
    }

    /// Reads an unsigned Exp-Golomb code. Codes that are too long give [`u32::MAX`], which is not a valid value.
    #[inline(always)]
    pub fn unsigned(&mut self) -> u32 {
        let zeros = self.peek().leading_zeros();
        if zeros < 16 {
            // At most 31 bits.
            let value = self.peek() >> (31 - 2 * zeros);
            self.at += 2 * zeros as usize + 1;
            value - 1
        } else {
            self.long_unsigned(zeros)
        }
    }

    #[cold]
    fn long_unsigned(&mut self, zeros: u32) -> u32 {
        self.at += zeros as usize;
        if zeros == 32 {
            return u32::MAX;
        }
        self.bits(zeros + 1) - 1
    }

    /// Reads a signed Exp-Golomb code.
    #[inline(always)]
    pub fn signed(&mut self) -> i32 {
        let code = i64::from(self.unsigned());
        (if code % 2 == 0 { -(code / 2) } else { (code + 1) / 2 }) as i32
    }

    /// Reads an unsigned Exp-Golomb code of at most `max`.
    pub fn unsigned_up_to(&mut self, max: u32, message: &'static str) -> Result<u32> {
        let value = self.unsigned();
        if value > max {
            return Err(corrupt(message));
        }
        Ok(value)
    }

    /// Reads a signed Exp-Golomb code between `min` and `max`.
    pub fn signed_between(&mut self, min: i32, max: i32, message: &'static str) -> Result<i32> {
        let value = self.signed();
        if !(min..=max).contains(&value) {
            return Err(corrupt(message));
        }
        Ok(value)
    }

    /// Whether there is data before the stop bit.
    #[inline(always)]
    pub fn has_more(&self) -> bool {
        self.at < self.end
    }

    /// Fails if more bits were read than there are.
    #[inline(always)]
    pub fn check(&self) -> Result<()> {
        if self.at > self.end {
            return Err(corrupt("truncated NAL unit"));
        }
        Ok(())
    }

    /// Goes to the next byte and returns the bytes from there, with the [`PADDING`].
    pub fn aligned_bytes(&mut self) -> &'a [u8] {
        self.at = self.at.div_ceil(8) * 8;
        self.bytes.get(self.at / 8..).unwrap_or(&[])
    }

    /// Number of bytes of [`aligned_bytes`](Self::aligned_bytes) without the padding.
    pub fn bytes_left(&self) -> usize {
        self.bytes.len().saturating_sub(PADDING + self.at / 8)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emulation_prevention_bytes_are_removed() {
        let cases: [(&[u8], &[u8]); 5] = [
            (&[1, 0, 0, 3, 1, 9], &[1, 0, 0, 1, 9]),
            (&[0, 0, 3, 0, 0, 3, 0, 0, 3], &[0, 0, 0, 0, 0, 0]),
            (&[0, 0, 4, 0, 3, 0, 0, 0, 3], &[0, 0, 4, 0, 3, 0, 0, 0]),
            (&[7, 7, 7, 0, 0, 3, 3], &[7, 7, 7, 0, 0, 3]),
            (&[0], &[0]),
        ];
        let mut payload = Payload::default();
        for (escaped, expected) in cases {
            payload.set(escaped).expect("enough memory");
            assert_eq!(payload.bytes[..payload.bytes.len() - PADDING], *expected);
        }
    }

    #[test]
    fn reads_bits_and_codes() {
        let mut payload = Payload::default();
        // 101, then the codes 1, 010, 00101, 0001000, then the stop bit.
        payload
            .set(&[0b1011_0100, 0b0101_0001, 0b0001_0000])
            .expect("enough memory");
        let mut reader = payload.reader();
        assert_eq!(reader.bits(0), 0);
        assert_eq!(reader.bits(3), 5);
        assert_eq!([reader.unsigned(), reader.unsigned()], [0, 1]);
        assert_eq!(reader.signed(), -2);
        assert_eq!(reader.unsigned(), 7);
        assert!(!reader.has_more());
        assert!(reader.check().is_ok());
        assert!(reader.flag());
        assert!(reader.check().is_err());
    }

    #[test]
    fn reads_long_codes() {
        let mut payload = Payload::default();
        // 16 zeros, 1, 16 zeros, and the stop bit.
        payload.set(&[0, 0, 0x80, 0, 0x40]).expect("enough memory");
        assert_eq!(payload.reader().unsigned(), 0xffff);
        // 31 zeros, then 32 ones.
        payload
            .set(&[0, 0, 0, 1, 0xff, 0xff, 0xff, 0xff])
            .expect("enough memory");
        assert_eq!(payload.reader().unsigned(), u32::MAX - 1);
        payload.set(&[0, 0, 0, 0, 0xff]).expect("enough memory");
        assert_eq!(payload.reader().unsigned(), u32::MAX);
        assert_eq!(payload.reader().signed(), i32::MIN);
    }
}
