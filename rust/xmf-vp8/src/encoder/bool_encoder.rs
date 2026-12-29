//! Arithmetic encoder of the format, and the cost of what it writes.

use crate::encoder::error::EncodeError;

/// Writes bits with their probabilities at the end of a buffer.
pub(crate) struct BoolEncoder<'a> {
    buffer: &'a mut Vec<u8>,
    /// Bits that are not in the buffer yet: `pending + 8` bits, and the carry above them.
    low: u64,
    range: u32,
    pending: u32,
    /// Whether bytes are missing in the buffer, because there was not enough memory.
    is_incomplete: bool,
}

/// A bit and its probability, as the factor of the range of the encoder in 1/65536. It is odd when the bit is `true`.
///
/// The ranges are one less than their values. For a range `r` and a probability `p`, the next range is `r * p / 256` for
/// `false`, and `r - r * p / 256 - 1` for `true`. This is also `(r * (256 - p) - 1) / 256`, and `r` is too small for a
/// difference when the subtraction is done before the product.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct CodedBit(u16);

impl CodedBit {
    #[inline]
    pub(crate) fn new(bit: bool, prob: u8) -> Self {
        let prob = u16::from(prob);
        Self(if bit { ((255 - prob) << 8) + 255 } else { prob << 8 })
    }

    /// A bit that is as often `true` as `false`.
    #[inline]
    pub(crate) fn even(bit: bool) -> Self {
        Self((128 << 8) - u16::from(bit))
    }

    /// Changes a bit from [`even(false)`](Self::even) to `even(bit)`, or keeps any bit if `bit` is `false`.
    #[inline]
    pub(crate) fn set_even(&mut self, bit: bool) {
        self.0 -= u16::from(bit);
    }
}

/// By range, how to bring it back between 128 and 255: the new range and the shift. The ranges are one less.
static NORMALIZED_RANGES: [(u8, u8); 256] = {
    let mut table = [(0, 0); 256];
    let mut range = 1;
    while range < 256 {
        let shift = (range as u8).leading_zeros();
        table[range - 1] = (((range << shift) - 1) as u8, shift as u8);
        range += 1;
    }
    table
};

impl<'a> BoolEncoder<'a> {
    pub(crate) fn new(buffer: &'a mut Vec<u8>) -> Self {
        Self {
            buffer,
            low: 0,
            range: 255,
            pending: 0,
            is_incomplete: false,
        }
    }

    /// Writes a bit. `prob` is the probability of `false`, in 1/256.
    #[inline]
    pub(crate) fn write(&mut self, bit: bool, prob: u8) {
        self.write_all([CodedBit::new(bit, prob)]);
    }

    /// Writes bits that are hard to predict, and does not depend on the prediction of branches.
    pub(crate) fn write_bits(&mut self, bits: &[CodedBit]) {
        self.write_all(bits.iter().copied());
    }

    #[inline]
    fn write_all(&mut self, bits: impl IntoIterator<Item = CodedBit>) {
        // The compiler keeps local variables in registers.
        let (mut low, mut range, mut pending) = (self.low, self.range - 1, self.pending);
        for CodedBit(factor) in bits {
            // Each range waits for the one before, so this has as few operations as possible.
            let new_range = (range * u32::from(factor)) >> 16;
            let mask = u32::from(factor & 1).wrapping_neg();
            low += u64::from((range - new_range) & mask);
            let (new_range, shift) = NORMALIZED_RANGES[usize::from(new_range as u8)];
            range = u32::from(new_range);
            low <<= shift;
            pending += u32::from(shift);
            // At least 16 bits have to stay, because the end of the data would be longer without them.
            if pending >= 48 {
                (self.low, self.pending) = (low, pending);
                self.flush::<4>();
                (low, pending) = (self.low, self.pending);
            }
        }
        (self.low, self.range, self.pending) = (low, range + 1, pending);
    }

