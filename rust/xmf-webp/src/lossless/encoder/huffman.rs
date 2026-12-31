//! Codes of the symbols.

use super::bit_writer::BitWriter;
use crate::error::OutOfMemory;
use crate::lossless::{CODE_LENGTH_ORDER, LITERALS, MAX_CODE_LEN};

/// Number of symbols of the code of the code lengths.
const CODE_LENGTHS: usize = CODE_LENGTH_ORDER.len();
/// Longest code of a code length.
const MAX_CODE_LENGTH_LEN: u32 = 7;

/// Code of a symbol, and its length in the high bits.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Code(u32);

impl Code {
    #[inline]
    pub(super) fn bits(self) -> u32 {
        self.0 & 0xffff
    }

    #[inline]
    pub(super) fn len(self) -> u32 {
        self.0 >> 16
    }
}

/// How the lengths of codes are stored: a symbol, and the value of the bits that follow it.
#[derive(Debug, Clone, Copy)]
struct Token {
    symbol: u8,
    extra: u8,
}

/// Symbols that repeat a length. The other ones are lengths.
const REPEAT: u8 = 16;
const SHORT_ZEROS: u8 = 17;
const LONG_ZEROS: u8 = 18;

impl Token {
    fn extra_len(self) -> u32 {
        match self.symbol {
            REPEAT => 2,
            SHORT_ZEROS => 3,
            LONG_ZEROS => 7,
            _ => 0,
        }
    }
}

/// Creates codes. This has the memory that it needs.
#[derive(Debug, Default)]
pub(super) struct CodeBuilder {
    is_good_run: Vec<bool>,
    /// Counts in the high bits, and symbols in the low ones.
    leaves: Vec<u64>,
    /// Counts of the nodes that are not leaves.
    nodes: Vec<u32>,
    /// Parents of the leaves, then of the nodes. Then their depths.
    parents: Vec<u16>,
    lens: Vec<u8>,
    tokens: Vec<Token>,
}

impl CodeBuilder {
    /// Creates the code of symbols from their counts, which this changes.
    pub(super) fn build(&mut self, counts: &mut [u32], codes: &mut [Code]) {
        self.build_with_limit(counts, codes, MAX_CODE_LEN as u32);
    }

    fn build_with_limit(&mut self, counts: &mut [u32], codes: &mut [Code], max_len: u32) {
        self.smooth(counts);
        self.find_lens(counts, max_len);
        assign_codes(&self.lens, codes);
    }

    /// Makes close counts the same, so that the lengths of the codes have longer runs.
    fn smooth(&mut self, counts: &mut [u32]) {
        let len = counts.iter().rposition(|&count| count != 0).map_or(0, |last| last + 1);
        let counts = &mut counts[..len];
        if counts.is_empty() {
            return;
        }
        // Runs that are already good stay.
        self.is_good_run.clear();
        for run in runs(counts, |a, b| a == b) {
            let is_good = run.len() >= if run[0] == 0 { 5 } else { 7 };
            self.is_good_run.extend(run.iter().map(|_| is_good));
        }

        let is_good = &self.is_good_run;
        let (mut run_len, mut sum) = (0, 0);
        let mut limit = counts[0];
        for i in 0..=len {
            if i == len || is_good[i] || i > 0 && is_good[i - 1] || counts[i].abs_diff(limit) >= 4 {
                if run_len >= 4 || run_len >= 3 && sum == 0 {
                    let mean = if sum == 0 {
                        0
                    } else {
                        ((sum + run_len / 2) / run_len).max(1)
                    };
                    counts[i - run_len as usize..i].fill(mean);
                }
                (run_len, sum) = (0, 0);
                limit = match counts.get(i..) {
                    Some([a, b, c, d, ..]) => (a + b + c + d + 2) / 4,
                    Some([first, ..]) => *first,
                    _ => 0,
                };
            }
            run_len += 1;
            if i < len {
                sum += counts[i];
                if run_len >= 4 {
                    limit = (sum + run_len / 2) / run_len;
                }
            }
        }
    }

