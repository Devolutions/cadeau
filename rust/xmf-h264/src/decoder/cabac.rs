use super::bits::BitReader;
use super::syntax::{read_samples, BlockKind, Syntax, MAYBE_CODED, NO_BLOCK, PCM_TYPE};
use crate::common::cabac::{initial_states, LEAST_RANGES, NEXT_STATES};
use crate::error::{corrupt, Result};

/// Arithmetic decoder.
#[derive(Debug)]
struct Engine<'a> {
    /// The data, then zeros.
    bytes: &'a [u8],
    /// Number of bytes that are in `value`.
    at: usize,
    /// The offset, then `spare` bits that follow it in the data.
    value: u64,
    spare: i32,
    range: u32,
}

impl<'a> Engine<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        let mut engine = Self {
            bytes,
            at: 0,
            value: 0,
            spare: -9,
            range: 510,
        };
        engine.refill();
        engine
    }

    /// Adds 4 bytes to `value`, which must have at most 32 bits.
    #[inline(always)]
    fn refill(&mut self) {
        let next = match self.bytes.get(self.at..self.at + 4) {
            Some(bytes) => u32::from_be_bytes(bytes.try_into().expect("the slice has this length")),
            None => 0,
        };
        self.value = (self.value << 32) | u64::from(next);
        self.at += 4;
        self.spare += 32;
    }

    /// Makes `count` bits of `spare` part of the offset.
    #[inline(always)]
    fn consume(&mut self, count: i32) {
        self.spare -= count;
        if self.spare < 0 {
            self.refill();
        }
    }

    #[inline(always)]
    fn bit(&mut self, state: &mut u8) -> u32 {
        let index = usize::from(*state & 127);
        let least = u32::from(LEAST_RANGES[index / 2][(self.range >> 6) as usize & 3]);
        let most = self.range - least;
        let limit = u64::from(most) << self.spare;
        if self.value < limit {
            *state = NEXT_STATES[1][index];
            let shift = i32::from(most < 256);
            self.range = most << shift;
            self.consume(shift);
            index as u32 & 1
        } else {
            self.value -= limit;
            *state = NEXT_STATES[0][index];
            let shift = least.leading_zeros() as i32 - 23;
            self.range = least << shift;
            self.consume(shift);
            !index as u32 & 1
        }
    }

    /// A bit that is as often 0 as 1.
    #[inline(always)]
    fn even_bit(&mut self) -> u32 {
        self.consume(1);
        let limit = u64::from(self.range) << self.spare;
        if self.value < limit {
            0
        } else {
            self.value -= limit;
            1
        }
    }

    /// The bit that ends a slice or comes before samples.
    #[inline(always)]
    fn is_end(&mut self) -> bool {
        self.range -= 2;
        if self.value >= u64::from(self.range) << self.spare {
            return true;
        }
        if self.range < 256 {
            self.range <<= 1;
            self.consume(1);
        }
        false
    }

    /// Position of the first bit that is not read, after [`is_end`](Self::is_end).
    fn position(&self) -> usize {
        // It is at least 9.
        self.at * 8 - self.spare as usize
    }

    /// Reads an Exp-Golomb code of order `order`. Returns `None` if it is too long.
    fn exp_golomb(&mut self, mut order: u32) -> Option<u32> {
        let mut value = 0;
        while self.even_bit() != 0 {
            value += 1 << order;
            order += 1;
            if order > 20 {
                return None;
            }
        }
        for bit in (0..order).rev() {
            value += self.even_bit() << bit;
        }
        Some(value)
    }
}

/// Reads slices with arithmetic coding.
#[derive(Debug)]
pub struct Cabac<'a> {
    engine: Engine<'a>,
    states: AllStates,
    /// Length of the data, in bits.
    end: usize,
    /// Whether there was a value that no valid stream has.
    is_invalid: bool,
}

/// Distance from the contexts of the luma blocks to those of each plane in 4:4:4.
///
/// Every plane then has its own contexts, which start with the same states. The specification has them in another order,
/// between 460 and 1023.
pub(super) const PLANE_CONTEXTS: [usize; 3] = [0, 384, 384 + LUMA_CONTEXTS.end - LUMA_CONTEXTS.start];

/// Where the contexts of the luma blocks are.
const LUMA_CONTEXTS: core::ops::Range<usize> = 85..436;

/// The contexts that tell if a luma block of 8x8 is coded, which only 4:4:4 has. They take the place of those of the DC
/// coefficients of the chroma, which it does not have.
const IS_CODED_8X8: usize = 97;

