//! Writing of the macroblocks with the arithmetic coder (CABAC).

use super::cavlc::Prediction;
use super::macroblock::{Cache, Macroblock, MbKind, Mv, ABOVE, LEFT, POSITIONS};
use super::quantize::{nonzero_mask, Block};
use super::residual::Levels;
use crate::common::cabac::{initial_states, States, LEAST_RANGES, NEXT_STATES};
use crate::common::tables::BLOCK_TO_RASTER;

/// Number of bits of the low end of the interval before the first byte is complete.
const FIRST_LOW_BITS: u32 = 9;
/// Low bits that stay when complete bytes are written.
const KEPT_LOW_BITS: u32 = 15;

// First contexts of the syntax elements.
const SKIP: usize = 11;
const INTER_KIND: usize = 14;
const SUB_KIND: usize = 21;
const DIFFERENCE_X: usize = 40;
const DIFFERENCE_Y: usize = 47;
const DELTA_QP: usize = 60;
const CHROMA_MODE: usize = 64;
const SAME_MODE: usize = 68;
const MODE: usize = 69;
const CODED_LUMA: usize = 73;
const CODED_CHROMA: usize = 77;
const CODED_BLOCK: usize = 85;
const SIGNIFICANT: usize = 105;
const LAST: usize = 166;
const LEVEL: usize = 227;

/// Kinds of blocks, with their own contexts.
#[derive(Debug, Clone, Copy)]
struct BlockKind {
    coded: usize,
    significant: usize,
    level: usize,
    /// Index of the last coefficient.
    last: usize,
    /// Largest number of levels above one that are counted.
    max_large: usize,
}

const fn block_kind(coded: usize, significant: usize, level: usize, last: usize, max_large: usize) -> BlockKind {
    BlockKind {
        coded: CODED_BLOCK + coded,
        significant,
        level: LEVEL + level,
        last,
        max_large,
    }
}

const LUMA_DC: BlockKind = block_kind(0, 0, 0, 15, 5);
const LUMA_AC: BlockKind = block_kind(4, 15, 10, 14, 5);
const LUMA: BlockKind = block_kind(8, 29, 20, 15, 5);
const CHROMA_DC: BlockKind = block_kind(12, 44, 30, 3, 4);
const CHROMA_AC: BlockKind = block_kind(16, 47, 39, 14, 5);

/// The arithmetic coder.
#[derive(Debug, Clone)]
struct Coder {
    states: States,
    /// Low end of the interval. The `low_bits` first bits are known, except for a carry.
    low: u64,
    low_bits: u32,
    /// By how much the interval grew since the last change of `low`.
    shift: u32,
    range: u32,
    bytes: Vec<u8>,
}

impl Coder {
    /// Moves the low end by the pending shift.
    #[inline]
    fn update_low(&mut self) {
        let shift = std::mem::take(&mut self.shift);
        if self.low_bits + shift < u64::BITS {
            self.low_bits += shift;
            self.low <<= shift;
        } else {
            self.write_low(shift);
        }
    }

    /// Writes the complete bytes, and moves the low end.
    #[cold]
    fn write_low(&mut self, mut shift: u32) {
        loop {
            let first = u64::BITS - 1 - self.low_bits;
            let low = self.low << first;
            if low >> 63 != 0 {
                self.carry();
            }
            // The next 48 bits.
            self.bytes.extend_from_slice(&(low << 1).to_be_bytes()[..6]);
            shift -= first;
            self.low_bits = KEPT_LOW_BITS;
            self.low = low & ((1 << KEPT_LOW_BITS) - 1);
            if self.low_bits + shift < u64::BITS {
                break;
            }
        }
        self.low_bits += shift;
        self.low <<= shift;
    }

    /// Adds one to the bytes already written.
    fn carry(&mut self) {
        for byte in self.bytes.iter_mut().rev() {
            *byte = byte.wrapping_add(1);
            if *byte != 0 {
                break;
            }
        }
    }

