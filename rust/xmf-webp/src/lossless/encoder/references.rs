//! Pixels as literals, colors of the cache, and copies of previous pixels.

use super::cost::cheapest_references;
use super::histogram::{symbols, Histograms, ALPHA, BLUE, GREEN, RED};
use super::simd::matching_len;
use crate::error::OutOfMemory;
use crate::lossless::color_cache::ColorCache;
use crate::lossless::{LENGTH_PREFIXES, LITERALS};
use crate::memory;

/// Longest copy.
pub(super) const MAX_LEN: usize = 4095;
/// Shortest copy, except for those that [`cheapest_references`] finds.
const MIN_LEN: usize = 4;
/// Longest distance of a copy.
const MAX_DISTANCE: usize = (1 << 20) - 120;
/// Number of distances that have short codes, which depend on the row and the column.
const NEAR_CODES: u32 = 120;
/// Largest logarithm of the number of colors of a cache.
pub(super) const MAX_CACHE_BITS: u32 = 10;

const HASH_BITS: u32 = 18;

/// One or several pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Reference {
    Literal(u32),
    /// Position of a color in the cache.
    Cached(u16),
    /// `distance` is a number of pixels, then its code.
    Copy {
        len: u16,
        distance: u32,
    },
}

impl Reference {
    /// Number of pixels.
    #[inline]
    pub(super) fn len(self) -> usize {
        match self {
            Self::Copy { len, .. } => usize::from(len),
            _ => 1,
        }
    }

    /// Replaces the distance of a copy by its code.
    #[inline]
    pub(super) fn with_distance_code(self, width: usize) -> Self {
        match self {
            Self::Copy { len, distance } => Self::Copy {
                len,
                distance: distance_code(width, distance as usize),
            },
            _ => self,
        }
    }
}

/// Code of a distance. Those of the closest pixels are the shortest.
pub(super) fn distance_code(width: usize, distance: usize) -> u32 {
    /// Codes of the pixels from 7 rows above to the current one, and from 8 columns on the left to 7 on the right.
    #[rustfmt::skip]
    const CODES: [u8; 128] = [
         96,  73,  55,  39,  23,  13,   5,   1, 255, 255, 255, 255, 255, 255, 255, 255,
        101,  78,  58,  42,  26,  16,   8,   2,   0,   3,   9,  17,  27,  43,  59,  79,
        102,  86,  62,  46,  32,  20,  10,   6,   4,   7,  11,  21,  33,  47,  63,  87,
        105,  90,  70,  52,  37,  28,  18,  14,  12,  15,  19,  29,  38,  53,  71,  91,
        110,  99,  82,  66,  48,  35,  30,  24,  22,  25,  31,  36,  49,  67,  83, 100,
        115, 108,  94,  76,  64,  50,  44,  40,  34,  41,  45,  51,  65,  77,  95, 109,
        118, 113, 103,  92,  80,  68,  60,  56,  54,  57,  61,  69,  81,  93, 104, 114,
        119, 116, 111, 106,  97,  88,  84,  74,  72,  75,  85,  89,  98, 107, 112, 117,
    ];

    let (rows, columns) = (distance / width, distance % width);
    if columns <= 8 && rows < 8 {
        u32::from(CODES[rows * 16 + 8 - columns]) + 1
    } else if columns + 8 > width && rows < 7 {
        u32::from(CODES[(rows + 1) * 16 + 8 + (width - columns)]) + 1
    } else {
        distance as u32 + NEAR_CODES
    }
}

/// Prefix of a length or of the code of a distance, and number of the bits that follow it.
#[inline]
pub(super) fn prefix(value: u32) -> (u32, u32) {
    let value = value.saturating_sub(1);
    if value < 2 {
        return (value, 0);
    }
    let extra_len = value.ilog2() - 1;
    (2 * extra_len + (value >> extra_len), extra_len)
}

/// The longest copy that starts at each pixel.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Match(u32);

impl Match {
    const LEN_BITS: u32 = 12;