/// The states of all the contexts, for the three planes of 4:4:4.
pub(super) type AllStates = [u8; 436 + PLANE_CONTEXTS[2]];

/// The states at the start of a slice. See [`initial_states`].
pub(super) fn all_initial_states(model: usize, qp: i32, is_444: bool) -> AllStates {
    let states = initial_states(model, qp);
    let mut all = [0; 436 + PLANE_CONTEXTS[2]];
    all[..states.len()].copy_from_slice(&states);
    if is_444 {
        let blocks_4x4 = BLOCK_CONTEXTS[BlockKind::Luma4x4 as usize].is_coded;
        all.copy_within(blocks_4x4..blocks_4x4 + 4, IS_CODED_8X8);
        for distance in [PLANE_CONTEXTS[1], PLANE_CONTEXTS[2]] {
            all.copy_within(LUMA_CONTEXTS, LUMA_CONTEXTS.start + distance);
        }
    }
    all
}

/// First context of each kind of bit, by kind of block.
pub(super) struct BlockContexts {
    pub is_coded: usize,
    pub significant: usize,
    pub last: usize,
    pub level: usize,
}

pub(super) const BLOCK_CONTEXTS: [BlockContexts; 6] = [
    block_contexts(85, 105, 166, 227),
    block_contexts(89, 120, 181, 237),
    block_contexts(93, 134, 195, 247),
    block_contexts(97, 149, 210, 257),
    block_contexts(101, 152, 213, 266),
    block_contexts(IS_CODED_8X8, 402, 417, 426),
];

const fn block_contexts(is_coded: usize, significant: usize, last: usize, level: usize) -> BlockContexts {
    BlockContexts {
        is_coded,
        significant,
        last,
        level,
    }
}

/// Contexts of the positions of an 8x8 block, for significant coefficients.
#[rustfmt::skip]
pub(super) static SIGNIFICANT_8X8: [u8; 64] = [
    0, 1, 2, 3, 4, 5, 5, 4, 4, 3, 3, 4, 4, 4, 5, 5,
    4, 4, 4, 4, 3, 3, 6, 7, 7, 7, 8, 9, 10, 9, 8, 7,
    7, 6, 11, 12, 13, 11, 6, 7, 8, 9, 14, 10, 9, 8, 6, 11,
    12, 13, 11, 6, 9, 14, 10, 9, 11, 12, 13, 11, 14, 10, 12, 14,
];

/// The same for the last coefficient.
#[rustfmt::skip]
pub(super) static LAST_8X8: [u8; 64] = [
    0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
    2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2,
    3, 3, 3, 3, 3, 3, 3, 3, 4, 4, 4, 4, 4, 4, 4, 4,
    5, 5, 5, 5, 6, 6, 6, 6, 7, 7, 7, 7, 8, 8, 8, 8,
];

impl<'a> Cabac<'a> {
    /// The reader is at the start of the slice data.
    pub fn new(mut reader: BitReader<'a>, model: usize, qp: i32, is_444: bool) -> Self {
        let bytes = reader.aligned_bytes();
        Self {
            engine: Engine::new(bytes),
            states: all_initial_states(model, qp, is_444),
            end: reader.bytes_left() * 8,
            is_invalid: false,
        }
    }

    #[inline(always)]
    fn bit(&mut self, context: usize) -> u32 {
        self.engine.bit(&mut self.states[context])
    }

    #[inline(always)]
    fn flag(&mut self, context: usize) -> bool {
        self.bit(context) != 0
    }

    /// The type of an intra macroblock after its first bit. `contexts` are those of the other bits.
    fn intra_type(&mut self, contexts: [usize; 5]) -> u32 {
        if self.engine.is_end() {
            return PCM_TYPE;
        }
        let mut kind = 1 + 12 * self.bit(contexts[0]);
        if self.flag(contexts[1]) {
            kind += 4 + 4 * self.bit(contexts[2]);
        }
        kind += 2 * self.bit(contexts[3]);
        kind + self.bit(contexts[4])
    }

    /// The type of an intra macroblock in P and B slices.
    fn intra_type_in_inter(&mut self, first: usize) -> u32 {
        if self.flag(first) {
            self.intra_type([first + 1, first + 2, first + 2, first + 3, first + 3])
        } else {
            0
        }
    }