    #[inline]
    fn encode(&mut self, context: usize, symbol: bool) {
        let state = self.states[context];
        let least = u32::from(LEAST_RANGES[usize::from(state >> 1) & 63][(self.range >> 6 & 3) as usize]);
        let range = self.range - least;
        if (state & 1 != 0) == symbol {
            let shift = (range >> 8) ^ 1;
            self.range = range << shift;
            self.shift += shift;
            self.states[context] = NEXT_STATES[1][usize::from(state & 127)];
        } else {
            self.states[context] = NEXT_STATES[0][usize::from(state & 127)];
            self.update_low();
            self.low += u64::from(range);
            self.shift = least.leading_zeros() - 23;
            self.range = least << self.shift;
        }
    }

    /// Encodes a symbol whose two values are as probable.
    #[inline]
    fn bypass(&mut self, symbol: bool) {
        self.shift += 1;
        self.update_low();
        if symbol {
            self.low += u64::from(self.range);
        }
    }

    /// Encodes that this is not the end of the slice, nor a macroblock of samples.
    #[inline]
    fn go_on(&mut self) {
        self.range -= 2;
        let shift = (self.range >> 8) ^ 1;
        self.range <<= shift;
        self.shift += shift;
    }

    /// Ends the slice, with the bit that ends the NAL unit.
    fn finish(&mut self) {
        self.range -= 2;
        self.update_low();
        self.low += u64::from(self.range);
        self.shift = 7;
        self.update_low();
        self.low |= 0x80;
        let low = self.low << (u64::BITS - 1 - self.low_bits);
        if low >> 63 != 0 {
            self.carry();
        }
        self.bytes
            .extend_from_slice(&(low << 1).to_be_bytes()[..self.low_bits as usize / 8]);
    }

    /// Encodes an Exp-Golomb code of order `order`, without contexts.
    fn golomb(&mut self, mut order: u32, mut value: u32) {
        while value >= 1 << order {
            self.bypass(true);
            value -= 1 << order;
            order += 1;
        }
        self.bypass(false);
        for bit in (0..order).rev() {
            self.bypass(value >> bit & 1 != 0);
        }
    }

    /// Encodes a part of the difference with a predicted vector. `around` is the sum of those of the neighbors.
    fn difference(&mut self, first: usize, value: i16, around: u32) {
        let context = first + usize::from(around > 2) + usize::from(around > 32);
        let size = u32::from(value.unsigned_abs());
        if size == 0 {
            self.encode(context, false);
            return;
        }
        self.encode(context, true);
        let mut context = first + 3;
        for i in 1..size.min(9) {
            self.encode(context, true);
            if i < 4 {
                context += 1;
            }
        }
        if size < 9 {
            self.encode(context, false);
        } else {
            self.golomb(3, size - 9);
        }
        self.bypass(value < 0);
    }

    /// Encodes a block. `mask` has the positions of the levels that are not zero.
    fn block(&mut self, kind: &BlockKind, around: usize, block: &Block, mask: u32) {
        self.encode(kind.coded + around, mask != 0);
        if mask == 0 {
            return;
        }
        let last = 31 - mask.leading_zeros() as usize;
        for i in 0..=last.min(kind.last - 1) {
            let is_significant = mask >> i & 1 != 0;
            self.encode(SIGNIFICANT + kind.significant + i, is_significant);
            if is_significant {
                self.encode(LAST + kind.significant + i, i == last);
            }
        }

        let mut ones = 1;
        let mut large = 0;
        let mut rest = mask;
        while rest != 0 {
            let position = 31 - rest.leading_zeros();
            rest ^= 1 << position;
            let level = block[position as usize & 15];
            let size = u32::from(level.unsigned_abs());
            let context = kind.level + if large > 0 { 0 } else { ones };
            if size == 1 {
                self.encode(context, false);
                ones = (ones + 1).min(4);
            } else {
                self.encode(context, true);
                large += 1;
                let context = kind.level + 4 + large.min(kind.max_large);
                for _ in 2..size.min(15) {
                    self.encode(context, true);
                }
                if size < 15 {
                    self.encode(context, false);
                } else {
                    self.golomb(0, size - 15);
                }
            }
            self.bypass(level < 0);
        }
    }
}

