//! Coefficients of the macroblocks, as symbols that are written after all macroblocks are encoded.

use core::ops::Range;

use crate::common::context::EdgeContext;
use crate::common::tables::{COEF_BANDS, COEF_UPDATE_PROBS, DEFAULT_COEF_PROBS, ZIGZAG};
use crate::encoder::bool_encoder::{
    best_prob, branch_cost, cost, count_branches, BoolEncoder, BranchCounts, CodedBit, Path,
};
use crate::encoder::error::EncodeError;
use crate::encoder::quantizer::QuantizedBlock;

/// Number of contexts: 4 types of blocks, 8 bands of coefficients, and 3 contexts from the coefficients before.
const CONTEXTS: usize = 4 * 8 * 3;
const NODES: usize = 11;

/// Largest number of tokens of a macroblock: 16 for each block of luma and chroma, and for the one of the averages.
const MAX_MB_TOKENS: usize = 25 * 16;

const TOKENS: usize = 12;
const ZERO: u8 = 0;
const FIRST_CATEGORY: u8 = 5;
const END_OF_BLOCK: u8 = 11;

static PATHS: [Path; TOKENS] = [
    &[(0, true), (1, false)],
    &[(0, true), (1, true), (2, false)],
    &[(0, true), (1, true), (2, true), (3, false), (4, false)],
    &[(0, true), (1, true), (2, true), (3, false), (4, true), (5, false)],
    &[(0, true), (1, true), (2, true), (3, false), (4, true), (5, true)],
    &[(0, true), (1, true), (2, true), (3, true), (6, false), (7, false)],
    &[(0, true), (1, true), (2, true), (3, true), (6, false), (7, true)],
    &[
        (0, true),
        (1, true),
        (2, true),
        (3, true),
        (6, true),
        (8, false),
        (9, false),
    ],
    &[
        (0, true),
        (1, true),
        (2, true),
        (3, true),
        (6, true),
        (8, false),
        (9, true),
    ],
    &[
        (0, true),
        (1, true),
        (2, true),
        (3, true),
        (6, true),
        (8, true),
        (10, false),
    ],
    &[
        (0, true),
        (1, true),
        (2, true),
        (3, true),
        (6, true),
        (8, true),
        (10, true),
    ],
    &[(0, false)],
];

/// First value of each category of large values, and probabilities of the bits that follow the token.
const CATEGORIES: [(u16, &[u8]); 6] = [
    (5, &[159]),
    (7, &[165, 145]),
    (11, &[173, 148, 140]),
    (19, &[176, 155, 140, 135]),
    (35, &[180, 157, 141, 134, 130]),
    (67, &[254, 254, 243, 230, 196, 177, 153, 140, 133, 130, 129]),
];

/// A coefficient, or the end of a block. From the lowest bit:
/// - 1 bit: whether the block cannot end here, because the coefficient before is zero;
/// - 11 bits: the symbol, plus [`TOKENS`] times the context, which tells which probabilities to use;
/// - 1 bit: whether the coefficient is negative;
/// - 3 bits: the category, from 1, or 0 for a symbol without one;
/// - 16 bits: difference with the first value of the category.
#[derive(Debug, Clone, Copy, Default)]
struct Token(u32);

impl Token {
    const SYMBOL_SHIFT: u32 = 1;
    const SIGN_SHIFT: u32 = 12;
    const CATEGORY_SHIFT: u32 = 13;
    const OFFSET_SHIFT: u32 = 16;

    /// Token of a positive value, in the first context.
    const fn new(value: u16) -> Self {
        let mut category = CATEGORIES.len();
        while category > 0 && CATEGORIES[category - 1].0 > value {
            category -= 1;
        }
        let (symbol, offset) = if category == 0 {
            (value as u32, 0)
        } else {
            (
                FIRST_CATEGORY as u32 + category as u32 - 1,
                (value - CATEGORIES[category - 1].0) as u32,
            )
        };
        Self(symbol << Self::SYMBOL_SHIFT | (category as u32) << Self::CATEGORY_SHIFT | offset << Self::OFFSET_SHIFT)
    }

    /// Symbol and context.
    #[inline]
    fn index(self) -> usize {
        (self.0 >> Self::SYMBOL_SHIFT) as usize & 0x7ff
    }

