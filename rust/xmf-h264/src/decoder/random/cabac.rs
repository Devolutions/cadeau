use super::bits::Bits;
use super::choices::Choices;
use super::Writer;
use crate::common::cabac::{LEAST_RANGES, NEXT_STATES};
use crate::decoder::cabac::{AllStates, Cabac, BLOCK_CONTEXTS, LAST_8X8, PLANE_CONTEXTS, SIGNIFICANT_8X8};
use crate::decoder::syntax::{BlockKind, Syntax, MAYBE_CODED, PCM_TYPE};
use crate::error::Result;

/// Writes random macroblocks with arithmetic coding.
#[derive(Debug, Clone)]
pub struct CabacWriter {
    pub bits: Bits,
    pub choices: Choices,
    pub states: AllStates,
    pub engine: Engine,
}

/// Arithmetic coder, clause 9.3.4 of the specification.
#[derive(Debug, Clone)]
pub struct Engine {
    low: u32,
    range: u32,
    /// Number of bits that depend on the next one.
    waiting: u32,
    is_first: bool,
}

impl Engine {
    pub const START: Self = Self {
        low: 0,
        range: 510,
        waiting: 0,
        is_first: true,
    };

    fn put(&mut self, bits: &mut Bits, bit: bool) {
        if self.is_first {
            self.is_first = false;
        } else {
            bits.flag(bit);
        }
        for _ in 0..core::mem::take(&mut self.waiting) {
            bits.flag(!bit);
        }
    }

    fn shift(&mut self, bits: &mut Bits) {
        while self.range < 256 {
            self.range <<= 1;
            self.settle(bits, 256);
            self.low <<= 1;
        }
    }

    /// Writes the bit of `low` that is worth `2 * limit`, unless a carry can still change it.
    fn settle(&mut self, bits: &mut Bits, limit: u32) {
        if self.low >= 2 * limit {
            self.low -= 2 * limit;
            self.put(bits, true);
        } else if self.low < limit {
            self.put(bits, false);
        } else {
            self.low -= limit;
            self.waiting += 1;
        }
    }
}

impl CabacWriter {
    fn flag(&mut self, context: usize, bit: bool) {
        let state = &mut self.states[context];
        let index = usize::from(*state);
        let least = u32::from(LEAST_RANGES[index / 2][(self.engine.range >> 6) as usize & 3]);
        self.engine.range -= least;
        let is_likely = (index & 1 != 0) == bit;
        *state = NEXT_STATES[usize::from(is_likely)][index];
        if !is_likely {
            self.engine.low += self.engine.range;
            self.engine.range = least;
        }
        self.engine.shift(&mut self.bits);
    }

    fn even_bit(&mut self, bit: bool) {
        self.engine.low = 2 * self.engine.low + if bit { self.engine.range } else { 0 };
        self.engine.settle(&mut self.bits, 512);
    }

    fn end(&mut self, is_end: bool) {
        self.engine.range -= 2;
        if is_end {
            self.engine.low += self.engine.range;
            self.engine.range = 2;
        }
        self.engine.shift(&mut self.bits);
        if is_end {
            let low = self.engine.low;
            self.engine.put(&mut self.bits, low >> 9 & 1 != 0);
            self.bits.put(low >> 7 & 3 | 1, 2);
        }
    }

    fn exp_golomb(&mut self, mut value: u32, mut order: u32) {
        while value >= 1 << order {
            self.even_bit(true);
            value -= 1 << order;
            order += 1;
        }
        self.even_bit(false);
        for bit in (0..order).rev() {
            self.even_bit(value >> bit & 1 != 0);
        }
    }

    fn intra_type(&mut self, kind: u32, contexts: [usize; 5]) {
        self.end(kind == PCM_TYPE);
        if kind == PCM_TYPE {
            return;
        }
        let (has_luma, chroma, mode) = (kind > 12, (kind - 1) % 12 / 4, (kind - 1) % 4);
        self.flag(contexts[0], has_luma);
        self.flag(contexts[1], chroma != 0);
        if chroma != 0 {
            self.flag(contexts[2], chroma == 2);
        }
        self.flag(contexts[3], mode & 2 != 0);
        self.flag(contexts[4], mode & 1 != 0);
    }

    fn intra_type_in_inter(&mut self, kind: u32, first: usize) {
        self.flag(first, kind != 0);
        if kind != 0 {
            self.intra_type(kind, [first + 1, first + 2, first + 2, first + 3, first + 3]);
        }
    }

    fn difference(&mut self, value: i16, first: usize, sum: u16) {
        let context = usize::from(sum > 2) + usize::from(sum > 32);
        let size = u32::from(value.unsigned_abs());
        self.flag(first + context, size != 0);
        if size == 0 {
            return;
        }
        for i in 1..size.min(9) {
            self.flag(first + 2 + i.min(4) as usize, true);
        }
        if size < 9 {
            self.flag(first + 2 + size.min(4) as usize, false);
        } else {
            self.exp_golomb(size - 9, 3);
        }
        self.even_bit(value < 0);
    }