    fn new(distance: usize, len: usize) -> Self {
        Self((distance as u32) << Self::LEN_BITS | len as u32)
    }

    #[inline]
    pub(super) fn distance(self) -> usize {
        (self.0 >> Self::LEN_BITS) as usize
    }

    #[inline]
    pub(super) fn len(self) -> usize {
        (self.0 & ((1 << Self::LEN_BITS) - 1)) as usize
    }
}

/// Finds copies.
#[derive(Debug, Default)]
pub(super) struct MatchFinder {
    /// For each hash of two pixels, the last position that has it, plus `base`.
    last_positions: Vec<u32>,
    /// Positions of the pictures before this one are less than this, so that they need not be cleared.
    base: u32,
}

impl MatchFinder {
    /// Hash of two pixels.
    #[inline]
    fn hash(first: u32, second: u32) -> usize {
        let key = second
            .wrapping_mul(0xc6a4_a793)
            .wrapping_add(first.wrapping_mul(0x5bd1_e996));
        (key >> (32 - HASH_BITS)) as usize
    }

    /// Finds the longest copy that starts at each pixel. `matches` gives the memory for them.
    pub(super) fn find<'a>(
        &mut self,
        matches: &'a mut Vec<Match>,
        argb: &[u32],
        width: usize,
        quality: u32,
        is_fast: bool,
    ) -> Result<&'a [Match], OutOfMemory> {
        let len = argb.len();
        memory::grow(matches, len)?;
        let matches = &mut matches[..len];
        if len > 2 {
            self.link(argb, matches);
            let max_distance = match quality {
                0..=25 => width << 4,
                26..=50 => width << 6,
                51..=75 => width << 8,
                _ => MAX_DISTANCE,
            };
            search(
                matches,
                argb,
                width,
                max_distance.min(MAX_DISTANCE),
                8 + quality * quality / 128,
                is_fast,
            );
        }
        matches[0] = Match::default();
        matches[len - 1] = Match::default();
        Ok(matches)
    }

    /// Links the positions that have the same hashes: gives the previous one plus one, or zero.
    fn link(&mut self, argb: &[u32], links: &mut [Match]) {
        let len = argb.len();
        if self.last_positions.is_empty() {
            // The parts of this that small pictures do not use are never touched.
            self.last_positions = vec![0; 1 << HASH_BITS];
        }
        self.base = match self.base.checked_add(len as u32) {
            Some(_) if self.base > 0 => self.base,
            _ => {
                self.last_positions.fill(0);
                1
            }
        };
        let base = self.base;
        let last_positions: &mut [u32; 1 << HASH_BITS] =
            (&mut self.last_positions[..]).try_into().expect("it has this length");
        let mut add = |links: &mut [Match], position: usize, hash: usize| {
            let current = base + position as u32;
            let previous = core::mem::replace(&mut last_positions[hash], current);
            links[position] = Match((previous + 1).saturating_sub(base));
        };

        let mut position = 0;
        let mut is_equal = argb[0] == argb[1];
        while position < len - 2 {
            let is_next_equal = argb[position + 1] == argb[position + 2];
            if is_equal && is_next_equal {
                // Runs of a color use its number of pixels as the second pixel, so that they are not all linked.
                let color = argb[position];
                let rest = &argb[position + 2..];
                let mut run_len = 1 + matching_len(rest, &rest[1..], rest.len() - 1);
                if run_len > MAX_LEN {
                    let skipped = run_len - MAX_LEN;
                    links[position..position + skipped].fill(Match(0));
                    position += skipped;
                    run_len = MAX_LEN;
                }
                for run_len in (1..=run_len as u32).rev() {
                    add(links, position, Self::hash(color, run_len));
                    position += 1;
                }
                is_equal = false;
            } else {
                add(links, position, Self::hash(argb[position], argb[position + 1]));
                position += 1;
                is_equal = is_next_equal;
            }
        }
        add(links, position, Self::hash(argb[position], argb[position + 1]));
        self.base += len as u32;
    }
}

