//! Histograms of the symbols of the tiles, and groups of tiles that share their codes.

use core::ops::Range;

use super::entropy::{combined_cost, cost, extra_bits};
use super::log::{div_round, PRECISION};
use super::references::{prefix, Reference};
use crate::error::OutOfMemory;
use crate::lossless::{tiles, DISTANCE_PREFIXES, LENGTH_PREFIXES, LITERALS};
use crate::memory;

/// Number of codes of a group.
pub(super) const COMPONENTS: usize = 5;

/// The components, in the order in which their codes are stored.
pub(super) const GREEN: usize = 0;
pub(super) const RED: usize = 1;
pub(super) const BLUE: usize = 2;
pub(super) const ALPHA: usize = 3;
pub(super) const DISTANCE: usize = 4;

/// Position of the first symbol of each component. The green one is the last one because its size is not always the same.
const STARTS: [usize; COMPONENTS] = {
    let distance = 3 * LITERALS;
    [distance + DISTANCE_PREFIXES, 0, LITERALS, 2 * LITERALS, distance]
};

/// Range of the symbols of a component, in histograms with `len` symbols.
#[inline]
pub(super) fn symbols(component: usize, len: usize) -> Range<usize> {
    let start = STARTS[component];
    let count = match component {
        GREEN => return start..len,
        DISTANCE => DISTANCE_PREFIXES,
        _ => LITERALS,
    };
    start..start + count
}

/// Number of symbols of all components.
pub(super) fn symbols_len(cache_bits: u32) -> usize {
    let cached = if cache_bits > 0 { 1 << cache_bits } else { 0 };
    STARTS[GREEN] + LITERALS + LENGTH_PREFIXES + cached
}

/// What is known about the counts of a histogram.
#[derive(Debug, Clone, Copy, Default)]
struct Summary {
    cost: u64,
    costs: [u64; COMPONENTS],
    /// For the components with only one symbol.
    single_symbols: [Option<u16>; COMPONENTS],
    is_used: [bool; COMPONENTS],
    /// Histograms with similar costs have the same one.
    bin: u8,
}

/// Histograms with the same number of symbols.
#[derive(Debug)]
pub(super) struct Histograms {
    counts: Vec<u32>,
    /// Number of symbols of a histogram.
    len: usize,
}

impl Histograms {
    pub(super) fn new(count: usize, cache_bits: u32) -> Result<Self, OutOfMemory> {
        let len = symbols_len(cache_bits);
        Ok(Self {
            counts: memory::zeros(count * len)?,
            len,
        })
    }

    /// The histogram of all references.
    pub(super) fn of(references: &[Reference], cache_bits: u32) -> Result<Self, OutOfMemory> {
        let mut histograms = Self::new(1, cache_bits)?;
        for &reference in references {
            histograms.add(0, reference);
        }
        Ok(histograms)
    }

    /// Same as [`of`](Self::of), for references whose distances are not codes yet.
    pub(super) fn of_distances(references: &[Reference], cache_bits: u32, width: usize) -> Result<Self, OutOfMemory> {
        let mut histograms = Self::new(1, cache_bits)?;
        for &reference in references {
            histograms.add(0, reference.with_distance_code(width));
        }
        Ok(histograms)
    }

    /// Number of symbols of each histogram.
    pub(super) fn symbols_len(&self) -> usize {
        self.len
    }

    pub(super) fn iter_mut(&mut self) -> impl Iterator<Item = &mut [u32]> {
        self.counts.chunks_exact_mut(self.len)
    }

    fn get(&self, index: usize) -> &[u32] {
        &self.counts[index * self.len..][..self.len]
    }

    pub(super) fn get_mut(&mut self, index: usize) -> &mut [u32] {
        &mut self.counts[index * self.len..][..self.len]
    }

    pub(super) fn component(&self, index: usize, component: usize) -> &[u32] {
        &self.get(index)[symbols(component, self.len)]
    }