    /// Writes the bits of a binarization that has a context for each one.
    fn flags(&mut self, flags: &[(usize, u32)]) {
        for &(context, bit) in flags {
            self.flag(context, bit != 0);
        }
    }
}

impl Writer for CabacWriter {
    fn choices(&mut self) -> &mut Choices {
        &mut self.choices
    }

    fn end_macroblock(&mut self, is_last: bool) {
        self.end(is_last);
        if is_last {
            self.bits.align(false); // The last bit is the stop bit.
        }
    }

    fn into_bits(self) -> Bits {
        self.bits
    }
}

impl Syntax for CabacWriter {
    const IS_CABAC: bool = true;

    fn is_skipped(&mut self, is_b: bool, context: impl FnOnce() -> usize) -> bool {
        let is_skipped = self.choices.is_skipped();
        self.flag(if is_b { 24 } else { 11 } + context(), is_skipped);
        is_skipped
    }

    fn has_more(&mut self, _was_skipped: bool) -> bool {
        unreachable!("the writer decides")
    }

    fn i_type(&mut self, context: usize) -> u32 {
        let kind = self.choices.intra_type();
        self.flag(3 + context, kind != 0);
        if kind != 0 {
            self.intra_type(kind, [6, 7, 8, 9, 10]);
        }
        kind
    }

    fn p_type(&mut self) -> u32 {
        // Type 4 is only for CAVLC.
        match self.choices.inter_type(4) {
            Ok(kind) => {
                self.flag(14, false);
                match kind {
                    0 | 3 => self.flags(&[(15, 0), (16, u32::from(kind == 3))]),
                    _ => self.flags(&[(15, 1), (17, u32::from(kind == 1))]),
                }
                kind
            }
            Err(kind) => {
                self.flag(14, true);
                self.intra_type_in_inter(kind, 17);
                5 + kind
            }
        }
    }

    fn b_type(&mut self, context: usize) -> u32 {
        let choice = self.choices.inter_type(23);
        self.flag(27 + context, choice != Ok(0));
        let four_bits = |bits: u32| {
            [
                (31, bits >> 3),
                (32, bits >> 2 & 1),
                (32, bits >> 1 & 1),
                (32, bits & 1),
            ]
        };
        match choice {
            Ok(0) => {}
            Ok(kind @ 1..=2) => self.flags(&[(30, 0), (32, kind - 1)]),
            _ => self.flag(30, true),
        }
        match choice {
            Ok(kind) => {
                match kind {
                    0..=2 => {}
                    3..=10 => self.flags(&four_bits(kind - 3)),
                    11 => self.flags(&four_bits(14)),
                    22 => self.flags(&four_bits(15)),
                    _ => {
                        self.flags(&four_bits((kind + 4) / 2));
                        self.flag(32, kind % 2 != 0);
                    }
                }
                kind
            }
            Err(kind) => {
                self.flags(&four_bits(13));
                self.intra_type_in_inter(kind, 32);
                23 + kind
            }
        }
    }

    fn p_sub_type(&mut self) -> u32 {
        let kind = self.choices.random.below(4);
        match kind {
            0 => self.flags(&[(21, 1)]),
            1 => self.flags(&[(21, 0), (22, 0)]),
            _ => self.flags(&[(21, 0), (22, 1), (23, 3 - kind)]),
        }
        kind
    }

    fn b_sub_type(&mut self) -> u32 {
        let kind = self.choices.random.below(13);
        match kind {
            0 => self.flags(&[(36, 0)]),
            1..=2 => self.flags(&[(36, 1), (37, 0), (39, kind - 1)]),
            3..=6 => self.flags(&[(36, 1), (37, 1), (38, 0), (39, (kind - 3) / 2), (39, (kind - 3) % 2)]),
            7..=10 => {
                self.flags(&[(36, 1), (37, 1), (38, 1), (39, 0)]);
                self.flags(&[(39, (kind - 7) / 2), (39, (kind - 7) % 2)]);
            }
            _ => self.flags(&[(36, 1), (37, 1), (38, 1), (39, 1), (39, kind - 11)]),
        }
        kind
    }

    fn has_transform_8x8(&mut self, context: usize) -> bool {
        let value = self.choices.random.chance(50);
        self.flag(399 + context, value);
        value
    }

    fn intra_mode(&mut self) -> Option<u8> {
        let mode = self.choices.intra_mode();
        self.flag(68, mode.is_none());
        if let Some(mode) = mode {
            let mode = u32::from(mode);
            self.flags(&[(69, mode & 1), (69, mode >> 1 & 1), (69, mode >> 2)]);
        }
        mode
    }

    fn chroma_mode(&mut self, context: usize) -> u32 {
        let mode = self.choices.random.below(4);
        self.flag(64 + context, mode > 0);
        for i in 1..mode.saturating_add(1).min(3) {
            self.flag(67, mode > i);
        }
        mode
    }