    /// Moves the first `BYTES` bytes to the buffer.
    fn flush<const BYTES: usize>(&mut self) {
        let bits = 8 * BYTES as u32;
        let remaining_bits = self.pending + 8 - bits;
        let first_bits = self.low >> remaining_bits;
        if first_bits >> bits != 0 {
            self.propagate_carry();
        }
        if self.buffer.try_reserve(BYTES).is_ok() {
            self.buffer.extend_from_slice(&first_bits.to_be_bytes()[8 - BYTES..]);
        } else {
            self.is_incomplete = true;
        }
        self.low &= (1 << remaining_bits) - 1;
        self.pending -= bits;
    }

    #[cold]
    fn propagate_carry(&mut self) {
        // There is always a byte that can take the carry, because the coded value is less than 1.
        for byte in self.buffer.iter_mut().rev() {
            *byte = byte.wrapping_add(1);
            if *byte != 0 {
                break;
            }
        }
    }

    pub(crate) fn write_flag(&mut self, bit: bool) {
        self.write(bit, 128);
    }

    /// Writes the lowest `bits` bits of a value, from the most significant one.
    pub(crate) fn write_literal(&mut self, value: u32, bits: u32) {
        for bit in (0..bits).rev() {
            self.write_flag(value >> bit & 1 == 1);
        }
    }

    /// Writes the magnitude of a value in `bits` bits, then its sign.
    pub(crate) fn write_signed(&mut self, value: i32, bits: u32) {
        self.write_literal(value.unsigned_abs(), bits);
        self.write_flag(value < 0);
    }

    /// Writes a flag, then the value if it is not zero.
    pub(crate) fn write_optional_signed(&mut self, value: i32, bits: u32) {
        self.write_flag(value != 0);
        if value != 0 {
            self.write_signed(value, bits);
        }
    }

    /// Writes a symbol of a tree.
    pub(crate) fn write_symbol(&mut self, path: Path, probs: &[u8]) {
        for &(node, bit) in path {
            self.write(bit, probs[usize::from(node)]);
        }
    }

    /// Writes the last bits.
    ///
    /// Returns an error if there was not enough memory for all bytes.
    pub(crate) fn finish(mut self) -> Result<(), EncodeError> {
        for _ in 0..32 {
            self.write_flag(false);
        }
        while self.pending >= 24 {
            self.flush::<1>();
        }
        if self.is_incomplete {
            return Err(EncodeError::OutOfMemory);
        }
        Ok(())
    }
}

/// How to write a symbol: the nodes of a tree, and the bit to write at each one.
pub(crate) type Path = &'static [(u8, bool)];

/// Cost of `false`, in 1/256 of a bit, by probability.
static COSTS: [u16; 256] = [
    2047, 2047, 1791, 1641, 1535, 1452, 1385, 1328, 1279, 1235, 1196, 1161, 1129, 1099, 1072, 1046, 1023, 1000, 979,
    959, 940, 922, 905, 889, 873, 858, 843, 829, 816, 803, 790, 778, 767, 755, 744, 733, 723, 713, 703, 693, 684, 675,
    666, 657, 649, 641, 633, 625, 617, 609, 602, 594, 587, 580, 573, 567, 560, 553, 547, 541, 534, 528, 522, 516, 511,
    505, 499, 494, 488, 483, 477, 472, 467, 462, 457, 452, 447, 442, 437, 433, 428, 424, 419, 415, 410, 406, 401, 397,
    393, 389, 385, 381, 377, 373, 369, 365, 361, 357, 353, 349, 346, 342, 338, 335, 331, 328, 324, 321, 317, 314, 311,
    307, 304, 301, 297, 294, 291, 288, 285, 281, 278, 275, 272, 269, 266, 263, 260, 257, 255, 252, 249, 246, 243, 240,
    238, 235, 232, 229, 227, 224, 221, 219, 216, 214, 211, 208, 206, 203, 201, 198, 196, 194, 191, 189, 186, 184, 181,
    179, 177, 174, 172, 170, 168, 165, 163, 161, 159, 156, 154, 152, 150, 148, 145, 143, 141, 139, 137, 135, 133, 131,
    129, 127, 125, 123, 121, 119, 117, 115, 113, 111, 109, 107, 105, 103, 101, 99, 97, 95, 93, 92, 90, 88, 86, 84, 82,
    81, 79, 77, 75, 73, 72, 70, 68, 66, 65, 63, 61, 60, 58, 56, 55, 53, 51, 50, 48, 46, 45, 43, 41, 40, 38, 37, 35, 33,
    32, 30, 29, 27, 25, 24, 22, 21, 19, 18, 16, 15, 13, 12, 10, 9, 7, 6, 4, 3, 1, 1,
];

