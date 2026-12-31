//! Choice of the references that use the fewest bits, from the costs of the symbols of other references.

use super::entropy::symbol_costs;
use super::histogram::{symbols, Histograms, ALPHA, BLUE, DISTANCE, GREEN, RED};
use super::log::{div_round, PRECISION};
use super::references::{distance_code, prefix, Match, Reference, MAX_LEN};
use crate::error::OutOfMemory;
use crate::lossless::color_cache::ColorCache;
use crate::lossless::{DISTANCE_PREFIXES, LENGTH_PREFIXES, LITERALS};
use crate::memory;

/// Costs of the symbols, in bits, with [`PRECISION`] bits after the point.
struct SymbolCosts {
    green: Vec<u32>,
    red: [u32; LITERALS],
    blue: [u32; LITERALS],
    alpha: [u32; LITERALS],
    distance: [u32; DISTANCE_PREFIXES],
}

impl SymbolCosts {
    fn new(references: &[Reference], cache_bits: u32, width: usize) -> Result<Self, OutOfMemory> {
        let histogram = Histograms::of_distances(references, cache_bits, width)?;
        let mut costs = Self {
            green: memory::zeros(symbols(GREEN, histogram.symbols_len()).len())?,
            red: [0; LITERALS],
            blue: [0; LITERALS],
            alpha: [0; LITERALS],
            distance: [0; DISTANCE_PREFIXES],
        };
        symbol_costs(histogram.component(0, GREEN), &mut costs.green);
        symbol_costs(histogram.component(0, RED), &mut costs.red);
        symbol_costs(histogram.component(0, BLUE), &mut costs.blue);
        symbol_costs(histogram.component(0, ALPHA), &mut costs.alpha);
        symbol_costs(histogram.component(0, DISTANCE), &mut costs.distance);
        Ok(costs)
    }

    #[inline]
    fn of_literal(&self, argb: u32) -> i64 {
        let [blue, green, red, alpha] = argb.to_le_bytes().map(usize::from);
        i64::from(self.alpha[alpha])
            + i64::from(self.red[red])
            + i64::from(self.green[green])
            + i64::from(self.blue[blue])
    }

    fn of_cached(&self, index: usize) -> i64 {
        i64::from(self.green[LITERALS + LENGTH_PREFIXES + index])
    }

    fn of_len(&self, len: usize) -> i64 {
        let (prefix, extra_len) = prefix(len as u32);
        i64::from(self.green[LITERALS + prefix as usize]) + (i64::from(extra_len) << PRECISION)
    }

    fn of_distance(&self, code: u32) -> i64 {
        let (prefix, extra_len) = prefix(code);
        i64::from(self.distance[prefix as usize]) + (i64::from(extra_len) << PRECISION)
    }
}

/// Position in [`Intervals::entries`].
type Link = Option<u16>;

/// Pixels that a copy can reach with the same cost. They are not reached yet.
#[derive(Debug, Clone, Copy, Default)]
struct Interval {
    /// Cost from the beginning of the picture.
    cost: i64,
    start: u32,
    end: u32,
    /// Start of the copy.
    origin: u32,
    previous: Link,
    next: Link,
}

/// More intervals than this are not worth it: the costs of their pixels are updated at once.
const MAX_INTERVALS: usize = 500;

/// Costs to reach the pixels, with intervals that are sorted by position and do not overlap.
struct Intervals {
    entries: Vec<Interval>,
    /// First entry that is not used. The other ones follow it.
    free: Link,
    head: Link,
    count: usize,
    /// For each length minus one.
    len_costs: Vec<i64>,
    /// Lengths with the same cost: the first one minus one, the end, and the cost.
    len_ranges: Vec<(u32, u32, i64)>,
    /// Lowest known cost of all pixels until each one.
    costs: Vec<i64>,
    /// Length of the reference that ends at each pixel, for the lowest cost.
    lens: Vec<u16>,
}

impl Intervals {
    fn new(count: usize, costs: &SymbolCosts) -> Result<Self, OutOfMemory> {
        // The cost for a length is the one of the previous length, as in libwebp.
        let len_costs: Vec<i64> = (0..count.min(MAX_LEN)).map(|len| costs.of_len(len)).collect();
        let mut len_ranges: Vec<(u32, u32, i64)> = Vec::new();
        for (index, &cost) in (0..).zip(&len_costs) {
            match len_ranges.last_mut() {
                Some((_, end, last_cost)) if *last_cost == cost => *end = index + 1,
                _ => len_ranges.push((index, index + 1, cost)),
            }
        }
        let mut pixel_costs = memory::with_room(count)?;
        pixel_costs.resize(count, i64::MAX);
        Ok(Self {
            entries: Vec::with_capacity(MAX_INTERVALS),
            free: None,
            head: None,
            count: 0,
            len_costs,
            len_ranges,
            costs: pixel_costs,
            lens: memory::zeros(count)?,
        })
    }