    #[inline]
    fn is_negative(self) -> bool {
        self.0 >> Self::SIGN_SHIFT & 1 == 1
    }

    #[inline]
    fn category(self) -> usize {
        (self.0 >> Self::CATEGORY_SHIFT) as usize & 7
    }
}

/// The tokens of small values, by value.
static SMALL_VALUES: [Token; 67] = {
    let mut tokens = [Token(0); 67];
    let mut value = 0;
    while value < tokens.len() {
        tokens[value] = Token::new(value as u16);
        value += 1;
    }
    tokens
};

/// Largest number of bits of a symbol, with the sign.
const MAX_SYMBOL_BITS: usize = 8;
/// Largest number of bits of a token.
const MAX_TOKEN_BITS: usize = MAX_SYMBOL_BITS + 11;

/// Bits of the symbols with the probabilities of the frame. The index is in the lowest 12 bits of the [`Token`].
///
/// The last bit is the sign, which is not set, except for zeros and ends of blocks.
struct SymbolBits {
    bits: [[CodedBit; MAX_SYMBOL_BITS]; 2 * TOKENS * CONTEXTS],
    lengths: [u8; 2 * TOKENS * CONTEXTS],
}

impl SymbolBits {
    fn new() -> Self {
        Self {
            bits: [[CodedBit::default(); MAX_SYMBOL_BITS]; 2 * TOKENS * CONTEXTS],
            lengths: [1; 2 * TOKENS * CONTEXTS],
        }
    }

    fn set_context(&mut self, context: usize, probs: &[u8; NODES]) {
        let first = 2 * TOKENS * context;
        let bits = self.bits[first..]
            .chunks_exact_mut(2)
            .zip(self.lengths[first..].chunks_exact_mut(2));
        for (symbol, (path, (bits, lengths))) in PATHS.iter().zip(bits).enumerate() {
            let has_sign = symbol != usize::from(ZERO) && symbol != usize::from(END_OF_BLOCK);
            for skipped in 0..2 {
                let path = &path[skipped..];
                let bits = &mut bits[skipped];
                *bits = [CodedBit::even(false); MAX_SYMBOL_BITS];
                for (bit, &(node, value)) in bits.iter_mut().zip(path) {
                    *bit = CodedBit::new(value, probs[usize::from(node)]);
                }
                lengths[skipped] = path.len() as u8 + u8::from(has_sign);
            }
        }
    }

    /// Puts the bits of a token at the start of `output`, which has [`MAX_TOKEN_BITS`], and returns their number.
    #[inline]
    fn expand(&self, token: Token, output: &mut [CodedBit]) -> usize {
        let index = token.0 as usize & 0xfff;
        // Always copying all bits avoids a branch that is hard to predict.
        output[..MAX_SYMBOL_BITS].copy_from_slice(&self.bits[index]);
        let mut last = usize::from(self.lengths[index]).wrapping_sub(1);
        if token.category() > 0 {
            let (_, bits) = CATEGORIES[token.category() - 1];
            for (bit, &prob) in (0..bits.len()).rev().zip(bits) {
                output[last] = CodedBit::new(token.0 >> (Token::OFFSET_SHIFT + bit as u32) & 1 == 1, prob);
                last += 1;
            }
            output[last] = CodedBit::even(false);
        }
        output[last].set_even(token.is_negative());
        last + 1
    }
}

/// Quantized coefficients of a macroblock.
#[derive(Debug, Clone, Default)]
pub(crate) struct QuantizedMb {
    /// When there is one, the first coefficients of the luma blocks are not coded.
    pub(crate) y2: Option<QuantizedBlock>,
    pub(crate) y: [QuantizedBlock; 16],
    /// U then V.
    pub(crate) uv: [[QuantizedBlock; 4]; 2],
}

impl QuantizedMb {
    pub(crate) fn is_empty(&self) -> bool {
        let max_y_len = u8::from(self.y2.is_some());
        self.y2.map_or(true, |block| block.len == 0)
            && self.y.iter().all(|block| block.len <= max_y_len)
            && self.uv.iter().flatten().all(|block| block.len == 0)
    }
}

/// Coefficients of a frame.
pub(crate) struct TokenList {
    /// The first `len` tokens, then any values.
    tokens: Vec<Token>,
    len: usize,
}

impl TokenList {
    pub(crate) fn new() -> Self {
        Self {
            tokens: Vec::new(),
            len: 0,
        }
    }

