//! Coefficients as symbols: how they are recorded, counted, priced and written (`vp9_tokenize.c`).

use std::sync::OnceLock;

use super::boolcoder::BoolEncoder;
use super::cost::{cost_bit, tree_costs};
use crate::codec::probs::CoefProbs;
use crate::codec::spec_tables::ENERGY_CLASS;
use crate::codec::tables::{order, pareto_full, CAT_PROBS, EXTRA_BITS};

pub const ZERO: u8 = 0;
pub const ONE: u8 = 1;
pub const TWO: u8 = 2;
pub const CATEGORY_1: u8 = 5;
pub const CATEGORY_6: u8 = 10;
/// Nothing but zeros up to the end of the transform block.
pub const END_OF_BLOCK: u8 = 11;
/// Not a symbol: separates the tokens of two prediction blocks.
pub const SEPARATOR: u8 = 12;
/// Number of symbols.
pub const TOKENS: usize = 12;

/// Leaves are the negated tokens.
pub const TOKEN_TREE: [i8; 22] = [
    -11, 2, 0, 4, -1, 6, 8, 12, -2, 10, -3, -4, 14, 16, -5, -6, 18, 20, -7, -8, -9, -10,
];

/// Number of sets of coefficient probabilities. A set belongs to a transform size, a kind of plane (luma or chroma), a
/// kind of block (intra or inter), a band of frequencies and a context.
pub const PROB_SETS: usize = 4 * 2 * 2 * 6 * 6;

/// Number of the first set of the band 0.
#[inline]
pub fn prob_set(tx_size: u8, plane: usize, is_inter: bool) -> usize {
    ((usize::from(tx_size) * 2 + usize::from(plane > 0)) * 2 + usize::from(is_inter)) * 36
}

