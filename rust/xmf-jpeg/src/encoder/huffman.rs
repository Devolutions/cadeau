//! Codes of the symbols, and the best ones for a picture.

use crate::encoder::entropy::{Symbols, TABLE_LEN};
use crate::tables::TableSpec;

/// Longest code of the format.
const MAX_LEN: usize = 16;

/// What to write for each symbol.
///
/// The high bits are the code, followed by zeros for the bits of the number that comes after it. The five lowest ones
/// are the number of bits of both.
pub(super) struct Codes(pub(super) [u32; 4 * TABLE_LEN]);

impl Codes {
    /// `tables` are in the order of [`Symbols`].
    pub(super) fn new(tables: &[TableSpec; 4]) -> Self {
        let mut codes = [0; 4 * TABLE_LEN];
        for (codes, table) in codes.chunks_exact_mut(TABLE_LEN).zip(tables) {
            let mut code = 0;
            let mut symbols = table.symbols.iter();
            for (len, &count) in (1..).zip(&table.counts) {
                for &symbol in symbols.by_ref().take(count.into()) {
                    let size = u32::from(symbol & 15);
                    codes[usize::from(symbol)] = code << (size + 5) | (len + size);
                    code += 1;
                }
                code <<= 1;
            }
        }
        Self(codes)
    }
}

/// Returns the tables that give the shortest file, almost: as libjpeg, with the method of section K.2 of the standard.
pub(super) fn best_tables(symbols: &Symbols) -> [TableSpec; 4] {
    core::array::from_fn(|i| best_table(&symbols.counts()[i * TABLE_LEN..][..TABLE_LEN]))
}

fn best_table(counts: &[u64]) -> TableSpec {
    /// Count of what is already in another tree.
    const MERGED: u64 = u64::MAX;

    // The last symbol is not a real one: it takes the code that only has ones, which files cannot use.
    let mut trees: Vec<(u64, usize)> = counts
        .iter()
        .copied()
        .zip(0..)
        .filter(|&(count, _)| count != 0)
        .collect();
    trees.push((1, TABLE_LEN));

    let mut lens = [0; TABLE_LEN + 1];
    // The next symbol of the same tree.
    let mut next = [None; TABLE_LEN + 1];
    loop {
        // The two rarest trees, and the last ones of those.
        let (mut first, mut second) = ((MERGED - 1, None), (MERGED - 1, None));
        for (i, &(count, _)) in trees.iter().enumerate() {
            if count <= first.0 {
                second = first;
                first = (count, Some(i));
            } else if count <= second.0 {
                second = (count, Some(i));
            }
        }
        let (Some(a), Some(b)) = (first.1, second.1) else {
            break;
        };
        trees[a].0 += trees[b].0;
        trees[b].0 = MERGED;

        let mut last = a;
        lens[last] += 1;
        while let Some(symbol) = next[last] {
            last = symbol;
            lens[last] += 1;
        }
        next[last] = Some(b);
        let mut symbol = Some(b);
        while let Some(i) = symbol {
            lens[i] += 1;
            symbol = next[i];
        }
    }

    let mut len_counts = [0; TABLE_LEN + 1];
    for &len in &lens[..trees.len()] {
        len_counts[len] += 1;
    }
    // Two codes that are too long leave their place to one, and the other one shares the place of a shorter code.
    for len in (MAX_LEN + 1..=TABLE_LEN).rev() {
        while len_counts[len] > 0 {
            let shorter = (1..len - 1).rev().find(|&len| len_counts[len] != 0).unwrap_or(1);
            len_counts[len] -= 2;
            len_counts[len - 1] += 1;
            len_counts[shorter + 1] += 2;
            len_counts[shorter] -= 1;
        }
    }
    if let Some(count) = len_counts.iter_mut().rev().find(|count| **count != 0) {
        *count -= 1;
    }

    // The order of the symbols is that of the lengths before the changes.
    let mut order: Vec<(usize, usize)> = lens.iter().copied().zip(trees.iter().map(|tree| tree.1)).collect();
    order.pop();
    order.sort_by_key(|&(len, _)| len);
    let mut table = TableSpec {
        counts: [0; MAX_LEN],
        symbols: [0; 256],
    };
    for (count, &len_count) in table.counts.iter_mut().zip(&len_counts[1..]) {
        *count = len_count as u8;
    }
    for (symbol, (_, value)) in table.symbols.iter_mut().zip(order) {
        *symbol = value as u8;
    }
    table
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kraft_sum(table: &TableSpec) -> u32 {
        (1..)
            .zip(&table.counts)
            .map(|(len, &count)| u32::from(count) << (16 - len))
            .sum()
    }

    #[test]
    fn rare_symbols_have_longer_codes() {
        let mut counts = [0; TABLE_LEN];
        for (count, value) in counts.iter_mut().step_by(3).zip([5, 1, 100, 20]) {
            *count = value;
        }
        let table = best_table(&counts);
        assert_eq!(table.counts[..5], [1, 1, 1, 1, 0]);
        assert_eq!(table.symbols[..5], [6, 9, 0, 3, 0]);
    }

    #[test]
    fn one_symbol_has_a_code() {
        let mut counts = [0; TABLE_LEN];
        counts[7] = 1000;
        let table = best_table(&counts);
        assert_eq!((table.counts[0], table.symbols[0]), (1, 7));
        assert_eq!(kraft_sum(&table), 1 << 15);
    }

    #[test]
    fn codes_are_never_too_long() {
        // Such numbers give the longest codes.
        for len in 1..=90 {
            let mut counts = [0; TABLE_LEN];
            let (mut a, mut b) = (1, 1);
            for count in &mut counts[..len] {
                *count = a;
                (a, b) = (b, a + b);
            }
            let table = best_table(&counts);
            assert_eq!(table.counts.iter().map(|&count| usize::from(count)).sum::<usize>(), len);
            assert!(kraft_sum(&table) < 1 << 16);
            assert!(table.symbols[..len].iter().all(|&symbol| usize::from(symbol) < len));
        }
    }
}
