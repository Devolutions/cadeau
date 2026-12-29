//! Coefficients of the macroblocks, as symbols that are written after all macroblocks are encoded.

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

/// A coefficient, or the end of a block.
#[derive(Debug, Clone, Copy)]
struct Token {
    symbol: u8,
    /// Which probabilities to use.
    context: u8,
    /// Whether the block cannot end here, because the coefficient before is zero.
    follows_zero: bool,
    is_negative: bool,
    /// Difference with the first value of the category.
    offset: u16,
}

/// Largest number of bits of a symbol, with the sign.
const MAX_SYMBOL_BITS: usize = 8;
/// Largest number of bits of a token.
const MAX_TOKEN_BITS: usize = MAX_SYMBOL_BITS + 11;

/// Bits of the symbols with the probabilities of a context. The first index is [`Token::follows_zero`].
///
/// The last bit is the sign, which is not set, except for zeros and ends of blocks.
type SymbolBits = [[[CodedBit; MAX_SYMBOL_BITS]; TOKENS]; 2];

/// Number of bits of each symbol in [`SymbolBits`].
static SYMBOL_LENGTHS: [[u8; TOKENS]; 2] = {
    let mut lengths = [[0; TOKENS]; 2];
    let mut symbol = 0;
    while symbol < TOKENS {
        let has_sign = symbol != ZERO as usize && symbol != END_OF_BLOCK as usize;
        let len = PATHS[symbol].len() as u8 + has_sign as u8;
        lengths[0][symbol] = len;
        lengths[1][symbol] = len - 1;
        symbol += 1;
    }
    lengths
};

fn symbol_bits(probs: &[u8; NODES]) -> SymbolBits {
    [0, 1].map(|skipped| {
        PATHS.map(|path| {
            let mut bits = [CodedBit::new(false, 128); MAX_SYMBOL_BITS];
            for (out, &(node, bit)) in bits.iter_mut().zip(&path[skipped..]) {
                *out = CodedBit::new(bit, probs[usize::from(node)]);
            }
            bits
        })
    })
}

impl Token {
    /// Puts the bits of the token at the start of `output`, which has [`MAX_TOKEN_BITS`], and returns their number.
    #[inline]
    fn expand(self, symbols: &SymbolBits, output: &mut [CodedBit]) -> usize {
        let (skipped, symbol) = (usize::from(self.follows_zero), usize::from(self.symbol));
        // Always copying all bits avoids a branch that is hard to predict.
        output[..MAX_SYMBOL_BITS].copy_from_slice(&symbols[skipped][symbol]);
        let mut last = usize::from(SYMBOL_LENGTHS[skipped][symbol]) - 1;
        if (FIRST_CATEGORY..END_OF_BLOCK).contains(&self.symbol) {
            let (_, bits) = CATEGORIES[usize::from(self.symbol - FIRST_CATEGORY)];
            for (bit, &prob) in (0..bits.len()).rev().zip(bits) {
                output[last] = CodedBit::new(self.offset >> bit & 1 == 1, prob);
                last += 1;
            }
            output[last] = CodedBit::new(false, 128);
        }
        output[last].set(self.is_negative);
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
    tokens: Vec<Token>,
    counts: Box<[[u32; TOKENS]; CONTEXTS]>,
}

impl TokenList {
    pub(crate) fn new() -> Self {
        Self {
            tokens: Vec::new(),
            counts: Box::new([[0; TOKENS]; CONTEXTS]),
        }
    }

    pub(crate) fn clear(&mut self) {
        self.tokens.clear();
        *self.counts = [[0; TOKENS]; CONTEXTS];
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
        self.tokens
            .try_reserve(MAX_MB_TOKENS)
            .map_err(|_| EncodeError::OutOfMemory)?;
        let (tokens, counts) = (&mut self.tokens, &mut *self.counts);
        let (y_type, first) = match &mb.y2 {
            Some(block) => {
                push_block(tokens, counts, (1, 0), block, [&mut above.y2, &mut left.y2]);
                (0, 1)
            }
            None => (3, 0),
        };
        for (i, block) in mb.y.iter().enumerate() {
            let context = [&mut above.y[i % 4], &mut left.y[i / 4]];
            push_block(tokens, counts, (y_type, first), block, context);
        }
        for (plane, blocks) in mb.uv.iter().enumerate() {
            for (i, block) in blocks.iter().enumerate() {
                let context = [&mut above.uv[plane][i % 2], &mut left.uv[plane][i / 2]];
                push_block(tokens, counts, (2, 0), block, context);
            }
        }
        Ok(())
    }