/// Neighbors of the current macroblock in the slice.
#[derive(Clone, Copy)]
pub(super) struct Neighbors<'a> {
    left: Option<&'a Macroblock>,
    above: Option<&'a Macroblock>,
}

impl<'a> Neighbors<'a> {
    pub(super) fn new(mbs: &'a [Macroblock], index: usize, width: usize, flags: u8) -> Self {
        Neighbors {
            left: (flags & LEFT != 0).then(|| &mbs[index - 1]),
            above: (flags & ABOVE != 0).then(|| &mbs[index - width]),
        }
    }

    /// Number of neighbors with a property: 1 for the left one, plus `weight` for the one above.
    #[inline]
    fn count(&self, weight: usize, has: impl Fn(&Macroblock) -> bool) -> usize {
        usize::from(self.left.is_some_and(&has)) + weight * usize::from(self.above.is_some_and(&has))
    }
}

/// Writes the macroblocks of a slice.
#[derive(Debug, Clone)]
pub(super) struct CabacWriter {
    coder: Coder,
    is_first: bool,
    /// Whether the quantizer changed in the previous macroblock.
    qp_changed: bool,
}

impl CabacWriter {
    /// Starts a slice with this quantizer.
    pub(super) fn new(inter_slice: bool, qp: i32) -> Self {
        CabacWriter {
            coder: Coder {
                states: initial_states(usize::from(inter_slice), qp),
                low: 0,
                low_bits: FIRST_LOW_BITS,
                shift: 0,
                range: 510,
                bytes: Vec::new(),
            },
            is_first: true,
            qp_changed: false,
        }
    }

    /// Makes room for this number of bytes, so that writing them does not allocate. Returns `None` if there is not
    /// enough memory.
    #[inline]
    pub(super) fn reserve(&mut self, len: usize) -> Option<()> {
        self.coder.bytes.try_reserve(len).ok()
    }

    /// Number of bits written so far, like openh264 counts them for the rate control.
    pub(super) fn position(&self) -> i32 {
        self.coder.bytes.len() as i32 * 8 + self.coder.low_bits as i32 - FIRST_LOW_BITS as i32
    }

    /// Ends the slice, and returns its bytes.
    pub(super) fn finish(mut self) -> Vec<u8> {
        self.coder.finish();
        self.coder.bytes
    }

    fn start_macroblock(&mut self, neighbors: Neighbors<'_>, inter_slice: bool, is_skipped: bool) {
        if !std::mem::take(&mut self.is_first) {
            self.coder.go_on();
        }
        if inter_slice {
            let context = SKIP + neighbors.count(1, |mb| mb.kind != MbKind::Skip);
            self.coder.encode(context, is_skipped);
        }
    }

    /// Writes a skipped macroblock, whose quantizer is that of the previous one.
    pub(super) fn skip(&mut self, mb: &mut Macroblock, neighbors: Neighbors<'_>) {
        self.start_macroblock(neighbors, true, true);
        self.qp_changed = false;
        mb.mv_differences = [Mv::ZERO; 16];
        mb.coded_dc = 0;
        mb.chroma_mode = 0;
    }

    /// Writes a macroblock that is not skipped. `last_qp` is the quantizer of the previous one.
    pub(super) fn write_macroblock(
        &mut self,
        mb: &mut Macroblock,
        neighbors: Neighbors<'_>,
        cache: &Cache,
        prediction: &Prediction,
        levels: &Levels,
        last_qp: &mut u8,
        inter_slice: bool,
    ) {
        self.start_macroblock(neighbors, inter_slice, false);
        if mb.kind.is_intra() {
            self.write_intra(mb, neighbors, prediction, inter_slice);
        } else {
            self.write_inter(mb, neighbors, prediction);
        }
        if mb.kind != MbKind::Intra16x16 {
            self.write_coded(mb.coded, neighbors);
        }
        mb.coded_dc = 0;
        if mb.coded > 0 || mb.kind == MbKind::Intra16x16 {
            let difference = i32::from(mb.qp) - i32::from(*last_qp);
            self.write_qp(difference);
            *last_qp = mb.qp;
            self.write_residual(mb, neighbors, cache, levels);
        } else {
            self.qp_changed = false;
            mb.set_qp(*last_qp);
        }
    }