/// Follows the links to find the longest copies, from the last pixel to the first one.
///
/// The matches replace the links.
fn search(matches: &mut [Match], argb: &[u32], width: usize, max_distance: usize, max_tries: u32, is_fast: bool) {
    let len = argb.len();
    let mut position = len - 2;
    while position > 0 {
        let max_len = (len - 1 - position).min(MAX_LEN);
        let pixels = &argb[position..];
        let first_position = position.saturating_sub(max_distance);
        let mut tries = max_tries;
        let mut link = matches[position].0 as usize;
        let (mut best_len, mut best_distance) = (0, 0);
        if !is_fast {
            let mut try_distance = |distance: usize| {
                let other = &argb[position - distance..];
                if other[best_len] == pixels[best_len] {
                    let len = matching_len(other, pixels, max_len);
                    if len > best_len {
                        (best_len, best_distance) = (len, distance);
                    }
                }
            };
            if position >= width {
                try_distance(width);
                tries -= 1;
            }
            try_distance(1);
            tries -= 1;
            if best_len == MAX_LEN {
                link = 0;
            }
        }
        let mut best_end = pixels[best_len];
        while link > first_position {
            let other = link - 1;
            tries -= 1;
            if tries == 0 {
                break;
            }
            link = matches[other].0 as usize;
            if argb[other + best_len] != best_end {
                continue;
            }
            let len = matching_len(&argb[other..], pixels, max_len);
            if len > best_len {
                (best_len, best_distance) = (len, position - other);
                best_end = pixels[best_len];
                if best_len >= max_len.min(256) {
                    break;
                }
            }
        }

        // The previous pixels often are in the same copy.
        let mut max_start = position;
        loop {
            matches[position] = Match::new(best_distance, best_len);
            position -= 1;
            if best_distance == 0
                || position == 0
                || position < best_distance
                || argb[position - best_distance] != argb[position]
                || best_len == MAX_LEN && best_distance != 1 && position + MAX_LEN < max_start
            {
                break;
            }
            if best_len < MAX_LEN {
                best_len += 1;
                max_start = position;
            }
        }
    }
}

/// Prepares a vector for the references of a picture.
fn clear(references: &mut Vec<Reference>, pixels: usize) -> Result<(), OutOfMemory> {
    references.clear();
    // Few pictures need more. What is not used is not touched.
    references.try_reserve(pixels / 2).map_err(|_| OutOfMemory)
}

fn push(references: &mut Vec<Reference>, reference: Reference) -> Result<(), OutOfMemory> {
    if references.len() == references.capacity() {
        references.try_reserve(1024).map_err(|_| OutOfMemory)?;
    }
    references.push(reference);
    Ok(())
}

/// Copies only from the previous pixel and from the row above.
fn find_runs(argb: &[u32], width: usize, references: &mut Vec<Reference>) -> Result<(), OutOfMemory> {
    clear(references, argb.len())?;
    push(references, Reference::Literal(argb[0]))?;
    let mut position = 1;
    while position < argb.len() {
        let pixels = &argb[position..];
        let max_len = pixels.len().min(MAX_LEN);
        let len_from = |distance: usize| match position.checked_sub(distance) {
            Some(start) => matching_len(&argb[start..], pixels, max_len),
            None => 0,
        };
        let (left, above) = (len_from(1), len_from(width));
        let (len, distance) = if left >= above { (left, 1) } else { (above, width) };
        if len >= MIN_LEN {
            push(
                references,
                Reference::Copy {
                    len: len as u16,
                    distance: distance as u32,
                },
            )?;
            position += len;
        } else {
            push(references, Reference::Literal(pixels[0]))?;
            position += 1;
        }
    }
    Ok(())
}