    fn coded_block_pattern(&mut self, _is_intra: bool, [left, above]: [u8; 2], has_chroma: bool) -> u32 {
        let pattern = self.choices.pattern(has_chroma);
        let has = |pattern: u32, block: usize| pattern >> block & 1 != 0;
        let near = [left, above].map(u32::from);
        for block in 0..4 {
            let before = if block % 2 == 1 {
                has(pattern, block - 1)
            } else {
                has(near[0], block + 1)
            };
            let over = if block >= 2 {
                has(pattern, block - 2)
            } else {
                has(near[1], block + 2)
            };
            self.flag(73 + usize::from(!before) + 2 * usize::from(!over), has(pattern, block));
        }
        if !has_chroma {
            return pattern;
        }
        let chroma = pattern >> 4;
        let context = |min: u32| usize::from(near[0] >> 4 >= min) + 2 * usize::from(near[1] >> 4 >= min);
        self.flag(77 + context(1), chroma != 0);
        if chroma != 0 {
            self.flag(81 + context(2), chroma == 2);
        }
        pattern
    }

    fn qp_difference(&mut self, context: usize) -> i32 {
        let difference = self.choices.qp_difference();
        let code = if difference > 0 {
            2 * difference - 1
        } else {
            -2 * difference
        };
        self.flag(60 + context, code != 0);
        for i in 1..=code {
            self.flag(if i == 1 { 62 } else { 63 }, i < code);
        }
        difference
    }

    fn reference(&mut self, context: usize, count: u32) -> u32 {
        let reference = self.choices.random.below(count);
        for i in 0..=reference {
            let context = match i {
                0 => context,
                1 => 4,
                _ => 5,
            };
            self.flag(54 + context, i < reference);
        }
        reference
    }

    fn vector_difference(&mut self, sums: [u16; 2]) -> [i16; 2] {
        let difference = self.choices.vector_difference();
        self.difference(difference[0], 40, sums[0]);
        self.difference(difference[1], 47, sums[1]);
        difference
    }

    fn block_context(counts: [u8; 2], is_intra: bool) -> usize {
        <Cabac<'_> as Syntax>::block_context(counts, is_intra)
    }

    fn block(
        &mut self,
        kind: BlockKind,
        plane: usize,
        context: usize,
        len: usize,
        mut place: impl FnMut(usize, i32),
    ) -> Result<u8> {
        let has_bit = kind != BlockKind::Luma8x8 || context >= MAYBE_CODED;
        let coefficients = self.choices.coefficients(kind, plane, len, has_bit);
        let contexts = &BLOCK_CONTEXTS[kind as usize];
        let shift = PLANE_CONTEXTS[plane];
        if has_bit {
            let context = shift + contexts.is_coded + context % MAYBE_CODED;
            self.flag(context, !coefficients.is_empty());
        }
        let Some(&(last, _)) = coefficients.last() else {
            return Ok(0);
        };
        for position in 0..=last.min(len - 2) {
            let is_8x8 = kind == BlockKind::Luma8x8;
            let (first, second) = if is_8x8 {
                (SIGNIFICANT_8X8[position].into(), LAST_8X8[position].into())
            } else if kind == BlockKind::ChromaDc && len == 8 {
                [(0, 0), (0, 0), (1, 1), (1, 1), (2, 2), (2, 2), (2, 2)][position]
            } else {
                (position, position)
            };
            let is_significant = coefficients.iter().any(|&(other, _)| other == position);
            self.flag(shift + contexts.significant + first, is_significant);
            if is_significant {
                self.flag(shift + contexts.last + second, position == last);
            }
        }
        let (mut ones, mut larger) = (0, 0);
        for &(position, level) in coefficients.iter().rev() {
            let context = if larger != 0 { 0 } else { (1 + ones).min(4) };
            let size = level.unsigned_abs();
            self.flag(shift + contexts.level + context, size > 1);
            if size > 1 {
                let max = if kind == BlockKind::ChromaDc { 3 } else { 4 };
                let context = shift + contexts.level + 5 + larger.min(max);
                for _ in 2..size.min(15) {
                    self.flag(context, true);
                }
                if size < 15 {
                    self.flag(context, false);
                } else {
                    self.exp_golomb(size - 15, 0);
                }
                larger += 1;
            } else {
                ones += 1;
            }
            self.even_bit(level < 0);
            place(position, level);
        }
        Ok(coefficients.len() as u8)
    }

    fn samples(&mut self, depths: [u8; 2], out: &mut [u16]) -> Result<()> {
        self.bits.align(false);
        for (i, sample) in out.iter_mut().enumerate() {
            let depth = u32::from(depths[usize::from(i >= 256)]);
            *sample = self.choices.random.below(1 << depth) as u16;
            self.bits.put((*sample).into(), depth);
        }
        self.engine = Engine::START;
        Ok(())
    }

    fn check(&self) -> Result<()> {
        Ok(())
    }
}