    fn entry(&mut self, link: u16) -> &mut Interval {
        &mut self.entries[usize::from(link)]
    }

    /// Updates the cost of a pixel, for a copy from `origin`.
    #[inline]
    fn update(&mut self, position: usize, origin: usize, cost: i64) {
        if self.costs[position] > cost {
            self.costs[position] = cost;
            self.lens[position] = (position - origin + 1) as u16;
        }
    }

    fn connect(&mut self, previous: Link, next: Link) {
        match previous {
            Some(previous) => self.entry(previous).next = next,
            None => self.head = next,
        }
        if let Some(next) = next {
            self.entry(next).previous = previous;
        }
    }

    fn remove(&mut self, link: u16) {
        let Interval { previous, next, .. } = *self.entry(link);
        self.connect(previous, next);
        self.entry(link).next = self.free;
        self.free = Some(link);
        self.count -= 1;
    }

    /// Updates the cost of a pixel from the intervals that have it, and maybe removes those before it.
    #[inline]
    fn update_from_intervals(&mut self, position: usize, removes_old: bool) {
        let mut current = self.head;
        while let Some(link) = current {
            let interval = *self.entry(link);
            if interval.start as usize > position {
                break;
            }
            current = interval.next;
            if interval.end as usize > position {
                self.update(position, interval.origin as usize, interval.cost);
            } else if removes_old {
                self.remove(link);
            }
        }
    }

    /// Adds an interval. The search of its place starts from `near`.
    fn insert(&mut self, near: Link, interval: Interval) {
        if interval.start >= interval.end {
            return;
        }
        if self.count >= MAX_INTERVALS {
            for position in interval.start..interval.end {
                self.update(position as usize, interval.origin as usize, interval.cost);
            }
            return;
        }
        let link = match self.free {
            Some(link) => {
                self.free = self.entry(link).next;
                *self.entry(link) = interval;
                link
            }
            None => {
                self.entries.push(interval);
                (self.entries.len() - 1) as u16
            }
        };
        let mut previous = near.or(self.head);
        while let Some(other) = previous {
            let other = *self.entry(other);
            if interval.start >= other.start {
                break;
            }
            previous = other.previous;
        }
        while let Some(other) = previous {
            let next = self.entry(other).next;
            if !next.is_some_and(|next| self.entry(next).start < interval.start) {
                break;
            }
            previous = next;
        }
        let next = match previous {
            Some(previous) => self.entry(previous).next,
            None => self.head,
        };
        self.connect(Some(link), next);
        self.connect(previous, Some(link));
        self.count += 1;
    }

    /// Adds a copy of any length until `len`. `cost` does not have the one of the length.
    fn push(&mut self, cost: i64, position: usize, len: usize) {
        /// Below this length, intervals are not worth it.
        const MIN_INTERVALS_LEN: usize = 10;

        if len < MIN_INTERVALS_LEN {
            for i in 0..len {
                self.update(position + i, position, cost + self.len_costs[i]);
            }
            return;
        }
        let origin = position as u32;
        let mut current = self.head;
        for i in 0..self.len_ranges.len() {
            let (start, end, len_cost) = self.len_ranges[i];
            if start as usize >= len {
                break;
            }
            let mut start = origin + start;
            let end = origin + end.min(len as u32);
            let cost = cost + len_cost;
            let new = |start: u32, end: u32| Interval {
                cost,
                start,
                end,
                origin,
                previous: None,
                next: None,
            };
            while let Some(link) = current {
                let other = *self.entry(link);
                if other.start >= end {
                    break;
                }
                if start >= other.end {
                    current = other.next;
                    continue;
                }
                if cost >= other.cost {
                    // The other interval stays.
                    self.insert(current, new(start, other.start));
                    start = other.end;
                    if start >= end {
                        break;
                    }
                } else if start <= other.start {
                    if other.end <= end {
                        self.remove(link);
                    } else {
                        self.entry(link).start = end;
                        break;
                    }
                } else if end < other.end {
                    self.entry(link).end = start;
                    self.insert(current, Interval { start: end, ..other });
                    current = self.entry(link).next;
                    break;
                } else {
                    self.entry(link).end = start;
                }
                current = other.next;
            }
            self.insert(current, new(start, end));
        }
    }
}