/// Uses the longest copies, but ends them where the next one goes the farthest.
fn find_copies(argb: &[u32], matches: &[Match], references: &mut Vec<Reference>) -> Result<(), OutOfMemory> {
    clear(references, argb.len())?;
    let count = argb.len();
    let mut position = 0;
    while position < count {
        let found = matches[position];
        let mut len = 1;
        if found.len() >= MIN_LEN {
            let last = (position + found.len()).min(count - 1);
            let mut best_end = 0;
            for (next, following) in (position + 1..).zip(&matches[position + 1..=last]) {
                let next_len = following.len();
                let end = next + if next_len >= MIN_LEN { next_len } else { 1 };
                if end > best_end {
                    len = next - position;
                    best_end = end;
                    if end >= count {
                        break;
                    }
                }
            }
        }
        let reference = if len == 1 {
            Reference::Literal(argb[position])
        } else {
            Reference::Copy {
                len: len as u16,
                distance: found.distance() as u32,
            }
        };
        push(references, reference)?;
        position += len;
    }
    Ok(())
}

/// Finds copies only from the distances that have the shortest codes.
fn find_near_matches(argb: &[u32], width: usize, matches: &[Match]) -> Result<Vec<Match>, OutOfMemory> {
    const NEAREST: usize = 32;

    let count = argb.len();
    // Number of pixels of the same color from each one.
    let mut runs = memory::zeros::<u16>(count)?;
    let mut run = 0;
    for position in (0..count).rev() {
        let is_same = position + 1 < count && argb[position] == argb[position + 1];
        run = if is_same { (run + 1).min(MAX_LEN as u16) } else { 1 };
        runs[position] = run;
    }

    // The nearest distances, by code.
    let mut distances = [0; NEAREST];
    for row in 0..=6 {
        for column in -6..=6 {
            let distance = (row * width) as isize + column;
            if distance > 0 {
                let code = distance_code(width, distance as usize) as usize - 1;
                if let Some(entry) = distances.get_mut(code) {
                    *entry = distance as usize;
                }
            }
        }
    }
    let distances: Vec<usize> = distances.into_iter().filter(|&distance| distance != 0).collect();
    // When the previous pixel has a copy, these are the only distances that it did not try.
    let is_new = |&&distance: &&usize| !distances.iter().any(|&other| distance == other + 1);
    let new_distances: Vec<usize> = distances.iter().filter(is_new).copied().collect();

    let mut result = memory::with_room(count)?;
    result.push(Match::default());
    let (mut previous_len, mut previous_distance) = (0, 0);
    for position in 1..count {
        let found = matches[position];
        let (mut best_len, mut best_distance);
        if found.len() >= MAX_LEN && distances.contains(&found.distance()) {
            (best_len, best_distance) = (found.len(), found.distance());
        } else {
            let follows = previous_len > 1 && previous_len < MAX_LEN;
            let distances = if follows { &new_distances } else { &distances };
            (best_len, best_distance) = if follows {
                (previous_len - 1, previous_distance)
            } else {
                (0, 0)
            };
            for &distance in distances {
                if distance > position || argb[position - distance] != argb[position] {
                    continue;
                }
                let (mut len, mut current) = (0, position);
                loop {
                    let (run, other_run) = (usize::from(runs[current]), usize::from(runs[current - distance]));
                    len += run.min(other_run);
                    current += other_run;
                    if run != other_run
                        || len > MAX_LEN
                        || current >= count
                        || argb[current - distance] != argb[current]
                    {
                        break;
                    }
                }
                if len > best_len {
                    (best_len, best_distance) = (len.min(MAX_LEN), distance);
                    if len >= MAX_LEN {
                        break;
                    }
                }
            }
        }
        if best_len <= MIN_LEN {
            (best_len, best_distance) = (0, 0);
        }
        result.push(Match::new(best_distance, best_len));
        (previous_len, previous_distance) = (best_len, best_distance);
    }
    Ok(result)
}