    fn write_intra(
        &mut self,
        mb: &mut Macroblock,
        neighbors: Neighbors<'_>,
        prediction: &Prediction,
        inter_slice: bool,
    ) {
        let coder = &mut self.coder;
        let is_16x16 = mb.kind == MbKind::Intra16x16;
        // Contexts for: 16x16, luma, chroma (2), mode (2).
        let contexts = if inter_slice {
            coder.encode(INTER_KIND, true);
            [17, 18, 19, 19, 20, 20]
        } else {
            let first = 3 + neighbors.count(1, |mb| mb.kind != MbKind::Intra4x4);
            [first, 6, 7, 8, 9, 10]
        };
        coder.encode(contexts[0], is_16x16);
        if is_16x16 {
            coder.go_on();
            coder.encode(contexts[1], mb.coded & 15 != 0);
            let chroma = mb.coded >> 4;
            coder.encode(contexts[2], chroma != 0);
            if chroma != 0 {
                coder.encode(contexts[3], chroma == 2);
            }
            coder.encode(contexts[4], prediction.mode_16x16 & 2 != 0);
            coder.encode(contexts[5], prediction.mode_16x16 & 1 != 0);
        } else {
            for mode in prediction.modes_4x4 {
                coder.encode(SAME_MODE, mode.is_none());
                if let Some(mode) = mode {
                    for bit in 0..3 {
                        coder.encode(MODE, mode >> bit & 1 != 0);
                    }
                }
            }
        }

        let context = CHROMA_MODE + neighbors.count(1, |mb| mb.chroma_mode != 0);
        coder.encode(context, mb.chroma_mode != 0);
        if mb.chroma_mode != 0 {
            coder.encode(CHROMA_MODE + 3, mb.chroma_mode > 1);
            if mb.chroma_mode > 1 {
                coder.encode(CHROMA_MODE + 3, mb.chroma_mode > 2);
            }
        }
        mb.mv_differences = [Mv::ZERO; 16];
    }

    fn write_inter(&mut self, mb: &mut Macroblock, neighbors: Neighbors<'_>, prediction: &Prediction) {
        let coder = &mut self.coder;
        coder.encode(INTER_KIND, false);
        // The positions of the partitions, and their size in blocks of 4x4.
        let (positions, [width, height]): (&[usize], _) = match mb.kind {
            MbKind::Inter16x8 => (&[0, 8], [4, 2]),
            MbKind::Inter8x16 => (&[0, 2], [2, 4]),
            MbKind::Inter8x8 => (&[0, 2, 8, 10], [2, 2]),
            _ => (&[0], [4, 4]),
        };
        let is_halves = positions.len() == 2;
        coder.encode(INTER_KIND + 1, is_halves);
        if is_halves {
            coder.encode(INTER_KIND + 3, mb.kind == MbKind::Inter16x8);
        } else {
            coder.encode(INTER_KIND + 2, mb.kind == MbKind::Inter8x8);
        }
        if mb.kind == MbKind::Inter8x8 {
            for _ in 0..4 {
                coder.encode(SUB_KIND, true);
            }
        }

        for (&at, &predicted) in positions.iter().zip(&prediction.mvs) {
            let around =
                |neighbor: Option<&Macroblock>, at: usize| neighbor.map_or(Mv::ZERO, |mb| mb.mv_differences[at]);
            let above = if at < 4 {
                around(neighbors.above, at + 12)
            } else {
                mb.mv_differences[at - 4]
            };
            let left = if at % 4 == 0 {
                around(neighbors.left, at + 3)
            } else {
                mb.mv_differences[at - 1]
            };
            let sum = |a: i16, b: i16| u32::from(a.unsigned_abs()) + u32::from(b.unsigned_abs());
            let difference = mb.mvs[at].minus(predicted);
            coder.difference(DIFFERENCE_X, difference.x, sum(left.x, above.x));
            coder.difference(DIFFERENCE_Y, difference.y, sum(left.y, above.y));
            for row in mb.mv_differences[at..].chunks_mut(4).take(height) {
                row[..width].fill(difference);
            }
        }
        mb.chroma_mode = 0;
    }