    #[inline]
    fn add(&mut self, index: usize, reference: Reference) {
        let counts = self.get_mut(index);
        match reference {
            Reference::Literal(argb) => {
                let [blue, green, red, alpha] = argb.to_le_bytes().map(usize::from);
                counts[STARTS[BLUE] + blue] += 1;
                counts[STARTS[GREEN] + green] += 1;
                counts[STARTS[RED] + red] += 1;
                counts[STARTS[ALPHA] + alpha] += 1;
            }
            Reference::Cached(index) => {
                counts[STARTS[GREEN] + LITERALS + LENGTH_PREFIXES + usize::from(index)] += 1;
            }
            Reference::Copy { len, distance } => {
                counts[STARTS[GREEN] + LITERALS + prefix(u32::from(len)).0 as usize] += 1;
                counts[STARTS[DISTANCE] + prefix(distance).0 as usize] += 1;
            }
        }
    }

    /// Cost of the first histogram.
    pub(super) fn cost(&self) -> u64 {
        let costs = (0..COMPONENTS).map(|component| cost(self.component(0, component)).cost);
        let lengths = &self.component(0, GREEN)[LITERALS..LITERALS + LENGTH_PREFIXES];
        let extra = extra_bits(lengths) + extra_bits(self.component(0, DISTANCE));
        costs.sum::<u64>() + (extra << PRECISION)
    }

    fn summary(&self, index: usize) -> Summary {
        let mut summary = Summary::default();
        for component in 0..COMPONENTS {
            let cost = cost(self.component(index, component));
            summary.costs[component] = cost.cost;
            summary.single_symbols[component] = cost.single_symbol;
            summary.is_used[component] = cost.is_used;
        }
        summary.cost = summary.costs.iter().sum();
        summary
    }
}

/// Histograms that are merged step by step.
struct Clusters {
    histograms: Histograms,
    summaries: Vec<Summary>,
    /// The histograms that are left.
    order: Vec<u16>,
}

/// Cost of two histograms together.
#[derive(Debug, Clone, Copy)]
struct Merger {
    cost: u64,
    costs: [u64; COMPONENTS],
}

impl Merger {
    /// Returns `None` if the cost is not less than `limit`.
    fn new(a: (&Histograms, usize, &Summary), b: (&Histograms, usize, &Summary), limit: i64) -> Option<Self> {
        let limit = u64::try_from(limit).ok().filter(|&limit| limit > 0)?;
        let mut merger = Self {
            cost: 0,
            costs: [0; COMPONENTS],
        };
        let ((a_histograms, a_index, a), (b_histograms, b_index, b)) = (a, b);
        for component in 0..COMPONENTS {
            let is_same_symbol =
                a.single_symbols[component].is_some() && a.single_symbols[component] == b.single_symbols[component];
            let cost = if !a.is_used[component] {
                b.costs[component]
            } else if is_same_symbol || !b.is_used[component] {
                a.costs[component]
            } else {
                combined_cost(
                    a_histograms.component(a_index, component),
                    b_histograms.component(b_index, component),
                )
            };
            merger.costs[component] = cost;
            merger.cost += cost;
            if merger.cost >= limit {
                return None;
            }
        }
        Some(merger)
    }
}

/// Adds the counts of a histogram to another one.
fn add_counts(to: &mut [u32], to_summary: &mut Summary, from: &[u32], from_summary: &Summary) {
    for component in 0..COMPONENTS {
        if from_summary.is_used[component] {
            let symbols = symbols(component, to.len());
            let (to, from) = (&mut to[symbols.clone()], &from[symbols]);
            if to_summary.is_used[component] {
                for (to, from) in to.iter_mut().zip(from) {
                    *to += from;
                }
            } else {
                to.copy_from_slice(from);
            }
            to_summary.is_used[component] = true;
        }
        if to_summary.single_symbols[component] != from_summary.single_symbols[component] {
            to_summary.single_symbols[component] = None;
        }
    }
}

/// A sum that is at most the largest number.
fn saturating_sum(cost: u64, limit: i64) -> i64 {
    limit.saturating_add(cost as i64)
}

/// Number of parts of the range of the costs of a component.
const PARTS: usize = 4;

impl Clusters {
    fn len(&self) -> usize {
        self.order.len()
    }

    fn summary(&self, position: usize) -> &Summary {
        &self.summaries[usize::from(self.order[position])]
    }

    fn parts(&self, position: usize) -> (&Histograms, usize, &Summary) {
        (
            &self.histograms,
            usize::from(self.order[position]),
            self.summary(position),
        )
    }

    /// Removes a histogram. The last one takes its position.
    fn remove(&mut self, position: usize) {
        self.order.swap_remove(position);
    }

