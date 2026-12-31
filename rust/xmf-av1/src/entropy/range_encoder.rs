//! Writes symbols, so that the decoder of section 8.2 of the specification reads them.

use super::{split, Cdf};

/// Bits of the window of the decoder.
const WINDOW_BITS: u32 = 15;

/// Arithmetic encoder of a tile.
#[derive(Debug, Clone)]
pub struct RangeEncoder {
    data: Vec<u8>,
    /// Start of the range. The bits above the window are ready for the output, except for a carry.
    low: u64,
    /// Bits above the window.
    pending: u32,
    range: u32,
    is_adaptive: bool,
}

impl RangeEncoder {
    /// `is_adaptive` is false when the probabilities stay the same.
    #[cfg(test)]
    pub fn new(is_adaptive: bool) -> Self {
        Self::with_memory(Vec::new(), is_adaptive)
    }

    /// The same, with memory from another encoder. What it has is lost.
    pub fn with_memory(mut data: Vec<u8>, is_adaptive: bool) -> Self {
        data.clear();
        Self {
            data,
            low: 0,
            pending: 0,
            range: 1 << 15,
            is_adaptive,
        }
    }

    /// The bytes that are written, to prepare memory for the next ones.
    pub fn data_mut(&mut self) -> &mut Vec<u8> {
        &mut self.data
    }

    /// Writes a symbol with `symbol_count` values, and adapts its probabilities.
    pub fn symbol<const LEN: usize>(&mut self, cdf: &mut Cdf<LEN>, symbol_count: usize, symbol: usize) {
        debug_assert!(symbol < symbol_count && symbol_count <= LEN);
        let boundary = |symbol: usize| {
            let probability = if symbol < LEN - 1 { cdf.0[symbol] } else { 0 };
            split(self.range, probability, symbol_count - 1 - symbol)
        };
        let previous = if symbol > 0 { boundary(symbol - 1) } else { self.range };
        self.encode(previous, boundary(symbol));
        if self.is_adaptive {
            cdf.adapt(symbol, symbol_count);
        }
    }

    /// Writes a symbol with two values.
    pub fn flag(&mut self, cdf: &mut Cdf<2>, value: bool) {
        self.symbol(cdf, 2, usize::from(value));
    }

    /// Writes a bit whose values are as likely.
    pub fn bit(&mut self, value: bool) {
        let middle = split(self.range, 1 << 14, 1);
        if value {
            self.encode(middle, 0);
        } else {
            self.encode(self.range, middle);
        }
    }

    /// Writes an integer of `count` bits.
    pub fn bits(&mut self, value: u32, count: u32) {
        for index in (0..count).rev() {
            self.bit(value >> index & 1 == 1);
        }
    }

    /// Writes an integer below `limit`.
    pub fn below(&mut self, value: u32, limit: u32) {
        debug_assert!(value < limit);
        let width = limit.ilog2() + 1;
        let short_count = (1 << width) - limit;
        if value < short_count {
            self.bits(value, width - 1);
        } else {
            self.bits(value + short_count, width);
        }
    }

    /// Returns about how many bits are written, in 1/8 of a bit.
    #[allow(dead_code)] // For the choices of the encoder.
    pub fn position(&self) -> u64 {
        let whole = 8 * self.data.len() as u64 + u64::from(self.pending);
        // The logarithm of the range, with straight lines between the powers of 2.
        8 * (whole + 1) - u64::from((self.range - (1 << 15)) >> 12)
    }

    /// Goes on with the part of the range between two boundaries, which are distances from its end.
    fn encode(&mut self, previous: u32, current: u32) {
        self.low += u64::from(self.range - previous);
        let size = previous - current;
        let shift = size.leading_zeros() - 16;
        self.range = size << shift;
        self.low <<= shift;
        self.pending += shift;
        if self.pending >= 32 {
            self.pending -= 32;
            self.flush_word();
        }
    }

    /// Moves 32 bits above the window and `pending` to the output.
    fn flush_word(&mut self) {
        let shift = WINDOW_BITS + self.pending;
        let word = self.low >> shift;
        self.low &= (1 << shift) - 1;
        // The range can be twice as large as the window, so the carry can be 2.
        let mut carry = (word >> 32) as u8;
        for byte in self.data.iter_mut().rev() {
            if carry == 0 {
                break;
            }
            let (sum, has_carry) = byte.overflowing_add(carry);
            *byte = sum;
            carry = u8::from(has_carry);
        }
        self.data.extend_from_slice(&(word as u32).to_be_bytes());
    }

    /// Returns the data. It ends with a one and zeros, which are also the trailing bits of the unit.
    pub fn finish(mut self) -> Vec<u8> {
        // The one is the first bit of the window, see "exit process for symbol decoder". One such value is in the range.
        const END: u64 = 1 << (WINDOW_BITS - 1);
        self.low = ((self.low + END - 1) >> WINDOW_BITS << WINDOW_BITS) + END;
        let bit_count = self.pending + 1;
        let missing = 32 - self.pending;
        self.low <<= missing;
        self.pending = 0;
        self.flush_word();
        self.data.truncate(self.data.len() - 4 + bit_count.div_ceil(8) as usize);
        self.data
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Cdf, RangeDecoder};
    use super::*;

    /// Numbers that look random.
    fn numbers(count: usize) -> impl Iterator<Item = u32> {
        std::iter::successors(Some(0x1234_5678u32), |x| {
            let x = x ^ (x << 13);
            let x = x ^ (x >> 17);
            Some(x ^ (x << 5))
        })
        .take(count)
    }

    #[test]
    fn decoder_reads_what_the_encoder_writes() {
        for count in (0..200).chain([5000]) {
            for is_adaptive in [false, true] {
                let mut small = Cdf::<2>::new([32000]);
                let mut wide = Cdf::<16>::new([10, 20, 9000, 20000, 32000, 32700, 32760]);
                let mut full = Cdf::<4>::new([5000, 20000, 31000]);
                let mut cdfs = (small, wide, full);
                let mut encoder = RangeEncoder::new(is_adaptive);
                for number in numbers(count) {
                    let value = (number >> 8) as usize;
                    match number % 5 {
                        0 => encoder.flag(&mut small, value % 16 == 0),
                        1 => encoder.symbol(&mut wide, 8, value % 8),
                        2 => encoder.symbol(&mut full, 4, value % 4),
                        3 => encoder.below(value as u32 % 37, 37),
                        _ => encoder.bits(value as u32 % 1024, 10),
                    }
                }
                let position = encoder.position();
                let data = encoder.finish();
                assert!(
                    (position / 8).abs_diff(8 * data.len() as u64) < 16,
                    "{position} {}",
                    data.len()
                );

                let mut decoder = RangeDecoder::new(&data, is_adaptive);
                for number in numbers(count) {
                    let value = (number >> 8) as usize;
                    match number % 5 {
                        0 => assert_eq!(decoder.flag(&mut cdfs.0), value % 16 == 0),
                        1 => assert_eq!(decoder.symbol(&mut cdfs.1, 8), value % 8),
                        2 => assert_eq!(decoder.symbol(&mut cdfs.2, 4), value % 4),
                        3 => assert_eq!(decoder.below(37), value as u32 % 37),
                        _ => assert_eq!(decoder.bits(10), value as u32 % 1024),
                    }
                }
                assert_eq!((small, wide, full), cdfs);
                assert!(decoder.has_valid_end(), "{count} symbols");
            }
        }
    }
}
