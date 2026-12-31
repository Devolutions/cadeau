//! Estimates of the numbers of bits that codes use.
//!
//! The costs are in bits, with [`PRECISION`] bits after the point.

use super::log::{div_round, log2, times_log2, PRECISION};
use super::references::MAX_CACHE_BITS;
use super::simd::{change_mask, used_mask};
use crate::lossless::{LENGTH_PREFIXES, LITERALS};

/// The histogram of the values that were already chosen, with what its entropy depends on.
#[derive(Debug, Clone)]
pub(super) struct Total {
    counts: [u32; 256],
    /// The products of the counts and their logarithms.
    products: [u64; 256],
    sum: u32,
    sum_of_products: u64,
}

impl Total {
    pub(super) fn new() -> Self {
        Self {
            counts: [0; 256],
            products: [0; 256],
            sum: 0,
            sum_of_products: 0,
        }
    }

    pub(super) fn add(&mut self, counts: &[u32; 256]) {
        for_each_used(counts, |value, count| {
            let count = self.counts[value] + count;
            let product = times_log2(count);
            self.sum_of_products = self.sum_of_products.wrapping_add(product) - self.products[value];
            self.products[value] = product;
            self.counts[value] = count;
        });
        self.sum = self.counts.iter().sum();
    }

    pub(super) fn entropy(&self) -> i64 {
        times_log2(self.sum).wrapping_sub(self.sum_of_products) as i64
    }

    /// Entropy of the sum of this histogram and another one, plus the one of the other one.
    pub(super) fn entropy_with(&self, counts: &[u32; 256]) -> i64 {
        let mut products = self.sum_of_products;
        let mut sum = 0;
        for_each_used(counts, |value, count| {
            sum += count;
            products += times_log2(count) + times_log2(count + self.counts[value]) - self.products[value];
        });
        (times_log2(sum) + times_log2(sum + self.sum)).wrapping_sub(products) as i64
    }
}

/// Calls a function with the values that are used, and their counts.
#[inline(always)]
fn for_each_used(counts: &[u32; 256], mut function: impl FnMut(usize, u32)) {
    for (first, counts) in (0..256).step_by(8).zip(counts.chunks_exact(8)) {
        let mut used = used_mask(counts);
        while used != 0 {
            let i = used.trailing_zeros() as usize;
            used &= used - 1;
            function(first + i, counts[i & 7]);
        }
    }
}

pub(super) fn entropy(counts: &[u32]) -> i64 {
    let products = counts.iter().map(|&count| times_log2(count)).sum();
    times_log2(counts.iter().sum()).wrapping_sub(products) as i64
}

/// What the cost of a histogram depends on.
#[derive(Debug, Default)]
struct Statistics {
    products: u64,
    sum: u32,
    max: u32,
    nonzeros: u32,
    last_symbol: u16,
}

impl Statistics {
    #[inline]
    fn add_equal(&mut self, count: u32, symbol: usize, repeat: u32) {
        self.sum += count * repeat;
        self.nonzeros += repeat;
        self.last_symbol = symbol as u16;
        self.products += times_log2(count) * u64::from(repeat);
        self.max = self.max.max(count);
    }

    /// Cost of the symbols. A code cannot reach the entropy when it has few symbols.
    fn cost(&self) -> u64 {
        let entropy = times_log2(self.sum).wrapping_sub(self.products);
        let mix = match self.nonzeros {
            0 | 1 => return 0,
            2 => {
                let cost = (99 * (u64::from(self.sum) << PRECISION)).wrapping_add(entropy);
                return div_round(cost as i64, 100) as u64;
            }
            3 => 950,
            4 => 700,
            _ => 627,
        };
        let limit = u64::from(2 * self.sum - self.max) << PRECISION;
        let limit = (mix * limit).wrapping_add((1000 - mix) * entropy);
        entropy.max(div_round(limit as i64, 1000) as u64)
    }
}

/// Cost of the symbols of a histogram, without the one of the code.
pub(super) fn symbols_cost(counts: &[u32]) -> u64 {
    let mut statistics = Statistics::default();
    for (symbol, &count) in counts.iter().enumerate() {
        if count != 0 {
            statistics.add_equal(count, symbol, 1);
        }
    }
    statistics.cost()
}