    /// Adds a histogram to another one, and removes it.
    fn merge(&mut self, to: usize, from: usize, merger: Option<&Merger>) {
        let (to, from_position) = (usize::from(self.order[to]), from);
        let from = usize::from(self.order[from]);
        let len = self.histograms.len;
        let (to_counts, from_counts) = if to < from {
            let (start, end) = self.histograms.counts.split_at_mut(from * len);
            (&mut start[to * len..][..len], &end[..len])
        } else {
            let (start, end) = self.histograms.counts.split_at_mut(to * len);
            (&mut end[..len], &start[from * len..][..len])
        };
        let from_summary = self.summaries[from];
        let summary = &mut self.summaries[to];
        add_counts(to_counts, summary, from_counts, &from_summary);
        if let Some(merger) = merger {
            (summary.cost, summary.costs) = (merger.cost, merger.costs);
        }
        self.remove(from_position);
    }

    /// Finds the bins of the histograms, from the costs of their literals.
    fn assign_bins(&mut self, is_fast: bool) {
        let components: &[usize] = if is_fast { &[GREEN] } else { &[GREEN, RED, BLUE] };
        let ranges = [GREEN, RED, BLUE].map(|component| {
            let costs = || (0..self.len()).map(|position| self.summary(position).costs[component]);
            (costs().min().unwrap_or(0), costs().max().unwrap_or(0))
        });
        for &index in &self.order {
            let summary = &mut self.summaries[usize::from(index)];
            summary.bin = components.iter().zip(ranges).fold(0, |bin, (&component, (min, max))| {
                let part = if max > min {
                    let position = (summary.costs[component] - min) as f64;
                    ((PARTS as f64 - 1e-6) * position / (max - min) as f64) as u8
                } else {
                    0
                };
                bin * PARTS as u8 + part
            });
        }
    }

    /// Merges histograms that are in the same bins.
    fn merge_bins(&mut self, cost_factor: i64, is_fast: bool) {
        /// After this number of mergers that are good but not simple, all good ones are done.
        const MAX_FAILURES: u32 = 32;

        // Position of the first histogram, and number of failures.
        let mut bins = [(None, 0u32); PARTS.pow(3)];
        let mut position = 0;
        while position < self.len() {
            let summary = *self.summary(position);
            let (first, failures) = &mut bins[usize::from(summary.bin)];
            let Some(first) = *first else {
                *first = Some(position);
                position += 1;
                continue;
            };
            if is_fast {
                self.merge(first, position, None);
                continue;
            }
            let other = self.summary(first);
            let limit = -div_round(summary.cost as i64 * cost_factor, 100);
            let limit = saturating_sum(other.cost + summary.cost, limit);
            if let Some(merger) = Merger::new(self.parts(first), self.parts(position), limit) {
                let is_simple =
                    |single_symbols: &dyn Fn(usize) -> bool| [RED, BLUE, ALPHA].iter().all(|&c| single_symbols(c));
                let can_merge = is_simple(&|c| {
                    summary.single_symbols[c].is_some() && summary.single_symbols[c] == other.single_symbols[c]
                }) || !is_simple(&|c| summary.single_symbols[c].is_some())
                    && !is_simple(&|c| other.single_symbols[c].is_some());
                if can_merge || *failures >= MAX_FAILURES {
                    self.merge(first, position, Some(&merger));
                    continue;
                }
                *failures += 1;
            }
            position += 1;
        }
        if is_fast {
            for &index in &self.order {
                let index = usize::from(index);
                self.summaries[index] = self.histograms.summary(index);
            }
        }
    }