    /// Finds the lengths of the codes.
    fn find_lens(&mut self, counts: &[u32], max_len: u32) {
        self.lens.clear();
        self.lens.resize(counts.len(), 0);
        let mut min_count = 1;
        loop {
            // The smallest counts first. For the same count, the last symbol first.
            self.leaves.clear();
            for (symbol, &count) in counts.iter().enumerate() {
                if count != 0 {
                    self.leaves
                        .push(u64::from(count.max(min_count)) << 16 | (0xffff - symbol as u64));
                }
            }
            let leaves = &mut self.leaves;
            leaves.sort_unstable();
            let count = leaves.len();
            if count <= 1 {
                if let Some(leaf) = leaves.first() {
                    self.lens[symbol_of(*leaf)] = 1;
                }
                return;
            }

            // Join the two smallest counts, until there is one node. The counts of the nodes are sorted.
            let nodes = &mut self.nodes;
            nodes.clear();
            self.parents.clear();
            self.parents.resize(2 * count - 1, 0);
            let (mut next_leaf, mut next_node) = (0, 0);
            while nodes.len() < count - 1 {
                let mut sum = 0;
                for _ in 0..2 {
                    let leaf_count = leaves.get(next_leaf).map(|leaf| (leaf >> 16) as u32);
                    let child = match (leaf_count, nodes.get(next_node)) {
                        (Some(leaf_count), node) if node.map_or(true, |&node| leaf_count <= node) => {
                            sum += leaf_count;
                            next_leaf += 1;
                            next_leaf - 1
                        }
                        (_, node) => {
                            sum += node.copied().unwrap_or(0);
                            next_node += 1;
                            count + next_node - 1
                        }
                    };
                    self.parents[child] = (count + nodes.len()) as u16;
                }
                nodes.push(sum);
            }

            // The parent of a node is after it.
            let depths = &mut self.parents;
            let root = depths.len() - 1;
            depths[root] = 0;
            for child in (0..root).rev() {
                depths[child] = depths[usize::from(depths[child])] + 1;
            }
            let mut longest = 0;
            for (&leaf, &depth) in leaves.iter().zip(depths.iter()) {
                self.lens[symbol_of(leaf)] = depth as u8;
                longest = longest.max(depth);
            }
            if u32::from(longest) <= max_len {
                return;
            }
            // Rare symbols need shorter codes.
            min_count *= 2;
        }
    }

    /// Writes the lengths of the codes of symbols. Then a symbol that is the only one has an empty code.
    pub(super) fn write(&mut self, codes: &mut [Code], writer: &mut BitWriter) -> Result<(), OutOfMemory> {
        writer.reserve(2 * codes.len() + 32)?;
        let mut used = codes.iter().enumerate().filter(|(_, code)| code.len() != 0);
        let first = used.next().map(|(symbol, _)| symbol);
        let second = used.next().map(|(symbol, _)| symbol);
        let is_short = used.next().is_none() && first.max(second).map_or(true, |symbol| symbol < LITERALS);
        match (first, second) {
            (None, _) => writer.put(0x01, 4),
            (Some(first), second) if is_short => {
                writer.put(1, 1);
                writer.put(u32::from(second.is_some()), 1);
                if first <= 1 {
                    writer.put((first as u32) << 1, 2);
                } else {
                    writer.put((first as u32) << 1 | 1, 9);
                }
                if let Some(second) = second {
                    writer.put(second as u32, 8);
                }
            }
            _ => self.write_lens(codes, writer),
        }
        if second.is_none() {
            codes.fill(Code::default());
        }
        Ok(())
    }