    pub(crate) fn clear(&mut self) {
        self.len = 0;
    }

    /// Adds the coefficients of a macroblock that is not empty.
    ///
    /// Returns an error, without any change, if there is not enough memory.
    pub(crate) fn push_mb(
        &mut self,
        mb: &QuantizedMb,
        above: &mut EdgeContext,
        left: &mut EdgeContext,
    ) -> Result<(), EncodeError> {
        let needed = self.len + MAX_MB_TOKENS;
        if self.tokens.len() < needed {
            self.tokens
                .try_reserve(needed - self.tokens.len())
                .map_err(|_| EncodeError::OutOfMemory)?;
            self.tokens.resize(self.tokens.capacity(), Token::default());
        }
        let (blocks, _) = self.tokens[self.len..].split_at_mut(MAX_MB_TOKENS);
        let mut count = 0;
        let mut push = |kind: (usize, usize), block: &QuantizedBlock, context: [&mut bool; 2]| {
            if let Ok(tokens) = <&mut [Token; 16]>::try_from(&mut blocks[count..count + 16]) {
                count += push_block(tokens, kind, block, context);
            }
        };
        let y_kind = match &mb.y2 {
            Some(block) => {
                push((1, 0), block, [&mut above.y2, &mut left.y2]);
                (0, 1)
            }
            None => (3, 0),
        };
        for (i, block) in mb.y.iter().enumerate() {
            push(y_kind, block, [&mut above.y[i % 4], &mut left.y[i / 4]]);
        }
        for (plane, blocks) in mb.uv.iter().enumerate() {
            for (i, block) in blocks.iter().enumerate() {
                push((2, 0), block, [&mut above.uv[plane][i % 2], &mut left.uv[plane][i / 2]]);
            }
        }
        self.len += count;
        Ok(())
    }

    /// Number of tokens.
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    /// Adds some tokens of another list.
    ///
    /// Returns an error, without any change, if there is not enough memory.
    pub(crate) fn append(&mut self, other: &Self, range: Range<usize>) -> Result<(), EncodeError> {
        self.tokens.truncate(self.len);
        self.tokens
            .try_reserve(range.len())
            .map_err(|_| EncodeError::OutOfMemory)?;
        self.tokens.extend_from_slice(&other.tokens[range]);
        self.len = self.tokens.len();
        Ok(())
    }

    /// Number of times that each symbol is used, by context.
    fn counts(&self) -> [[u32; TOKENS]; CONTEXTS] {
        // One more pass over the tokens is faster than to count them one block at a time. Two consecutive tokens have
        // different counters, because a change that follows another one of the same counter waits for it.
        let mut counts = [[0u32; TOKENS * CONTEXTS]; 2];
        for tokens in self.tokens[..self.len].chunks(2) {
            for (token, counts) in tokens.iter().zip(&mut counts) {
                counts[token.index()] += 1;
            }
        }
        let [first, second] = &counts;
        core::array::from_fn(|context| {
            core::array::from_fn(|symbol| {
                let index = TOKENS * context + symbol;
                first[index] + second[index]
            })
        })
    }

    /// Finds the best probabilities of the frame.
    pub(crate) fn probabilities(&self) -> CoefProbs {
        let mut probs = CoefProbs {
            updates: Box::new([[None; NODES]; CONTEXTS]),
            is_used: [false; CONTEXTS],
            savings: 0,
        };
        for (context, counts) in self.counts().iter().enumerate() {
            probs.is_used[context] = *counts != [0; TOKENS];
            let branches: [BranchCounts; NODES] = count_branches(&PATHS, counts);
            for (node, &branches) in branches.iter().enumerate() {
                let new = best_prob(branches);
                let old = prob(&DEFAULT_COEF_PROBS, context)[node];
                let update = prob(&COEF_UPDATE_PROBS, context)[node];
                let update_cost = 8 + ((cost(true, update) - cost(false, update)) >> 8);
                let savings = branch_cost(branches, old) - branch_cost(branches, new) - update_cost;
                if savings > 0 {
                    probs.updates[context][node] = Some(new);
                    probs.savings = probs.savings.saturating_add(savings);
                }
            }
        }
        probs
    }