    /// Merges random pairs of histograms. Returns whether [`merge_best`](Self::merge_best) must follow.
    fn merge_random(&mut self, min_len: usize) -> Result<bool, OutOfMemory> {
        const QUEUE_LEN: usize = 9;

        if self.len() < min_len {
            return Ok(true);
        }
        let mut seed = 1u32;
        let mut queue = Queue::new(QUEUE_LEN)?;
        let count = self.len();
        let mut useless_rounds = 0;
        for _ in 0..count {
            useless_rounds += 1;
            if self.len() < min_len || useless_rounds >= count / 2 {
                break;
            }
            let len = self.len() as u32;
            if len >= 2 {
                let mut best = queue.first().map_or(0, |pair| pair.change);
                for _ in 0..len / 2 {
                    seed = (u64::from(seed) * 48271 % 0x7fff_ffff) as u32;
                    let random = seed % ((len - 1) * len);
                    let (a, b) = (random / (len - 1), random % (len - 1));
                    let b = if b >= a { b + 1 } else { b };
                    if let Some(change) = queue.push(self, a as usize, b as usize, best) {
                        best = change;
                        if queue.is_full() {
                            break;
                        }
                    }
                }
            }
            let Some(&pair) = queue.first() else {
                continue;
            };
            self.merge(pair.first, pair.second, Some(&pair.merger));
            queue.update(|other| {
                let is_merged = |position: usize| position == pair.first || position == pair.second;
                match (is_merged(other.first), is_merged(other.second)) {
                    (true, true) => return false,
                    (false, false) => {}
                    _ => {
                        other.replace(pair.second, pair.first);
                        // The histogram that was removed is not one of these.
                        let position = |position: usize| if position == self.len() { pair.second } else { position };
                        let (a, b) = (self.parts(position(other.first)), self.parts(position(other.second)));
                        let sum = a.2.cost + b.2.cost;
                        let Some(merger) = Merger::new(a, b, saturating_sum(sum, 0)) else {
                            return false;
                        };
                        other.merger = merger;
                        other.change = merger.cost as i64 - sum as i64;
                    }
                }
                other.replace(self.len(), pair.second);
                true
            });
            useless_rounds = 0;
        }
        Ok(self.len() <= min_len)
    }

    /// Merges the best pair of histograms, as long as one is good.
    fn merge_best(&mut self) -> Result<(), OutOfMemory> {
        let len = self.len();
        let mut queue = Queue::new(len * len)?;
        for a in 0..len {
            for b in a + 1..len {
                queue.push(self, a, b, 0);
            }
        }
        while let Some(&pair) = queue.first() {
            self.merge(pair.first, pair.second, Some(&pair.merger));
            queue.update(|other| {
                let is_merged = |position: usize| position == pair.first || position == pair.second;
                if is_merged(other.first) || is_merged(other.second) {
                    return false;
                }
                other.replace(self.len(), pair.second);
                true
            });
            for other in (0..self.len()).filter(|&other| other != pair.first) {
                queue.push(self, pair.first, other, 0);
            }
        }
        Ok(())
    }
}

/// Two histograms that should be merged.
#[derive(Debug, Clone, Copy)]
struct Pair {
    first: usize,
    second: usize,
    /// How the cost changes. This is negative.
    change: i64,
    merger: Merger,
}

impl Pair {
    /// Replaces the position of a histogram.
    fn replace(&mut self, old: usize, new: usize) {
        for position in [&mut self.first, &mut self.second] {
            if *position == old {
                *position = new;
            }
        }
        if self.first > self.second {
            core::mem::swap(&mut self.first, &mut self.second);
        }
    }
}

/// Pairs of histograms, with the best one first. The other ones are not sorted.
struct Queue {
    pairs: Vec<Pair>,
    max_len: usize,
}

impl Queue {
    fn new(max_len: usize) -> Result<Self, OutOfMemory> {
        Ok(Self {
            pairs: memory::with_room(max_len)?,
            max_len,
        })
    }

    fn first(&self) -> Option<&Pair> {
        self.pairs.first()
    }

    fn is_full(&self) -> bool {
        self.pairs.len() == self.max_len
    }

    /// Adds a pair, if it changes the cost by less than `limit`. Returns the change.
    fn push(&mut self, clusters: &Clusters, a: usize, b: usize, limit: i64) -> Option<i64> {
        if self.is_full() {
            return None;
        }
        let (first, second) = (a.min(b), a.max(b));
        let (a, b) = (clusters.parts(first), clusters.parts(second));
        let sum = a.2.cost + b.2.cost;
        let merger = Merger::new(a, b, saturating_sum(sum, limit))?;
        let change = merger.cost as i64 - sum as i64;
        self.pairs.push(Pair {
            first,
            second,
            change,
            merger,
        });
        self.move_best(self.pairs.len() - 1);
        Some(change)
    }

    /// Puts a pair at the beginning if it is the best one.
    fn move_best(&mut self, index: usize) {
        if self.pairs[index].change < self.pairs[0].change {
            self.pairs.swap(0, index);
        }
    }