    fn write_lens(&mut self, codes: &[Code], writer: &mut BitWriter) {
        writer.put(0, 1);
        let mut tokens = core::mem::take(&mut self.tokens);
        find_tokens(codes, &mut tokens);

        let mut counts = [0; CODE_LENGTHS];
        for token in &tokens {
            counts[usize::from(token.symbol)] += 1;
        }
        let mut token_codes = [Code::default(); CODE_LENGTHS];
        self.build_with_limit(&mut counts, &mut token_codes, MAX_CODE_LENGTH_LEN);
        let used = CODE_LENGTH_ORDER.map(|symbol| token_codes[symbol].len());
        let stored = used.iter().rposition(|&len| len != 0).map_or(0, |last| last + 1).max(4);
        writer.put(stored as u32 - 4, 4);
        for &len in &used[..stored] {
            writer.put(len, 3);
        }
        if used.iter().filter(|&&len| len != 0).count() == 1 {
            token_codes = [Code::default(); CODE_LENGTHS];
        }

        // Zeros at the end can be left out.
        let is_zeros = |token: &&Token| matches!(token.symbol, 0 | SHORT_ZEROS | LONG_ZEROS);
        let zeros = tokens.iter().rev().take_while(is_zeros);
        let zeros_len: u32 = zeros
            .clone()
            .map(|token| token_codes[usize::from(token.symbol)].len() + token.extra_len())
            .sum();
        let trimmed = tokens.len() - zeros.count();
        if trimmed > 1 && zeros_len > 12 {
            writer.put(1, 1);
            if trimmed == 2 {
                writer.put(0, 3 + 2);
            } else {
                let pairs = (trimmed as u32 - 2).ilog2() / 2 + 1;
                writer.put(pairs - 1, 3);
                writer.put(trimmed as u32 - 2, 2 * pairs);
            }
            tokens.truncate(trimmed);
        } else {
            writer.put(0, 1);
        }
        for token in &tokens {
            let code = token_codes[usize::from(token.symbol)];
            writer.put(
                code.bits() | u32::from(token.extra) << code.len(),
                code.len() + token.extra_len(),
            );
        }
        self.tokens = tokens;
    }
}

/// Splits values where two neighbors are not the same.
fn runs<T>(mut values: &[T], is_same: impl Fn(&T, &T) -> bool) -> impl Iterator<Item = &[T]> {
    core::iter::from_fn(move || {
        let first = values.first()?;
        let len = values.iter().take_while(|value| is_same(first, value)).count();
        let (run, rest) = values.split_at(len);
        values = rest;
        Some(run)
    })
}

fn symbol_of(leaf: u64) -> usize {
    0xffff - (leaf & 0xffff) as usize
}

/// Gives codes to symbols from their lengths. The bits are in the order of the file.
fn assign_codes(lens: &[u8], codes: &mut [Code]) {
    let mut counts = [0u16; MAX_CODE_LEN + 1];
    for &len in lens {
        counts[usize::from(len)] += 1;
    }
    counts[0] = 0;
    let mut next = [0u16; MAX_CODE_LEN + 1];
    for len in 1..=MAX_CODE_LEN {
        next[len] = next[len - 1].wrapping_add(counts[len - 1]) << 1;
    }
    for (code, &len) in codes.iter_mut().zip(lens) {
        *code = Code::default();
        if len > 0 {
            let next = &mut next[usize::from(len)];
            *code = Code(u32::from(next.reverse_bits() >> (16 - len)) | u32::from(len) << 16);
            *next = next.wrapping_add(1);
        }
    }
}

/// Finds the symbols that store the lengths of codes.
fn find_tokens(codes: &[Code], tokens: &mut Vec<Token>) {
    tokens.clear();
    let mut push = |symbol: u8, extra: usize| {
        tokens.push(Token {
            symbol,
            extra: extra as u8,
        });
    };
    let mut previous = 8;
    for run in runs(codes, |a, b| a.len() == b.len()) {
        let len = run[0].len() as u8;
        let mut count = run.len();
        if len == 0 {
            while count >= 3 {
                let zeros = count.min(138);
                if zeros < 11 {
                    push(SHORT_ZEROS, zeros - 3);
                } else {
                    push(LONG_ZEROS, zeros - 11);
                }
                count -= zeros;
            }
        } else {
            if len != previous {
                push(len, 0);
                count -= 1;
            }
            previous = len;
            while count >= 3 {
                let repeated = count.min(6);
                push(REPEAT, repeated - 3);
                count -= repeated;
            }
        }
        for _ in 0..count {
            push(len, 0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_have_the_longest_length_at_most() {
        // Without a limit, the last code would have 31 bits.
        let mut counts: Vec<u32> = (0..32).map(|i| 1 << i.min(28)).collect();
        let mut codes = vec![Code::default(); counts.len()];
        CodeBuilder::default().build(&mut counts, &mut codes);
        let space: u32 = codes.iter().map(|code| 1 << (15 - code.len())).sum();
        assert_eq!(space, 1 << 15);
        assert!(codes.iter().all(|code| code.len() > 0 && code.bits() < 1 << code.len()));
    }
}
