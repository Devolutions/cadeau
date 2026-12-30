//! Boolean (arithmetic) decoder of section 9.2.
//!
//! The specification keeps an 8-bit `BoolValue` and shifts in one bit per renormalisation step.
//! This implementation keeps `BoolValue` in the top 8 bits of a 64-bit window whose lower bits
//! hold the next bits of the input, which is equivalent and needs a refill only every few bytes.
//! Reading past the end of the data yields zero bits, as the specification does once
//! `BoolMaxBits` is exhausted.
//!
//! The window is refilled exactly when and as libvpx does on 64-bit targets: [`BoolDecoder::is_exhausted`] and
//! [`BoolDecoder::end`] depend on it, and they decide which damaged frames are errors.

use super::first_n;
use crate::error::{corrupt, Result};

/// Added to `count` once all the data is in the window, so that it can no longer reach zero.
const LOTS_OF_BITS: i32 = 0x4000_0000;

/// How many bits to shift each range, for it to have eight bits.
static SHIFTS: [u8; 256] = {
    let mut shifts = [0; 256];
    let mut range = 1;
    while range < 256 {
        shifts[range] = (range as u8).leading_zeros() as u8;
        range += 1;
    }
    shifts
};

/// Each range once it is shifted.
static RANGES: [u8; 256] = {
    let mut ranges = [0; 256];
    let mut range = 1;
    while range < 256 {
        ranges[range] = (range as u8) << (range as u8).leading_zeros();
        range += 1;
    }
    ranges
};

/// Shifts a range until it has eight bits. Also gives by how many bits.
///
/// Each symbol depends on the range that the one before it left. Tables take less time than to count the zeros and to
/// shift.
#[inline(always)]
pub fn normalized(range: u32) -> (u32, u32) {
    let index = usize::from(range as u8);
    (u32::from(RANGES[index]), u32::from(SHIFTS[index]))
}

#[derive(Clone)]
pub struct BoolDecoder<'a> {
    data: &'a [u8],
    pos: usize,
    /// BoolValue in bits 56..63, followed by `count` valid input bits.
    value: u64,
    count: i32,
    range: u32,
}

impl<'a> BoolDecoder<'a> {
    /// init_bool (9.2.1).
    pub fn new(data: &'a [u8]) -> Result<Self> {
        if data.is_empty() {
            return Err(corrupt("empty partition"));
        }
        let mut d = BoolDecoder {
            data,
            pos: 0,
            value: 0,
            count: -8,
            range: 255,
        };
        if d.read_bool(128) {
            return Err(corrupt("marker bit set at the start of a partition"));
        }
        Ok(d)
    }

    /// Puts more input bits in the window.
    ///
    /// It takes and gives values, so that a decoder that is a local variable can stay in registers.
    fn refill(data: &[u8], mut pos: usize, mut value: u64, mut count: i32) -> (usize, u64, i32) {
        let rest = &data[pos..];
        // Room for whole bytes below the top 8 bits and the `count` valid bits.
        let mut shift = 48 - count;
        if let (true, Some(&bytes)) = (rest.len() > 8, first_n::<_, 8>(rest)) {
            let bits = (shift & !7) + 8;
            value |= (u64::from_be_bytes(bytes) >> (64 - bits)) << (shift & 7);
            return (pos + (bits / 8) as usize, value, count + bits);
        }
        let bits_over = shift + 8 - rest.len() as i32 * 8;
        let mut loop_end = 0;
        if bits_over >= 0 {
            count += LOTS_OF_BITS;
            loop_end = bits_over;
        }
        for &b in rest {
            if shift < loop_end {
                break;
            }
            value |= (b as u64) << shift;
            pos += 1;
            count += 8;
            shift -= 8;
        }
        (pos, value, count)
    }

    /// Whether more bits were read than there are in the data (`vpx_reader_has_error`).
    pub fn is_exhausted(&self) -> bool {
        self.count > 64 && self.count < LOTS_OF_BITS
    }

    /// Position of the first byte that was not needed (`vpx_reader_find_end`).
    pub fn end(&self) -> usize {
        let (mut pos, mut count) = (self.pos, self.count);
        while count > 8 && count < 64 {
            count -= 8;
            pos -= 1;
        }
        pos
    }

    /// read_bool (9.2.2).
    #[inline(always)]
    pub fn read_bool(&mut self, p: u8) -> bool {
        if self.count < 0 {
            (self.pos, self.value, self.count) = Self::refill(self.data, self.pos, self.value, self.count);
        }
        let split = 1 + (((self.range - 1) * p as u32) >> 8);
        let bigsplit = (split as u64) << 56;
        // The outcome is close to random: select instead of branching on it.
        let bit = self.value >= bigsplit;
        let m = (bit as u64).wrapping_neg();
        self.value -= bigsplit & m;
        let m32 = m as u32;
        self.range = ((self.range - split) & m32) | (split & !m32);
        self.normalize();
        bit
    }

    /// The same as [`read_bool`](Self::read_bool), for a caller that branches on the result: the processor can then guess
    /// both the result and the next state, and go on.
    #[inline(always)]
    pub fn read_branch(&mut self, p: u8) -> bool {
        if self.count < 0 {
            (self.pos, self.value, self.count) = Self::refill(self.data, self.pos, self.value, self.count);
        }
        let split = 1 + (((self.range - 1) * p as u32) >> 8);
        let bigsplit = (split as u64) << 56;
        let bit = self.value >= bigsplit;
        // The end of both cases is the same, but sharing it makes the compiler select the next state.
        if bit {
            self.value -= bigsplit;
            self.range -= split;
            self.normalize();
            true
        } else {
            self.range = split;
            self.normalize();
            false
        }
    }