/// Cost of a histogram.
#[derive(Debug, Clone, Copy)]
pub(super) struct Cost {
    pub(super) cost: u64,
    /// The only symbol that is used.
    pub(super) single_symbol: Option<u16>,
    pub(super) is_used: bool,
}

/// Largest number of symbols of a component. This is a multiple of 8.
const MAX_SYMBOLS: usize = LITERALS + LENGTH_PREFIXES + (1 << MAX_CACHE_BITS);

/// Cost of the symbols and of their code, from `len` counts that follow a copy of the first one.
fn cost_of(counts: &mut [u32; MAX_SYMBOLS + 1], len: usize) -> Cost {
    // Nothing changes after the last count, so that whole groups can be compared.
    let padded_len = len.next_multiple_of(8);
    let last = counts[len];
    counts[len + 1..=padded_len].fill(last);
    let counts = &counts[..=padded_len];
    let mut statistics = Statistics::default();
    // For zeros, then for other counts: number of long runs, then of symbols in short runs and in long ones.
    let mut runs = [[0u32; 3]; 2];
    let mut end_run = |count: u32, start: usize, end: usize| {
        let run_len = (end - start) as u32;
        if count != 0 {
            statistics.add_equal(count, start, run_len);
        }
        let runs = &mut runs[usize::from(count != 0)];
        if run_len > 3 {
            runs[0] += 1;
            runs[2] += run_len;
        } else {
            runs[1] += run_len;
        }
    };
    let mut start = 0;
    for first in (0..padded_len).step_by(8) {
        let mut changes = change_mask(&counts[first..first + 9]);
        while changes != 0 {
            let symbol = first + changes.trailing_zeros() as usize;
            changes &= changes - 1;
            end_run(counts[symbol], start, symbol);
            start = symbol;
        }
    }
    end_run(counts[len], start, len);

    // The lengths of the code of the code lengths, with a small bias.
    let base = (3 * super::super::CODE_LENGTH_ORDER.len() as u64) << PRECISION;
    let base = base - div_round(91 << PRECISION, 10) as u64;
    let [zeros, others] = runs;
    let code =
        zeros[0] * 1600 + zeros[2] * 240 + others[0] * 2640 + others[2] * 720 + zeros[1] * 1840 + others[1] * 3360;
    Cost {
        cost: statistics
            .cost()
            .wrapping_add(base + (u64::from(code) << (PRECISION - 10))),
        single_symbol: (statistics.nonzeros == 1).then_some(statistics.last_symbol),
        is_used: statistics.nonzeros != 0,
    }
}

/// Cost of the symbols of a histogram and of their code.
pub(super) fn cost(counts: &[u32]) -> Cost {
    let mut copy = [0; MAX_SYMBOLS + 1];
    copy[0] = counts[0];
    copy[1..=counts.len()].copy_from_slice(counts);
    cost_of(&mut copy, counts.len())
}

/// Same as [`cost`], for the sum of two histograms.
pub(super) fn combined_cost(x: &[u32], y: &[u32]) -> u64 {
    let mut sums = [0; MAX_SYMBOLS + 1];
    sums[0] = x[0] + y[0];
    for (sum, (x, y)) in sums[1..].iter_mut().zip(x.iter().zip(y)) {
        *sum = x + y;
    }
    cost_of(&mut sums, x.len()).cost
}

/// Number of bits that follow the prefixes of lengths or distances.
pub(super) fn extra_bits(counts: &[u32]) -> u64 {
    let bits = |pair: usize| pair.saturating_sub(1) as u32;
    let pairs = counts.chunks_exact(2).enumerate();
    u64::from(pairs.map(|(i, pair)| bits(i) * (pair[0] + pair[1])).sum::<u32>())
}

/// Costs of the symbols of a histogram.
pub(super) fn symbol_costs(counts: &[u32], costs: &mut [u32]) {
    if counts.iter().filter(|&&count| count != 0).count() <= 1 {
        costs.fill(0);
        return;
    }
    let log_of_sum = log2(counts.iter().sum());
    for (cost, &count) in costs.iter_mut().zip(counts) {
        *cost = log_of_sum.wrapping_sub(log2(count));
    }
}