/// Finds the size of the cache that gives the smallest file.
fn best_cache_bits(argb: &[u32], quality: u32, references: &[Reference], max_bits: u32) -> Result<u32, OutOfMemory> {
    if quality <= 25 || max_bits == 0 {
        return Ok(0);
    }
    let mut histograms = memory::with_room(max_bits as usize + 1)?;
    let mut caches = memory::with_room(max_bits as usize + 1)?;
    for bits in 0..=max_bits {
        histograms.push(Histograms::new(1, bits)?);
        caches.push(ColorCache::new(bits.max(1))?);
    }
    let add_literal = |counts: &mut [u32], [blue, green, red, alpha]: [usize; 4]| {
        let len = counts.len();
        counts[symbols(BLUE, len).start + blue] += 1;
        counts[symbols(GREEN, len).start + green] += 1;
        counts[symbols(RED, len).start + red] += 1;
        counts[symbols(ALPHA, len).start + alpha] += 1;
    };
    let mut position = 0;
    for &reference in references {
        let pixels = &argb[position..position + reference.len()];
        position += pixels.len();
        if let Reference::Copy { len, .. } = reference {
            let prefix = LITERALS + prefix(u32::from(len)).0 as usize;
            for histogram in &mut histograms {
                let counts = histogram.get_mut(0);
                counts[symbols(GREEN, counts.len()).start + prefix] += 1;
            }
            let mut previous = !pixels[0];
            for &pixel in pixels {
                if pixel != previous {
                    for cache in &mut caches[1..] {
                        cache.insert(pixel);
                    }
                    previous = pixel;
                }
            }
        } else {
            let pixel = pixels[0];
            let components = pixel.to_le_bytes().map(usize::from);
            add_literal(histograms[0].get_mut(0), components);
            for (histogram, cache) in histograms.iter_mut().zip(&mut caches).skip(1) {
                let index = cache.index(pixel);
                let counts = histogram.get_mut(0);
                if cache.get(index) == pixel {
                    counts[symbols(GREEN, counts.len()).start + LITERALS + LENGTH_PREFIXES + index] += 1;
                } else {
                    cache.insert(pixel);
                    add_literal(counts, components);
                }
            }
        }
    }
    let costs = histograms.iter().map(Histograms::cost);
    Ok(costs.zip(0..).min().map_or(0, |(_, bits)| bits))
}

/// Uses a cache for literals.
fn use_cache(argb: &[u32], bits: u32, references: &mut [Reference]) -> Result<(), OutOfMemory> {
    let mut cache = ColorCache::new(bits)?;
    let mut position = 0;
    for reference in references {
        if let Reference::Literal(pixel) = *reference {
            let index = cache.index(pixel);
            if cache.get(index) == pixel {
                *reference = Reference::Cached(index as u16);
            } else {
                cache.insert(pixel);
            }
        } else {
            for &pixel in &argb[position..position + reference.len()] {
                cache.insert(pixel);
            }
        }
        position += reference.len();
    }
    Ok(())
}

/// Which copies to try.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Search {
    /// Runs, then the longest copies.
    Everywhere,
    /// Copies from near pixels.
    Near,
}

/// The best references that were found.
#[derive(Debug, Default)]
struct Best {
    references: Vec<Reference>,
    /// `None` before the first ones.
    cost: Option<u64>,
    /// Whether [`cheapest_references`] can improve them.
    has_matches: bool,
}

impl Best {
    fn is_better(&self, cost: u64) -> bool {
        self.cost.map_or(true, |best| cost < best)
    }
}

/// Settings of [`find_references`].
#[derive(Debug, Clone, Copy)]
pub(super) struct ReferenceSettings {
    pub(super) quality: u32,
    pub(super) is_fast: bool,
    pub(super) search: Search,
    pub(super) max_cache_bits: u32,
    /// Whether to also find the best references without a cache.
    pub(super) without_cache: bool,
}

/// References, and the size of their cache.
#[derive(Debug)]
pub(super) struct Found {
    pub(super) references: Vec<Reference>,
    pub(super) cache_bits: u32,
}