/// Contexts of a band.
#[inline]
pub const fn contexts(band: usize) -> usize {
    if band == 0 {
        3
    } else {
        6
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Token {
    /// Number of the set of probabilities.
    pub probs: u16,
    /// What the token does not tell about the value, then the sign as the lowest bit.
    pub extra: u16,
    pub token: u8,
}

/// The most tokens of a superblock: one for each coefficient, one for the end of each transform block, and a separator
/// for each block.
pub const SUPERBLOCK_TOKENS: usize = (64 * 64 + 16 * 16) * 3 / 2 + 8 * 8;

/// The largest value whose token and cost come from a table.
const SMALL_VALUES: usize = 67;

/// What the coding of a value depends on.
#[derive(Clone, Copy, Debug)]
struct Value {
    token: u8,
    /// How much it counts in the contexts of the next values.
    energy: u8,
}

impl Value {
    const LARGE: Value = Value::new(CATEGORY_6);

    const fn new(token: u8) -> Self {
        let energy = ENERGY_CLASS[token as usize];
        Value { token, energy }
    }

    #[inline]
    fn of(magnitude: u16) -> Self {
        VALUES.get(usize::from(magnitude)).copied().unwrap_or(Self::LARGE)
    }
}

const fn small_values() -> [Value; SMALL_VALUES] {
    let mut values = [Value::new(ZERO); SMALL_VALUES];
    let mut token = 0;
    while token < CATEGORY_6 {
        let mut value = EXTRA_BITS[token as usize].2 as usize;
        while value < EXTRA_BITS[token as usize + 1].2 as usize {
            values[value] = Value::new(token);
            value += 1;
        }
        token += 1;
    }
    values
}

static VALUES: [Value; SMALL_VALUES] = small_values();

/// The costs of the extra bits of the values, with their sign.
struct ExtraCosts {
    /// Next to what the values depend on, to look for both at the same time. The value 0 is in the middle.
    small: [(u16, Value); 2 * SMALL_VALUES - 1],
    /// For the last category, the costs of the lowest 8 bits and those of the bits above.
    low: [u16; 256],
    high: [u16; 256],
}

fn extra_costs() -> &'static ExtraCosts {
    static COSTS: OnceLock<ExtraCosts> = OnceLock::new();
    COSTS.get_or_init(|| {
        let bits_cost = |probs: &[u8], value: usize| -> u16 {
            let bits = probs.iter().enumerate();
            bits.map(|(i, &prob)| cost_bit(prob, (value >> (probs.len() - 1 - i)) & 1 != 0) as u16)
                .sum()
        };
        let sign = cost_bit(128, false) as u16;
        let (high, low) = CAT_PROBS[6].split_at(6);
        ExtraCosts {
            small: std::array::from_fn(|i| {
                let value = i.abs_diff(SMALL_VALUES - 1);
                let (category, _, base) = EXTRA_BITS[usize::from(VALUES[value].token)];
                let extra = bits_cost(CAT_PROBS[usize::from(category)], value - usize::from(base));
                (if value == 0 { 0 } else { extra + sign }, VALUES[value])
            }),
            low: std::array::from_fn(|value| bits_cost(low, value) + sign),
            // Eight bit video has six of these bits. No level needs more.
            high: std::array::from_fn(|value| bits_cost(high, value & 63)),
        }
    })
}

/// Costs of the tokens in each set of probabilities: [`TOKEN_COSTS`] after a token that is not zero, then as many after a
/// zero. No end of block can follow a zero.
pub type TokenCosts = [i32; ALL_COSTS];

/// Length of the costs of the tokens. It is a power of two, so that it takes less time to find them.
const TOKEN_COSTS: usize = 16;
const SET_COSTS: usize = 2 * TOKEN_COSTS;
pub const ALL_COSTS: usize = PROB_SETS * SET_COSTS;

pub fn fill_token_costs(costs: &mut TokenCosts, probs: &CoefProbs) {
    for (set, costs) in costs.chunks_exact_mut(SET_COSTS).enumerate() {
        if set % 6 >= contexts(set / 6 % 6) {
            continue;
        }
        let nodes = all_probs(coef_probs(probs, set));
        let all: [i32; TOKENS] = tree_costs(&TOKEN_TREE, &nodes);
        // Without the first node.
        let end_check = cost_bit(nodes[0], true) as i32;
        costs[..TOKENS].copy_from_slice(&all);
        costs[TOKEN_COSTS..][..TOKENS].copy_from_slice(&all.map(|cost| cost - end_check));
    }
}

/// The probabilities of a set, as they are in the frame context.
#[inline]
pub fn coef_probs(probs: &CoefProbs, set: usize) -> [u8; 3] {
    probs[set / 144][set / 72 % 2][set / 36 % 2][set / 6 % 6][set % 6]
}

pub fn coef_probs_mut(probs: &mut CoefProbs, set: usize) -> &mut [u8; 3] {
    &mut probs[set / 144][set / 72 % 2][set / 36 % 2][set / 6 % 6][set % 6]
}

/// Probabilities of all the nodes of the tree.
fn all_probs(probs: [u8; 3]) -> [u8; 11] {
    let mut nodes = [0; 11];
    nodes[..3].copy_from_slice(&probs);
    nodes[3..].copy_from_slice(&pareto_full()[usize::from(probs[2]) - 1]);
    nodes
}

/// What the coefficients of a transform block depend on.
#[derive(Clone, Copy, Debug)]
pub struct Coding {
    pub tx_size: u8,
    pub tx_type: u8,
    /// From [`prob_set`].
    pub probs: usize,
    /// Number of the blocks above and on the left that have coefficients.
    pub context: usize,
}

/// Energy of each coefficient of a transform block that was already seen. The others can have any value.
pub type Energies = [u8; 32 * 32];

/// Cost of the coefficients of a transform block, up to `end` in scan order (`cost_coeffs`). Stops as soon as it is more
/// than `limit`.
pub fn block_cost(
    costs: &TokenCosts,
    coding: &Coding,
    levels: &[i16],
    end: usize,
    limit: i32,
    energies: &mut Energies,
) -> i32 {
    // One slice, for a single check of its length for each coefficient.
    let costs = &costs[coding.probs * SET_COSTS..][..36 * SET_COSTS];
    let end_cost = |set: usize| costs[set * SET_COSTS + usize::from(END_OF_BLOCK)];
    if end == 0 {
        return end_cost(coding.context);
    }
    let extra = extra_costs();
    let order = order(coding.tx_size, coding.tx_type);
    let levels = &levels[..order.len()];
    let mut start = coding.context * SET_COSTS;
    let mut cost = 0;
    // It takes less time to compare with the limit now and then.
    for (i, positions) in order[..end].chunks(16).enumerate() {
        for (j, position) in positions.iter().enumerate() {
            if i + j > 0 {
                start += position.set(energies) * SET_COSTS;
            }
            let index = usize::from(position.index);
            let level = levels[index];
            let (extra_cost, value) = match extra.small.get((i32::from(level) + SMALL_VALUES as i32 - 1) as usize) {
                Some(&(cost, value)) => (i32::from(cost), value),
                None => {
                    let bits = usize::from(level.unsigned_abs()) - SMALL_VALUES;
                    let cost = i32::from(extra.low[bits & 255]) + i32::from(extra.high[(bits >> 8) & 255]);
                    (cost, Value::LARGE)
                }
            };
            cost += extra_cost + costs[start + usize::from(value.token)];
            start = usize::from(value.token == ZERO) * TOKEN_COSTS;
            energies[index & 1023] = value.energy;
        }
        if cost > limit {
            return cost;
        }
    }
    if let Some(position) = order.get(end) {
        cost += end_cost(position.set(energies));
    }
    cost
}

/// How often each token was used with each set of probabilities.
#[derive(Clone, Debug)]
pub struct TokenCounts {
    pub tokens: Vec<[u32; TOKENS]>,
    /// How often an end of block could have been there.
    pub end_checks: Vec<u32>,
}

impl Default for TokenCounts {
    fn default() -> Self {
        TokenCounts {
            tokens: vec![[0; TOKENS]; PROB_SETS],
            end_checks: vec![0; PROB_SETS],
        }
    }
}

impl TokenCounts {
    pub fn clear(&mut self) {
        self.tokens.fill([0; TOKENS]);
        self.end_checks.fill(0);
    }

    /// Adds the counts of other tiles.
    pub fn add(&mut self, other: &Self) {
        for (counts, others) in self.tokens.iter_mut().zip(&other.tokens) {
            for (count, other) in counts.iter_mut().zip(others) {
                *count += other;
            }
        }
        for (count, other) in self.end_checks.iter_mut().zip(&other.end_checks) {
            *count += other;
        }
    }
}

/// Appends the tokens of a transform block whose last coefficient is before `end`.
pub fn tokenize(
    tokens: &mut Vec<Token>,
    counts: &mut TokenCounts,
    coding: &Coding,
    levels: &[i16],
    end: usize,
    energies: &mut Energies,
) {
    let order = order(coding.tx_size, coding.tx_type);
    let mut set = coding.probs + coding.context;
    let mut after_zero = false;
    let levels = &levels[..order.len()];
    // The length is known, so there is a single check of the capacity.
    tokens.extend(order[..end].iter().enumerate().map(|(i, position)| {
        let index = usize::from(position.index);
        if i > 0 {
            set = coding.probs + position.set(energies);
        }
        let level = levels[index];
        let magnitude = level.unsigned_abs();
        let Value { token, energy } = Value::of(magnitude);
        if !after_zero {
            counts.end_checks[set] += 1;
        }
        counts.tokens[set][usize::from(token)] += 1;
        let base = EXTRA_BITS[usize::from(token)].2;
        after_zero = token == ZERO;
        energies[index & 1023] = energy;
        Token {
            probs: set as u16,
            extra: ((magnitude - base) << 1) | u16::from(level < 0),
            token,
        }
    }));
    if let Some(position) = order.get(end) {
        if end > 0 {
            set = coding.probs + position.set(energies);
        }
        counts.end_checks[set] += 1;
        counts.tokens[set][usize::from(END_OF_BLOCK)] += 1;
        tokens.push(Token {
            probs: set as u16,
            extra: 0,
            token: END_OF_BLOCK,
        });
    }
}

/// The probabilities of all the sets, ready for writing.
pub struct TokenProbs(Vec<[u8; 11]>);

impl TokenProbs {
    pub fn new(probs: &CoefProbs) -> Self {
        let set = |set| {
            if set % 6 < contexts(set / 6 % 6) {
                all_probs(coef_probs(probs, set))
            } else {
                [0; 11]
            }
        };
        TokenProbs((0..PROB_SETS).map(set).collect())
    }

    /// Writes the tokens of a prediction block, up to its separator.
    pub fn write_block(&self, encoder: &mut BoolEncoder, tokens: &mut std::slice::Iter<'_, Token>) {
        // The compiler only keeps a local variable in registers.
        let mut local = std::mem::take(encoder);
        self.write_tokens(&mut local, tokens);
        *encoder = local;
    }

    #[inline(always)]
    fn write_tokens(&self, encoder: &mut BoolEncoder, tokens: &mut std::slice::Iter<'_, Token>) {
        let mut after_zero = false;
        for token in tokens {
            if token.token == SEPARATOR {
                return;
            }
            let probs = &self.0[usize::from(token.probs)];
            if !after_zero {
                encoder.write(token.token != END_OF_BLOCK, probs[0]);
            }
            after_zero = token.token == ZERO;
            match token.token {
                END_OF_BLOCK => {}
                ZERO => encoder.write(false, probs[1]),
                _ => {
                    encoder.write(true, probs[1]);
                    write_value(encoder, probs, token);
                }
            }
        }
    }
}

#[inline(always)]
fn write_value(encoder: &mut BoolEncoder, probs: &[u8; 11], token: &Token) {
    encoder.write(token.token != ONE, probs[2]);
    if token.token >= CATEGORY_1 {
        encoder.write(true, probs[3]);
        let category = token.token - CATEGORY_1;
        encoder.write(category >= 2, probs[6]);
        if category < 2 {
            encoder.write(category == 1, probs[7]);
        } else {
            encoder.write(category >= 4, probs[8]);
            encoder.write(category % 2 == 1, probs[if category >= 4 { 10 } else { 9 }]);
        }
        let probs = CAT_PROBS[usize::from(category) + 1];
        for (i, &prob) in probs.iter().rev().enumerate().rev() {
            encoder.write((token.extra >> (i + 1)) & 1 != 0, prob);
        }
    } else if token.token >= TWO {
        encoder.write(false, probs[3]);
        encoder.write(token.token != TWO, probs[4]);
        if token.token != TWO {
            encoder.write(token.token != TWO + 1, probs[5]);
        }
    }
    encoder.write_bit(token.extra & 1 != 0);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::boolcoder::BoolDecoder;
    use crate::codec::probs::FrameContext;
    use crate::codec::tables::scan;

    #[test]
    fn tokens_can_be_read_back() {
        let probs = FrameContext::default().coef;
        let mut levels = vec![0i16; 1024];
        for (i, value) in [3, -1, 0, 0, 900, -17, 2, 0, 0, 0, 5, -70, 1, 7000]
            .into_iter()
            .enumerate()
        {
            levels[usize::from(scan(3, 0)[i])] = value;
        }
        let coding = Coding {
            tx_size: 3,
            tx_type: 0,
            probs: prob_set(3, 0, true),
            context: 1,
        };
        let (mut tokens, mut counts) = (Vec::new(), TokenCounts::default());
        tokenize(&mut tokens, &mut counts, &coding, &levels, 14, &mut [9; 1024]);
        let mut encoder = BoolEncoder::new(Vec::new());
        TokenProbs::new(&probs).write_block(&mut encoder, &mut tokens.iter());
        let data = encoder.finish().expect("there is enough memory");

        let mut decoder = BoolDecoder::new(&data).expect("the marker bit is there");
        let mut after_zero = false;
        for token in &tokens {
            let nodes = all_probs(coef_probs(&probs, usize::from(token.probs)));
            let mut node = if after_zero { 2 } else { 0 };
            let read = loop {
                let next = TOKEN_TREE[node + usize::from(decoder.read_bool(nodes[node / 2]))];
                if next <= 0 {
                    break next.unsigned_abs();
                }
                node = next as usize;
            };
            assert_eq!(read, token.token);
            after_zero = read == ZERO;
            if read != ZERO && read != END_OF_BLOCK {
                let mut extra = 0;
                for &prob in CAT_PROBS[usize::from(EXTRA_BITS[usize::from(read)].0)] {
                    extra = extra * 2 + u16::from(decoder.read_bool(prob));
                }
                extra = extra * 2 + u16::from(decoder.read_bool(128));
                assert_eq!(extra, token.extra);
            }
        }
        assert_eq!(counts.tokens.iter().flatten().sum::<u32>(), 15);
    }

    #[test]
    fn contexts_come_from_coefficients_that_were_seen() {
        for tx in 0..16 {
            let mut seen = [false; 1024];
            for (i, position) in order(tx / 4, tx % 4).iter().enumerate() {
                let (a, b) = position.neighbors;
                assert!(i == 0 || (seen[usize::from(a)] && seen[usize::from(b)]));
                seen[usize::from(position.index)] = true;
            }
        }
    }

    /// Values from the tables of libvpx.
    #[test]
    fn costs_of_extra_bits() {
        let costs = extra_costs();
        let small: [u16; SMALL_VALUES] = std::array::from_fn(|value| costs.small[SMALL_VALUES - 1 + value].0);
        let costs_of_both_signs = costs.small.iter().map(|&(cost, _)| cost);
        assert!(costs_of_both_signs.clone().eq(costs_of_both_signs.rev()));
        assert_eq!(
            small[..12],
            [0, 512, 512, 512, 512, 864, 1229, 1256, 1453, 1696, 1893, 1652]
        );
        assert_eq!(small[66], 3773);
        assert_eq!((costs.low[0], costs.low[255]), (3378, 6982));
        assert_eq!((costs.high[0], costs.high[1], costs.high[63]), (88, 2251, 18684));
    }
}