    /// Finds the best probabilities of the frame.
    pub(crate) fn probabilities(&self) -> CoefProbs {
        let mut probs = CoefProbs {
            updates: Box::new([[None; NODES]; CONTEXTS]),
            savings: 0,
        };
        for (context, counts) in self.counts.iter().enumerate() {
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
        let mut symbols = [SymbolBits::default(); CONTEXTS];
        for (context, (symbols, updates)) in symbols.iter_mut().zip(probs.updates.iter()).enumerate() {
            if self.counts[context] != [0; TOKENS] {
                let defaults = prob(&DEFAULT_COEF_PROBS, context);
                *symbols = symbol_bits(&core::array::from_fn(|node| updates[node].unwrap_or(defaults[node])));
            }
        }
        const TOKENS_AT_ONCE: usize = 64;
        let mut bits = [CodedBit::default(); TOKENS_AT_ONCE * MAX_TOKEN_BITS];
        for tokens in self.tokens.chunks(TOKENS_AT_ONCE) {
            let mut len = 0;
            for token in tokens {
                let output = &mut bits[len..len + MAX_TOKEN_BITS];
                len += token.expand(&symbols[usize::from(token.context)], output);
            }
            writer.write_bits(&bits[..len]);
        }
    }
}

/// Adds the coefficients of a block from the coefficient `first`. `contexts` tells which blocks around it have some.
///
/// The tokens and the counts are separate arguments, so that the compiler knows that they do not overlap.
fn push_block(
    tokens: &mut Vec<Token>,
    counts: &mut [[u32; TOKENS]; CONTEXTS],
    (block_type, first): (usize, usize),
    block: &QuantizedBlock,
    [above, left]: [&mut bool; 2],
) {
    let mut level = usize::from(*above) + usize::from(*left);
    let len = usize::from(block.len).min(16);
    let is_coded = first < len;
    *above = is_coded;
    *left = is_coded;

    let mut push = |i: usize, level: usize, token: Token| {
        let context = (block_type * 8 + COEF_BANDS[i]) * 3 + level;
        counts[context][usize::from(token.symbol)] += 1;
        tokens.push(Token {
            context: context as u8,
            ..token
        });
    };
    let mut follows_zero = false;
    for i in first..len {
        let value = block.levels[ZIGZAG[i]];
        let (symbol, offset) = symbol(value.unsigned_abs());
        push(
            i,
            level,
            Token {
                symbol,
                context: 0,
                follows_zero,
                is_negative: value < 0,
                offset,
            },
        );
        follows_zero = symbol == ZERO;
        level = usize::from(symbol.min(2));
    }
    let end = first.max(len);
    if end < 16 {
        push(
            end,
            level,
            Token {
                symbol: END_OF_BLOCK,
                context: 0,
                follows_zero: false,
                is_negative: false,
                offset: 0,
            },
        );
    }
}

/// Symbol of a value, and difference with the first value of its category.
#[inline]
fn symbol(value: u16) -> (u8, u16) {
    /// First value of the last category.
    const LARGE: usize = CATEGORIES[CATEGORIES.len() - 1].0 as usize;
    static SYMBOLS: [(u8, u16); LARGE] = {
        let mut symbols = [(0, 0); LARGE];
        let mut value = 0;
        while value < LARGE {
            let mut category = 0;
            while category < CATEGORIES.len() && CATEGORIES[category].0 as usize <= value {
                category += 1;
            }
            symbols[value] = if category == 0 {
                (value as u8, 0)
            } else {
                (
                    FIRST_CATEGORY + category as u8 - 1,
                    value as u16 - CATEGORIES[category - 1].0,
                )
            };
            value += 1;
        }
        symbols
    };
    match SYMBOLS.get(usize::from(value)) {
        Some(&symbol) => symbol,
        None => (END_OF_BLOCK - 1, value - LARGE as u16),
    }
}

fn prob(table: &'static [[[[u8; NODES]; 3]; 8]; 4], context: usize) -> &'static [u8; NODES] {
    &table[context / 24][context / 3 % 8][context % 3]
}

/// Probabilities of the coefficients of a frame.
pub(crate) struct CoefProbs {
    /// The probabilities that replace the default ones.
    updates: Box<[[Option<u8>; NODES]; CONTEXTS]>,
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