/// Finds the references that give the smallest file, and maybe the best ones without a cache.
pub(super) fn find_references(
    argb: &[u32],
    width: usize,
    matches: &[Match],
    settings: ReferenceSettings,
) -> Result<(Found, Option<Vec<Reference>>), OutOfMemory> {
    let ReferenceSettings {
        quality,
        is_fast,
        search,
        max_cache_bits,
        without_cache,
    } = settings;
    let to_codes = |references: &mut [Reference]| {
        for reference in references {
            *reference = reference.with_distance_code(width);
        }
    };
    let mut current = Vec::new();
    if is_fast {
        find_copies(argb, matches, &mut current)?;
        to_codes(&mut current);
        let found = Found {
            references: current,
            cache_bits: 0,
        };
        return Ok((found, None));
    }

    let (mut best, mut best_without_cache) = (Best::default(), Best::default());
    let mut cache_bits = 0;
    let near_matches;
    let (matches, tries): (&[Match], &[bool]) = match search {
        Search::Everywhere => (matches, &[true, false]),
        Search::Near => {
            near_matches = find_near_matches(argb, width, matches)?;
            (&near_matches, &[true])
        }
    };
    for &has_matches in tries {
        if has_matches {
            find_copies(argb, matches, &mut current)?;
        } else {
            find_runs(argb, width, &mut current)?;
        }
        let mut cost_without_cache = None;
        if without_cache {
            let cost = Histograms::of(&current, 0)?.cost();
            cost_without_cache = Some(cost);
            if best_without_cache.is_better(cost) {
                best_without_cache.references.clear();
                best_without_cache
                    .references
                    .try_reserve_exact(current.len())
                    .map_err(|_| OutOfMemory)?;
                best_without_cache.references.extend_from_slice(&current);
                best_without_cache.cost = Some(cost);
                best_without_cache.has_matches = has_matches;
            }
        }
        let bits = best_cache_bits(argb, quality, &current, max_cache_bits)?;
        if bits > 0 {
            use_cache(argb, bits, &mut current)?;
        }
        let cost = match cost_without_cache {
            Some(cost) if bits == 0 => cost,
            _ => Histograms::of(&current, bits)?.cost(),
        };
        if best.is_better(cost) {
            core::mem::swap(&mut best.references, &mut current);
            (best.cost, best.has_matches) = (Some(cost), has_matches);
            cache_bits = bits;
        }
    }

    // Choose the copies again, now that the costs of the symbols are known.
    let mut improve = |best: &mut Best, cache_bits: u32| {
        if best.has_matches && quality >= 25 {
            cheapest_references(argb, width, cache_bits, matches, &best.references, &mut current)?;
            if best.is_better(Histograms::of(&current, cache_bits)?.cost()) {
                core::mem::swap(&mut best.references, &mut current);
            }
        }
        to_codes(&mut best.references);
        Ok::<_, OutOfMemory>(())
    };
    if without_cache {
        improve(&mut best_without_cache, 0)?;
    }
    if without_cache && cache_bits == 0 && best.has_matches == best_without_cache.has_matches {
        best.references.clear();
        best.references
            .try_reserve(best_without_cache.references.len())
            .map_err(|_| OutOfMemory)?;
        best.references.extend_from_slice(&best_without_cache.references);
    } else {
        improve(&mut best, cache_bits)?;
    }
    let found = Found {
        references: best.references,
        cache_bits,
    };
    Ok((found, without_cache.then_some(best_without_cache.references)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefixes_are_those_of_the_format() {
        assert_eq!(prefix(1), (0, 0));
        assert_eq!(prefix(2), (1, 0));
        assert_eq!(prefix(4), (3, 0));
        assert_eq!(prefix(5), (4, 1));
        assert_eq!(prefix(6), (4, 1));
        assert_eq!(prefix(7), (5, 1));
        assert_eq!(prefix(9), (6, 2));
        assert_eq!(prefix(4096), (23, 10));
        assert_eq!(prefix(1 << 20), (39, 18));
    }

    #[test]
    fn references_are_small() {
        assert_eq!(size_of::<Reference>(), 8);
    }
}
