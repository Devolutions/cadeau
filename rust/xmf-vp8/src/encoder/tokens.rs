//! Coefficients of the macroblocks, as symbols that are written after all macroblocks are encoded.

use crate::common::context::EdgeContext;
use crate::common::tables::{COEF_BANDS, COEF_UPDATE_PROBS, DEFAULT_COEF_PROBS, ZIGZAG};
use crate::encoder::bool_encoder::{best_prob, branch_cost, cost, count_branches, BoolEncoder, BranchCounts, Path};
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
static CATEGORIES: [(u16, &[u8]); 6] = [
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

impl Token {
    #[inline]
    fn write(self, probs: &[[u8; NODES]; CONTEXTS], writer: &mut BoolEncoder<'_>) {
        let path = PATHS[usize::from(self.symbol)];
        writer.write_symbol(
            &path[usize::from(self.follows_zero)..],
            &probs[usize::from(self.context)],
        );
        if self.symbol == ZERO || self.symbol == END_OF_BLOCK {
            return;
        }
        if self.symbol >= FIRST_CATEGORY {
            let (_, bits) = CATEGORIES[usize::from(self.symbol - FIRST_CATEGORY)];
            for (bit, &prob) in (0..bits.len()).rev().zip(bits) {
                writer.write(self.offset >> bit & 1 == 1, prob);
            }
        }
        writer.write_flag(self.is_negative);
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
        let (y_type, first) = match &mb.y2 {
            Some(block) => {
                self.push_block(1, 0, block, &mut above.y2, &mut left.y2);
                (0, 1)
            }
            None => (3, 0),
        };
        for (i, block) in mb.y.iter().enumerate() {
            self.push_block(y_type, first, block, &mut above.y[i % 4], &mut left.y[i / 4]);
        }
        for (plane, blocks) in mb.uv.iter().enumerate() {
            for (i, block) in blocks.iter().enumerate() {
                self.push_block(2, 0, block, &mut above.uv[plane][i % 2], &mut left.uv[plane][i / 2]);
            }
        }
        Ok(())
    }

    fn push_block(
        &mut self,
        block_type: usize,
        first: usize,
        block: &QuantizedBlock,
        above: &mut bool,
        left: &mut bool,
    ) {
        let mut level = usize::from(*above) + usize::from(*left);
        let len = usize::from(block.len);
        let is_coded = first < len;
        *above = is_coded;
        *left = is_coded;

        let mut push = |i: usize, level: usize, token: Token| {
            let context = (block_type * 8 + COEF_BANDS[i]) * 3 + level;
            self.counts[context][usize::from(token.symbol)] += 1;
            self.tokens.push(Token {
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
        let mut table = [[0; NODES]; CONTEXTS];
        for (context, (table, updates)) in table.iter_mut().zip(probs.updates.iter()).enumerate() {
            let defaults = prob(&DEFAULT_COEF_PROBS, context);
            *table = core::array::from_fn(|node| updates[node].unwrap_or(defaults[node]));
        }
        writer.with_local(|writer| {
            for token in &self.tokens {
                token.write(&table, writer);
            }
        });
    }
}

/// Symbol of a value, and difference with the first value of its category.
fn symbol(value: u16) -> (u8, u16) {
    if value < 5 {
        return (value as u8, 0);
    }
    let mut category = CATEGORIES.len() - 1;
    while value < CATEGORIES[category].0 {
        category -= 1;
    }
    (FIRST_CATEGORY + category as u8, value - CATEGORIES[category].0)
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
