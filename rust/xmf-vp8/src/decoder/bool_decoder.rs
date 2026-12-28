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
    range: u32,
}

impl<'a> BoolDecoder<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Self {
        let mut decoder = Self {
            data,
            value: 0,
            count: -8,
            range: 255,
        };
        decoder.fill();
        decoder
    }

    #[inline]
    fn fill(&mut self) {
        // Position in `value` of the next byte.
        let shift = u64::BITS as i32 - 16 - self.count;
        if let Some(&[a, b, c, d, e, f, g, h, _]) = self.data.get(..9) {
            let len = shift / 8 + 1;
            // Bits that do not fill a byte are read again by the next refill.
            self.value |= u64::from_be_bytes([a, b, c, d, e, f, g, h]) >> (56 - shift);
            self.count += len * 8;
            self.data = &self.data[len as usize..];
        } else {
            self.fill_from_last_bytes(shift);
        }
    }

    #[cold]
    fn fill_from_last_bytes(&mut self, mut shift: i32) {
        if (self.data.len() as i32) * 8 <= shift + 8 {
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
    }

    /// Reads a boolean that is false with a probability of `probability / 256`.
    #[inline]
    pub(crate) fn read(&mut self, probability: u8) -> bool {
        let split = 1 + (((self.range - 1) * u32::from(probability)) >> 8);
        if self.count < 0 {
            self.fill();
        }
        let big_split = u64::from(split) << 56;
        let bit = self.value >= big_split;
        let range = if bit {
            self.value -= big_split;
            self.range - split
        } else {
            split
        };
        // Bring the range back between 128 and 255.
        let shift = range.leading_zeros() - 24;
        self.range = range << shift;
        self.value <<= shift;
        self.count -= shift as i32;
        bit
    }

    /// Reads a boolean that is false half of the time.
    #[inline]
    pub(crate) fn read_flag(&mut self) -> bool {
        self.read(128)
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
}
