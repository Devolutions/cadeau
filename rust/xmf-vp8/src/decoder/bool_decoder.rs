//! Arithmetic decoder.

/// Added to [`BoolDecoder::count`] when the data ends, so that the zeros that follow need no refill.
const LOTS_OF_BITS: i32 = 0x4000_0000;

/// Reads booleans of known probabilities. After the end of the data, reads zero bits.
#[derive(Debug, Clone, Default)]
pub(crate) struct BoolDecoder<'a> {
    /// What is not in `value` yet.
    data: &'a [u8],
    /// The next bits of the data, from the most significant one.
    value: u64,
    /// Number of bits in `value`, minus the 8 that the next boolean needs.
    count: i32,
    /// The size of the range, from 128 to 255, minus one.
    last: u32,
    /// Whether reads that need more than the data are noted in `is_starved`.
    is_strict: bool,
    is_starved: bool,
}

impl<'a> BoolDecoder<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Self {
        let mut decoder = Self {
            data,
            value: 0,
            count: -8,
            last: 254,
            is_strict: false,
            is_starved: false,
        };
        decoder.fill();
        decoder
    }

    /// Makes [`is_starved`](Self::is_starved) usable, instead of [`is_past_end`](Self::is_past_end).
    ///
    /// Nothing must have been read before.
    pub(crate) fn make_strict(&mut self) {
        self.is_strict = true;
        if self.count > u64::BITS as i32 {
            self.count -= LOTS_OF_BITS;
        }
        // Even if nothing is read.
        self.is_starved = self.count < 0;
    }

    #[inline]
    fn fill(&mut self) {
        // Position in `value` of the next byte.
        let shift = u64::BITS as i32 - 16 - self.count;
        if let Some(&[a, b, c, d, e, f, g, h, _]) = self.data.get(..9) {
            let len = (shift >> 3) + 1;
            // Bits that do not fill a byte are read again by the next refill.
            self.value |= u64::from_be_bytes([a, b, c, d, e, f, g, h]) >> (56 - shift);
            self.count += len * 8;
            self.data = &self.data[len as usize..];
        } else {
            // By value, so that the compiler can keep the fields in registers.
            *self = self.clone().filled_from_last_bytes(shift);
        }
    }

    #[cold]
    #[inline(never)]
    fn filled_from_last_bytes(mut self, mut shift: i32) -> Self {
        if self.is_strict {
            self.is_starved |= self.data.is_empty();
        } else if (self.data.len() as i32) * 8 <= shift + 8 {
            self.count += LOTS_OF_BITS;
        }
        while let Some((&byte, rest)) = self.data.split_first() {
            if shift < 0 {
                break;
            }
            self.value |= u64::from(byte) << shift;
            self.count += 8;
            self.data = rest;
            shift -= 8;
        }
        self
    }

    /// Reads a boolean that is false with a probability of `probability / 256`.
    #[inline]
    pub(crate) fn read(&mut self, probability: u8) -> bool {
        if self.count < 0 {
            self.fill();
        }
        // The size of the first part, minus one.
        let split = (self.last * u32::from(probability)) >> 8;
        let bit = (self.value >> 56) as u32 > split;
        let range = if bit {
            self.value -= u64::from(split + 1) << 56;
            self.last - split
        } else {
            split + 1
        };
        self.normalize(range);
        bit
    }

    /// Same as [`read`](Self::read), with a path for each result. This is faster when the result is easy to predict.
    #[allow(clippy::inline_always)] // Faster where most results are the same.
    #[inline(always)]
    pub(crate) fn read_predictable(&mut self, probability: u8) -> bool {
        if self.count < 0 {
            self.fill();
        }
        let split = (self.last * u32::from(probability)) >> 8;
        if (self.value >> 56) as u32 > split {
            self.value -= u64::from(split + 1) << 56;
            self.normalize(self.last - split);
            true
        } else {
            self.normalize(split + 1);
            false
        }
    }

    /// Brings the range back between 128 and 255.
    #[inline]
    fn normalize(&mut self, range: u32) {
        let shift = 7 ^ (31 ^ (range | 1).leading_zeros());
        self.last = (range << shift) - 1;
        self.value <<= shift;
        self.count -= shift as i32;
    }

    /// Reads a boolean that is false half of the time.
    #[inline]
    pub(crate) fn read_flag(&mut self) -> bool {
        self.read(128)
    }

    /// Reads the sign of `magnitude`, and applies it. This must not be the first boolean of the data.
    ///
    /// Signs cannot be predicted, so there is no branch.
    #[inline]
    pub(crate) fn read_sign_of(&mut self, magnitude: i16) -> i16 {
        if self.count < 0 {
            self.fill();
        }
        // The range is at most 254 after the first boolean, so that both halves need a shift of one bit.
        let split = self.last >> 1;
        let is_negative = (self.value >> 56) as u32 > split;
        let mask = u64::from(is_negative).wrapping_neg();
        self.value = (self.value - (u64::from(split + 1) << 56 & mask)) << 1;
        self.last = self.last.wrapping_add(mask as u32) | 1;
        self.count -= 1;
        (magnitude ^ mask as i16).wrapping_sub(mask as i16)
    }

    /// Reads an unsigned number of at most 8 bits.
    pub(crate) fn read_literal(&mut self, bits: u32) -> u8 {
        (0..bits).fold(0, |value, _| value << 1 | u8::from(self.read_flag()))
    }

    /// Reads a number of `bits` bits, at most 7, then its sign.
    pub(crate) fn read_signed(&mut self, bits: u32) -> i8 {
        let magnitude = self.read_literal(bits) as i8;
        if self.read_flag() {
            -magnitude
        } else {
            magnitude
        }
    }

    /// Reads a flag, then a number like [`read_signed`](Self::read_signed) if the flag is set.
    pub(crate) fn read_optional_signed(&mut self, bits: u32) -> Option<i8> {
        self.read_flag().then(|| self.read_signed(bits))
    }

    /// Whether what was read goes past the end of the data.
    pub(crate) fn is_past_end(&self) -> bool {
        self.count > u64::BITS as i32 && self.count < LOTS_OF_BITS
    }

    /// Whether a boolean depends on what is after the end of the data. This is what libwebp checks.
    ///
    /// [`is_past_end`](Self::is_past_end) is also true if only the shift after the last boolean goes past the end.
    pub(crate) fn is_starved(&self) -> bool {
        self.is_starved
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_ways_to_read_give_the_same_booleans() {
        let mut state = 9u32;
        let mut random = || {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 8) as u8
        };
        let data: Vec<u8> = (0..500).map(|_| random()).collect();
        let mut reader = BoolDecoder::new(&data);
        let mut other = reader.clone();
        assert_eq!(reader.read(128), other.read_predictable(128));
        // This also reads after the end of the data.
        for i in 0..10_000 {
            if random() < 128 {
                let probability = random().max(1);
                assert_eq!(
                    reader.read(probability),
                    other.read_predictable(probability),
                    "boolean {i}"
                );
            } else {
                let magnitude = 1 + i16::from(random());
                let expected = if reader.read_flag() { -magnitude } else { magnitude };
                assert_eq!(other.read_sign_of(magnitude), expected, "boolean {i}");
            }
            assert_eq!(
                (reader.value, reader.count, reader.last),
                (other.value, other.count, other.last)
            );
        }
    }
}