    /// One coordinate of a vector difference.
    #[inline]
    fn difference(&mut self, first: usize, sum: u16) -> i16 {
        const MAX_PREFIX: u32 = 9;
        let context = match sum {
            0..=2 => 0,
            3..=32 => 1,
            _ => 2,
        };
        if !self.flag(first + context) {
            return 0;
        }
        let mut size = 1;
        while size < MAX_PREFIX && self.flag(first + 2 + size.min(4) as usize) {
            size += 1;
        }
        if size == MAX_PREFIX {
            match self.engine.exp_golomb(3) {
                Some(rest) => size += rest,
                None => self.is_invalid = true,
            }
        }
        if self.engine.even_bit() != 0 {
            (size as i16).wrapping_neg()
        } else {
            size as i16
        }
    }
}

impl Syntax for Cabac<'_> {
    const IS_CABAC: bool = true;

    #[inline]
    fn is_skipped(&mut self, is_b: bool, context: impl FnOnce() -> usize) -> bool {
        self.flag(if is_b { 24 } else { 11 } + context())
    }

    #[inline]
    fn has_more(&mut self, _was_skipped: bool) -> bool {
        !self.engine.is_end()
    }

    fn i_type(&mut self, context: usize) -> u32 {
        if self.flag(3 + context) {
            self.intra_type([6, 7, 8, 9, 10])
        } else {
            0
        }
    }

    fn p_type(&mut self) -> u32 {
        if self.flag(14) {
            5 + self.intra_type_in_inter(17)
        } else if self.flag(15) {
            2 - self.bit(17)
        } else {
            3 * self.bit(16)
        }
    }

    fn b_type(&mut self, context: usize) -> u32 {
        if !self.flag(27 + context) {
            return 0;
        }
        if !self.flag(27 + 3) {
            return 1 + self.bit(27 + 5);
        }
        let mut bits = self.bit(27 + 4);
        for _ in 0..3 {
            bits = 2 * bits + self.bit(27 + 5);
        }
        match bits {
            0..=7 => bits + 3,
            13 => 23 + self.intra_type_in_inter(32),
            14 => 11,
            15 => 22,
            _ => 2 * bits + self.bit(27 + 5) - 4,
        }
    }

    fn p_sub_type(&mut self) -> u32 {
        if self.flag(21) {
            0
        } else if !self.flag(22) {
            1
        } else {
            3 - self.bit(23)
        }
    }

    fn b_sub_type(&mut self) -> u32 {
        if !self.flag(36) {
            return 0;
        }
        if !self.flag(37) {
            return 1 + self.bit(39);
        }
        let mut kind = 3;
        if self.flag(38) {
            if self.flag(39) {
                return 11 + self.bit(39);
            }
            kind += 4;
        }
        kind += 2 * self.bit(39);
        kind + self.bit(39)
    }

    fn has_transform_8x8(&mut self, context: usize) -> bool {
        self.flag(399 + context)
    }

    #[inline]
    fn intra_mode(&mut self) -> Option<u8> {
        if self.flag(68) {
            return None;
        }
        Some((self.bit(69) + 2 * self.bit(69) + 4 * self.bit(69)) as u8)
    }

    fn chroma_mode(&mut self, context: usize) -> u32 {
        if !self.flag(64 + context) {
            return 0;
        }
        let mut mode = 1;
        while mode < 3 && self.flag(64 + 3) {
            mode += 1;
        }
        mode
    }

    fn coded_block_pattern(&mut self, _is_intra: bool, [left, above]: [u8; 2], has_chroma: bool) -> u32 {
        let mut pattern = 0;
        for block in 0..4 {
            // The bits of the blocks on the left and above.
            let before = if block % 2 == 1 {
                pattern >> (block - 1)
            } else {
                u32::from(left) >> (block + 1)
            };
            let over = if block >= 2 {
                pattern >> (block - 2)
            } else {
                u32::from(above) >> (block + 2)
            };
            let context = (!before & 1) + 2 * (!over & 1);
            pattern |= self.bit(73 + context as usize) << block;
        }
        let context = |test: fn(u8) -> bool| usize::from(test(left)) + 2 * usize::from(test(above));
        if has_chroma && self.flag(77 + context(|pattern| pattern >> 4 != 0)) {
            pattern += 16 + 16 * self.bit(81 + context(|pattern| pattern >> 4 == 2));
        }
        pattern
    }

    fn qp_difference(&mut self, context: usize) -> i32 {
        /// More than what any valid stream has.
        const MAX_CODE: i32 = 127;
        if !self.flag(60 + context) {
            return 0;
        }
        let mut code = 1;
        let mut context = 62;
        while self.flag(context) {
            context = 63;
            code += 1;
            if code > MAX_CODE {
                self.is_invalid = true;
                break;
            }
        }
        if code % 2 == 0 {
            -(code / 2)
        } else {
            (code + 1) / 2
        }
    }

    #[inline]
    fn reference(&mut self, context: usize, count: u32) -> u32 {
        let mut index = 0;
        let mut context = 54 + context;
        while index < count && self.flag(context) {
            index += 1;
            context = if index == 1 { 58 } else { 59 };
        }
        index
    }

    #[inline]
    fn vector_difference(&mut self, sums: [u16; 2]) -> [i16; 2] {
        [self.difference(40, sums[0]), self.difference(47, sums[1])]
    }

    #[inline(always)]
    fn block_context(counts: [u8; 2], is_intra: bool) -> usize {
        let is_coded = |count| {
            usize::from(match count {
                NO_BLOCK => is_intra,
                _ => count != 0,
            })
        };
        is_coded(counts[0]) + 2 * is_coded(counts[1])
    }

    #[inline]
    fn block(
        &mut self,
        kind: BlockKind,
        plane: usize,
        context: usize,
        len: usize,
        mut place: impl FnMut(usize, i32),
    ) -> Result<u8> {
        /// Levels above this are followed by a code with even bits.
        const MAX_PREFIX: i32 = 14;
        let contexts = &BLOCK_CONTEXTS[kind as usize];
        let shift = PLANE_CONTEXTS[plane];
        // Only 4:4:4 has this bit for blocks of 8x8.
        let has_bit = kind != BlockKind::Luma8x8 || context & MAYBE_CODED != 0;
        if has_bit && !self.flag(shift + contexts.is_coded + context % MAYBE_CODED) {
            return Ok(0);
        }
        // The positions of the coefficients.
        let mut positions = [0u8; 64];
        let mut count = 0;
        let last = len - 1;
        let mut position = 0;
        loop {
            if position == last {
                positions[count] = last as u8;
                count += 1;
                break;
            }
            let [significant, last] = match kind {
                BlockKind::Luma8x8 => [&SIGNIFICANT_8X8, &LAST_8X8].map(|contexts| contexts[position & 63].into()),
                // The DC coefficients of the chroma in 4:2:2.
                BlockKind::ChromaDc if len == 8 => [(position / 2).min(2); 2],
                _ => [position; 2],
            };
            if self.flag(shift + contexts.significant + significant) {
                positions[count & 63] = position as u8;
                count += 1;
                if self.flag(shift + contexts.last + last) {
                    break;
                }
            }
            position += 1;
        }
        // The levels, from the last one.
        let (mut ones, mut larger) = (0, 0);
        let max_larger = if kind == BlockKind::ChromaDc { 3 } else { 4 };
        for &position in positions[..count].iter().rev() {
            let context = if larger != 0 { 0 } else { (1 + ones).min(4) };
            let mut size = 1;
            if self.flag(shift + contexts.level + context) {
                let context = shift + contexts.level + 5 + larger.min(max_larger);
                size = 2;
                while size <= MAX_PREFIX && self.flag(context) {
                    size += 1;
                }
                if size > MAX_PREFIX {
                    match self.engine.exp_golomb(0) {
                        Some(rest) => size += rest as i32,
                        None => return Err(corrupt("invalid coefficient")),
                    }
                }
                larger += 1;
            } else {
                ones += 1;
            }
            let is_negative = self.engine.even_bit() != 0;
            place(usize::from(position), if is_negative { -size } else { size });
        }
        Ok(count as u8)
    }

    fn samples(&mut self, depths: [u8; 2], out: &mut [u16]) -> Result<()> {
        let start = self.engine.position().div_ceil(8);
        let bytes = self.engine.bytes.get(start..).unwrap_or(&[]);
        let len = read_samples(bytes, depths, out)?;
        self.engine = Engine::new(&bytes[len..]);
        self.end = self.end.saturating_sub((start + len) * 8);
        Ok(())
    }

    #[inline(always)]
    fn check(&self) -> Result<()> {
        if self.is_invalid {
            return Err(corrupt("invalid value"));
        }
        // The decoder reads 9 bits at first, and those of a valid stream end with the stop bit.
        if self.engine.position() > self.end {
            return Err(corrupt("truncated NAL unit"));
        }
        Ok(())
    }
}