/// Finds the length of the reference that ends at each pixel, for the lowest cost.
fn find_lens(
    argb: &[u32],
    width: usize,
    cache_bits: u32,
    matches: &[Match],
    references: &[Reference],
) -> Result<Vec<u16>, OutOfMemory> {
    let costs = SymbolCosts::new(references, cache_bits, width)?;
    let mut intervals = Intervals::new(argb.len(), &costs)?;
    let mut cache = if cache_bits > 0 {
        Some(ColorCache::new(cache_bits)?)
    } else {
        None
    };
    let mut add_literal = |intervals: &mut Intervals, position: usize, previous_cost: i64| {
        let pixel = argb[position];
        let mut cost = None;
        if let Some(cache) = &mut cache {
            let index = cache.index(pixel);
            if cache.get(index) == pixel {
                cost = Some(div_round(costs.of_cached(index) * 68, 100));
            } else {
                cache.insert(pixel);
            }
        }
        let cost = cost.unwrap_or_else(|| div_round(costs.of_literal(pixel) * 82, 100));
        intervals.update(position, position, previous_cost + cost);
    };
    add_literal(&mut intervals, 0, 0);

    let mut previous = Match::default();
    let mut distance_cost = 0;
    // Whether the last copy was the first one with its distance.
    let mut is_first = true;
    // Last pixel of the last copy.
    let mut reach = 0;
    for position in 1..argb.len() {
        let previous_cost = intervals.costs[position - 1];
        let found = matches[position];
        add_literal(&mut intervals, position, previous_cost);
        if found.len() >= 2 {
            if found.distance() != previous.distance() {
                distance_cost = costs.of_distance(distance_code(width, found.distance()));
                is_first = true;
                intervals.push(previous_cost + distance_cost, position, found.len());
            } else {
                // The previous copy goes at least as far, except in long copies: then the last pixel of the previous one
                // that still has this distance is a better start.
                if is_first {
                    reach = position - 1 + previous.len() - 1;
                    is_first = false;
                }
                if position + found.len() - 1 > reach {
                    let mut start = position;
                    let mut len = 0;
                    while start <= reach {
                        let next = matches[start + 1];
                        len = next.len();
                        if next.distance() != found.distance() {
                            len = matches[start].len();
                            break;
                        }
                        start += 1;
                    }
                    intervals.update_from_intervals(start - 1, false);
                    intervals.update_from_intervals(start, false);
                    intervals.push(intervals.costs[start - 1] + distance_cost, start, len);
                    reach = start + len - 1;
                }
            }
        }
        intervals.update_from_intervals(position, true);
        previous = found;
    }
    Ok(intervals.lens)
}

/// Finds the references that use the fewest bits, if the costs of their symbols are those in `references`.
pub(super) fn cheapest_references(
    argb: &[u32],
    width: usize,
    cache_bits: u32,
    matches: &[Match],
    references: &[Reference],
    result: &mut Vec<Reference>,
) -> Result<(), OutOfMemory> {
    let mut lens = find_lens(argb, width, cache_bits, matches, references)?;
    // Move the lengths of the best path to the end.
    let mut start = lens.len();
    let mut end = lens.len();
    while end > 0 {
        let len = lens[end - 1];
        start -= 1;
        lens[start] = len;
        end -= usize::from(len);
    }
    let path = &lens[start..];

    result.clear();
    result.try_reserve(path.len()).map_err(|_| OutOfMemory)?;
    let mut cache = if cache_bits > 0 {
        Some(ColorCache::new(cache_bits)?)
    } else {
        None
    };
    let mut position = 0;
    for &len in path {
        let pixels = &argb[position..position + usize::from(len)];
        let reference = if let [pixel] = *pixels {
            let index = cache.as_ref().map(|cache| cache.index(pixel));
            match (&mut cache, index) {
                (Some(cache), Some(index)) if cache.get(index) == pixel => Reference::Cached(index as u16),
                (cache, _) => {
                    if let Some(cache) = cache {
                        cache.insert(pixel);
                    }
                    Reference::Literal(pixel)
                }
            }
        } else {
            if let Some(cache) = &mut cache {
                for &pixel in pixels {
                    cache.insert(pixel);
                }
            }
            Reference::Copy {
                len,
                distance: matches[position].distance() as u32,
            }
        };
        result.push(reference);
        position += pixels.len();
    }
    Ok(())
}