    /// Updates the pairs, or removes those for which `update` returns `false`.
    fn update(&mut self, mut update: impl FnMut(&mut Pair) -> bool) {
        let mut index = 0;
        while index < self.pairs.len() {
            if update(&mut self.pairs[index]) {
                self.move_best(index);
                index += 1;
            } else {
                self.pairs.swap_remove(index);
            }
        }
    }
}

/// Settings of [`group_tiles`].
#[derive(Debug, Clone, Copy)]
pub(super) struct GroupSettings {
    pub(super) quality: u32,
    pub(super) is_fast: bool,
    /// Logarithm of the size of the tiles.
    pub(super) tile_bits: u32,
    pub(super) cache_bits: u32,
}

/// Finds which tiles use the same codes.
///
/// Returns the group of each tile, and the histograms of the groups.
pub(super) fn group_tiles(
    references: &[Reference],
    width: usize,
    height: usize,
    settings: GroupSettings,
) -> Result<(Vec<u32>, Histograms), OutOfMemory> {
    let GroupSettings {
        quality,
        is_fast,
        tile_bits,
        cache_bits,
    } = settings;
    let tiles_per_row = tiles(width, tile_bits);
    let count = tiles_per_row * tiles(height, tile_bits);
    let mut tiles = Histograms::new(count, cache_bits)?;
    let (mut x, mut y) = (0, 0);
    for &reference in references {
        tiles.add((y >> tile_bits) * tiles_per_row + (x >> tile_bits), reference);
        x += reference.len();
        while x >= width {
            x -= width;
            y += 1;
        }
    }

    // Tiles without symbols have no group.
    let mut summaries = memory::with_room(count)?;
    let mut clusters = Clusters {
        histograms: Histograms::new(count, cache_bits)?,
        summaries: memory::with_room(count)?,
        order: memory::with_room(count)?,
    };
    for index in 0..count {
        let summary = tiles.summary(index);
        summaries.push(summary);
        if summary.is_used.contains(&true) {
            let position = clusters.len();
            clusters.histograms.get_mut(position).copy_from_slice(tiles.get(index));
            clusters.summaries.push(summary);
            clusters.order.push(position as u16);
        }
    }

    let bins = if is_fast { PARTS } else { PARTS.pow(3) };
    let use_bins = clusters.len() > 2 * bins && quality < 100;
    if use_bins {
        let mut cost_factor = 16;
        if quality < 90 {
            cost_factor >>= [256, 512, 1024].iter().filter(|&&len| count > len).count();
            if quality <= 50 {
                cost_factor /= 2;
            }
        }
        clusters.assign_bins(is_fast);
        clusters.merge_bins(cost_factor, is_fast);
    }
    if !is_fast || !use_bins {
        let min_len = 1 + div_round(i64::from(quality).pow(3) * 99, 1_000_000) as usize;
        if clusters.merge_random(min_len)? {
            clusters.merge_best()?;
        }
    }

    // Choose the best group for each tile.
    let mut groups = memory::with_room(count)?;
    let group_count = clusters.len();
    let mut previous = 0;
    for (index, summary) in summaries.iter().enumerate() {
        if group_count > 1 && summary.is_used.contains(&true) {
            let mut best = i64::MAX;
            previous = 0;
            for position in 0..group_count {
                let group = clusters.parts(position);
                let group_cost = group.2.cost;
                let merger = Merger::new(group, (&tiles, index, summary), saturating_sum(group_cost, best));
                if let Some(merger) = merger {
                    best = merger.cost as i64 - group_cost as i64;
                    previous = position as u32;
                }
            }
        }
        groups.push(previous);
    }

    // The last groups may have no tile.
    let group_count = groups.iter().max().map_or(0, |&last| last as usize + 1);
    let mut result = clusters.histograms;
    result.counts.truncate(group_count * result.len);
    result.counts.fill(0);
    let mut result_summaries = memory::with_room(group_count)?;
    result_summaries.resize(group_count, Summary::default());
    for ((index, summary), &group) in summaries.iter().enumerate().zip(&groups) {
        let group = group as usize;
        let from = tiles.get(index);
        add_counts(result.get_mut(group), &mut result_summaries[group], from, summary);
    }
    Ok((groups, result))
}