/// Cost of a bit, in 1/256 of a bit.
#[inline]
pub(crate) fn cost(bit: bool, prob: u8) -> i32 {
    i32::from(COSTS[usize::from(if bit { 255 - prob } else { prob })])
}

/// Cost of a symbol of a tree.
pub(crate) fn symbol_cost(path: Path, probs: &[u8]) -> i32 {
    path.iter()
        .map(|&(node, bit)| cost(bit, probs[usize::from(node)]))
        .sum()
}

/// How many times each bit was written with a probability.
pub(crate) type BranchCounts = [u32; 2];

/// Cost of all bits written with a probability, in bits.
pub(crate) fn branch_cost(counts: BranchCounts, prob: u8) -> i32 {
    let total = |count: u32, bit| u64::from(count) * u64::from(cost(bit, prob) as u32);
    ((total(counts[0], false) + total(counts[1], true)) >> 8) as i32
}

/// Counts the bits that the symbols write at each node of a tree.
pub(crate) fn count_branches<const NODES: usize>(paths: &[Path], counts: &[u32]) -> [BranchCounts; NODES] {
    let mut branches = [[0; 2]; NODES];
    for (path, &count) in paths.iter().zip(counts) {
        for &(node, bit) in *path {
            branches[usize::from(node)][usize::from(bit)] += count;
        }
    }
    branches
}

/// Best probability for these bits.
pub(crate) fn best_prob([zeros, ones]: BranchCounts) -> u8 {
    let total = zeros + ones;
    if total == 0 {
        return 128;
    }
    let prob = (u64::from(zeros) * 256 + u64::from(total >> 1)) as u32 / total;
    prob.clamp(1, 255) as u8
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decoder::bool_decoder::BoolDecoder;

    #[test]
    fn decoder_reads_what_was_written() {
        // A long run of likely then unlikely bits gives carries over several bytes.
        let bits = |i: u32| (i.wrapping_mul(2_654_435_769) >> 13 & 7 == 0, (i * 7 % 255 + 1) as u8);
        let mut data = vec![0xff];
        let mut encoder = BoolEncoder::new(&mut data);
        for (bit, prob) in (0..20_000).map(bits) {
            encoder.write(bit, prob);
        }
        encoder.write_literal(0x5a5, 11);
        let coded: Vec<_> = (0..20_000)
            .map(bits)
            .map(|(bit, prob)| CodedBit::new(bit, prob))
            .collect();
        encoder.write_bits(&coded);
        assert_eq!(encoder.finish(), Ok(()));

        assert_eq!(data[0], 0xff);
        let mut decoder = BoolDecoder::new(&data[1..]);
        for (bit, prob) in (0..20_000).map(bits) {
            assert_eq!(decoder.read(prob), bit);
        }
        assert_eq!(
            (0..11).fold(0, |value, _| value << 1 | u32::from(decoder.read_flag())),
            0x5a5
        );
        for (bit, prob) in (0..20_000).map(bits) {
            assert_eq!(decoder.read(prob), bit);
        }
    }
}