    /// Writes all coefficients.
    pub(crate) fn write(&self, probs: &CoefProbs, writer: &mut BoolEncoder<'_>) {
        let mut symbols = SymbolBits::new();
        for (context, updates) in probs.updates.iter().enumerate() {
            if probs.is_used[context] {
                let defaults = prob(&DEFAULT_COEF_PROBS, context);
                symbols.set_context(
                    context,
                    &core::array::from_fn(|node| updates[node].unwrap_or(defaults[node])),
                );
            }
        }
        const TOKENS_AT_ONCE: usize = 16;
        let mut bits = [CodedBit::default(); TOKENS_AT_ONCE * MAX_TOKEN_BITS];
        for tokens in self.tokens[..self.len].chunks(TOKENS_AT_ONCE) {
            let mut len = 0;
            for &token in tokens {
                let output = &mut bits[len..len + MAX_TOKEN_BITS];
                len += symbols.expand(token, output);
            }
            writer.write_bits(&bits[..len]);
        }
    }
}

/// For each coefficient in coding order: its position in the block, and the value to add to its token for its band.
static COEFFS: [(u8, u32); 16] = {
    let mut coeffs = [(0, 0); 16];
    let mut i = 0;
    while i < 16 {
        coeffs[i] = (
            ZIGZAG[i] as u8,
            ((COEF_BANDS[i] * 3 * TOKENS) << Token::SYMBOL_SHIFT) as u32,
        );
        i += 1;
    }
    coeffs
};

/// Writes the coefficients of a block from the coefficient `first` at the start of `tokens`, and returns their number.
///
/// `contexts` tells which blocks around it have some.
#[inline]
fn push_block(
    tokens: &mut [Token; 16],
    (block_type, first): (usize, usize),
    block: &QuantizedBlock,
    [above, left]: [&mut bool; 2],
) -> usize {
    let len = usize::from(block.len).min(16);
    let mut level = u32::from(*above) + u32::from(*left);
    let is_coded = first < len;
    *above = is_coded;
    *left = is_coded;

    let type_offset = ((block_type * 8 * 3 * TOKENS) << Token::SYMBOL_SHIFT) as u32;
    let context_offset =
        |band_offset: u32, level: u32| type_offset + band_offset + level * ((TOKENS as u32) << Token::SYMBOL_SHIFT);
    let mut count = 0;
    let mut follows_zero = 0;
    for &(position, band_offset) in COEFFS.iter().take(len).skip(first) {
        let value = block.levels[usize::from(position % 16)];
        let magnitude = value.unsigned_abs();
        let Token(symbol) = match SMALL_VALUES.get(usize::from(magnitude)) {
            Some(&token) => token,
            None => Token::new(magnitude),
        };
        let sign = u32::from(value < 0) << Token::SIGN_SHIFT;
        tokens[count % 16] = Token((symbol + context_offset(band_offset, level)) | sign | follows_zero);
        count += 1;
        follows_zero = u32::from(magnitude == 0);
        level = u32::from(magnitude.min(2));
    }
    if let Some(&(_, band_offset)) = COEFFS.get(first.max(len)) {
        let symbol = u32::from(END_OF_BLOCK) << Token::SYMBOL_SHIFT;
        tokens[count % 16] = Token(symbol + context_offset(band_offset, level));
        count += 1;
    }
    count
}

fn prob(table: &'static [[[[u8; NODES]; 3]; 8]; 4], context: usize) -> &'static [u8; NODES] {
    &table[context / 24][context / 3 % 8][context % 3]
}

/// Probabilities of the coefficients of a frame.
pub(crate) struct CoefProbs {
    /// The probabilities that replace the default ones.
    updates: Box<[[Option<u8>; NODES]; CONTEXTS]>,
    /// Whether there are coefficients in each context.
    is_used: [bool; CONTEXTS],
    /// Bits saved by the updates.
    pub(crate) savings: i32,
}

impl CoefProbs {
    /// Writes the updates in the frame header.
    pub(crate) fn write(&self, writer: &mut BoolEncoder<'_>) {
        for (context, updates) in self.updates.iter().enumerate() {
            for (new, &prob) in updates.iter().zip(prob(&COEF_UPDATE_PROBS, context)) {
                writer.write(new.is_some(), prob);
                if let Some(new) = new {
                    writer.write_literal(u32::from(*new), 8);
                }
            }
        }
    }
}