    /// Shifts until the range has eight bits.
    #[inline(always)]
    fn normalize(&mut self) {
        let (range, shift) = normalized(self.range);
        self.range = range;
        self.value <<= shift;
        self.count -= shift as i32;
    }

    /// The same as `read_bool(128)`, which needs no multiplication and has at most one bit to shift.
    #[inline(always)]
    pub fn read_even(&mut self) -> bool {
        if self.count < 0 {
            (self.pos, self.value, self.count) = Self::refill(self.data, self.pos, self.value, self.count);
        }
        let bigsplit = u64::from((self.range + 1) >> 1) << 56;
        let bit = self.value >= bigsplit;
        self.value -= if bit { bigsplit } else { 0 };
        // Half of the range is below 128, unless it is that of the zero and the range was the largest one.
        let shift = u32::from(bit || self.range != 255);
        self.range = ((self.range + u32::from(!bit)) >> 1) << shift;
        self.value <<= shift;
        self.count -= shift as i32;
        bit
    }

    /// read_literal (9.2.4).
    pub fn read_literal(&mut self, n: u32) -> u32 {
        let mut x = 0;
        for _ in 0..n {
            x = (x << 1) | self.read_even() as u32;
        }
        x
    }

    /// Tree decoding process (9.3.3) with probabilities `probs[node]`.
    pub fn read_tree(&mut self, tree: &[i8], probs: &[u8]) -> u8 {
        self.read_tree_inline(tree, probs)
    }

    /// The same as [`read_tree`](Self::read_tree), for a decoder that is in registers.
    #[inline(always)]
    pub fn read_tree_inline(&mut self, tree: &[i8], probs: &[u8]) -> u8 {
        let mut n = 0i8;
        loop {
            let node = n as usize;
            // Most bits decide whether there are more of them, so there is a branch for each one anyway.
            n = if self.read_branch(probs[node / 2]) {
                tree[node + 1]
            } else {
                tree[node]
            };
            if n <= 0 {
                return (-n) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Straightforward implementation of 9.2.2 for comparison.
    struct SpecDecoder<'a> {
        data: &'a [u8],
        bitpos: usize,
        value: u32,
        range: u32,
        max_bits: i64,
        /// Bits shifted out of `value`.
        consumed: i64,
    }

    impl<'a> SpecDecoder<'a> {
        fn new(data: &'a [u8]) -> Self {
            let mut d = SpecDecoder {
                data,
                bitpos: 0,
                value: 0,
                range: 255,
                max_bits: 8 * data.len() as i64 - 8,
                consumed: 0,
            };
            for _ in 0..8 {
                d.value = (d.value << 1) | d.bit();
            }
            d.read(128);
            d
        }
        fn bit(&mut self) -> u32 {
            let b = self
                .data
                .get(self.bitpos / 8)
                .map(|b| (b >> (7 - self.bitpos % 8)) & 1)
                .unwrap_or(0);
            self.bitpos += 1;
            b as u32
        }
        fn read(&mut self, p: u8) -> bool {
            let split = 1 + (((self.range - 1) * p as u32) >> 8);
            let bit = if self.value < split {
                self.range = split;
                false
            } else {
                self.range -= split;
                self.value -= split;
                true
            };
            while self.range < 128 {
                let nb = if self.max_bits > 0 {
                    self.max_bits -= 1;
                    self.bit()
                } else {
                    0
                };
                self.consumed += 1;
                self.range *= 2;
                self.value = (self.value << 1) + nb;
            }
            bit
        }
    }

    #[test]
    fn matches_spec_model() {
        let mut seed = 0x1234_5678u32;
        let mut rnd = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        for len in [1usize, 2, 3, 7, 8, 9, 15, 16, 17, 100, 1000] {
            let mut data: Vec<u8> = (0..len).map(|_| rnd() as u8).collect();
            data[0] &= 0x7f; // The marker bit.
            let mut a = BoolDecoder::new(&data).expect("valid start");
            let mut b = SpecDecoder::new(&data);
            for i in 0..len * 12 {
                let p = (rnd() % 255 + 1) as u8;
                let bits = match i % 3 {
                    0 => (a.read_bool(p), b.read(p)),
                    1 => (a.read_branch(p), b.read(p)),
                    _ => (a.read_even(), b.read(128)),
                };
                assert_eq!(bits.0, bits.1, "len {len} bit {i}");
                // The window holds 8 bits more than were consumed.
                assert_eq!(a.is_exhausted(), b.consumed > 8 * (len as i64 - 1), "len {len} bit {i}");
            }
            assert_eq!(a.end(), len);
        }
    }

    #[test]
    fn rejects_empty_data_and_marker_bit() {
        assert!(BoolDecoder::new(&[]).is_err());
        assert!(BoolDecoder::new(&[0x80, 0]).is_err());
        assert!(BoolDecoder::new(&[0x7f]).is_ok());
    }

    #[test]
    fn end_excludes_unread_bytes() {
        let data = [0u8; 40];
        let mut d = BoolDecoder::new(&data).expect("valid start");
        assert_eq!(d.end(), 2);
        d.read_literal(20);
        assert!(d.end() < 8, "{}", d.end());
    }
}