    /// Writes which blocks are coded.
    fn write_coded(&mut self, coded: u8, neighbors: Neighbors<'_>) {
        let missing = |coded: u8, block: usize| usize::from(coded >> block & 1 == 0);
        let around = |neighbor: Option<&Macroblock>, block: usize| neighbor.map_or(0, |mb| missing(mb.coded, block));
        let contexts = [
            around(neighbors.left, 1) + 2 * around(neighbors.above, 2),
            missing(coded, 0) + 2 * around(neighbors.above, 3),
            around(neighbors.left, 3) + 2 * missing(coded, 0),
            missing(coded, 2) + 2 * missing(coded, 1),
        ];
        for (block, context) in contexts.into_iter().enumerate() {
            self.coder.encode(CODED_LUMA + context, coded >> block & 1 != 0);
        }
        let chroma = coded >> 4;
        let context = CODED_CHROMA + neighbors.count(2, |mb| mb.coded >> 4 != 0);
        self.coder.encode(context, chroma != 0);
        if chroma != 0 {
            let context = CODED_CHROMA + 4 + neighbors.count(2, |mb| mb.coded >> 4 == 2);
            self.coder.encode(context, chroma == 2);
        }
    }

    fn write_qp(&mut self, difference: i32) {
        let changed = difference != 0;
        let context = DELTA_QP + usize::from(std::mem::replace(&mut self.qp_changed, changed));
        self.coder.encode(context, changed);
        if changed {
            let code = 2 * difference.unsigned_abs() - u32::from(difference > 0);
            for i in 1..code {
                self.coder.encode(DELTA_QP + if i == 1 { 2 } else { 3 }, true);
            }
            self.coder.encode(DELTA_QP + if code == 1 { 2 } else { 3 }, false);
        }
    }

    fn write_residual(&mut self, mb: &mut Macroblock, neighbors: Neighbors<'_>, cache: &Cache, levels: &Levels) {
        let is_intra = mb.kind.is_intra();
        // Contexts for the neighbors with coefficients. Those outside count for an intra macroblock.
        let around = |position: usize| {
            let has = |count: i8| usize::from(if count < 0 { is_intra } else { count > 0 });
            has(cache.counts[position - 1]) + 2 * has(cache.counts[position - 8])
        };
        let around_dc = |bit: u8| {
            let has = |mb: Option<&Macroblock>| usize::from(mb.map_or(is_intra, |mb| mb.coded_dc & bit != 0));
            has(neighbors.left) + 2 * has(neighbors.above)
        };
        let coder = &mut self.coder;

        let is_16x16 = mb.kind == MbKind::Intra16x16;
        if is_16x16 {
            let mask = nonzero_mask(&levels.luma_dc);
            coder.block(&LUMA_DC, around_dc(1), &levels.luma_dc, mask);
            mb.coded_dc |= u8::from(mask != 0);
        }
        let kind = if is_16x16 { &LUMA_AC } else { &LUMA };
        for i in (0..16).filter(|i| mb.coded & (1 << (i / 4)) != 0) {
            let block = &levels.luma[i];
            let mask = if mb.counts[usize::from(BLOCK_TO_RASTER[i])] > 0 {
                nonzero_mask(block)
            } else {
                0
            };
            coder.block(kind, around(POSITIONS[i].into()), block, mask);
        }
        if mb.coded >> 4 != 0 {
            for (dc, bit) in levels.chroma_dc.iter().zip([2, 4]) {
                let mut block = [0; 16];
                block[..4].copy_from_slice(dc);
                let mask = nonzero_mask(&block);
                coder.block(&CHROMA_DC, around_dc(bit), &block, mask);
                if mask != 0 {
                    mb.coded_dc |= bit;
                }
            }
        }
        if mb.coded >> 4 == 2 {
            for (i, block) in levels.chroma.iter().flatten().enumerate() {
                let position = usize::from(POSITIONS[16 + i]);
                let mask = if cache.counts[position] > 0 {
                    nonzero_mask(block)
                } else {
                    0
                };
                coder.block(&CHROMA_AC, around(position), block, mask);
            }
        }
    }
}
