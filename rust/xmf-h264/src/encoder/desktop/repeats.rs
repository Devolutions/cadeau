//! Finds blocks that are already somewhere else in the previous image, such as letters.
//!
//! The blocks of 8x8 that are the same count as one, and are in a table by their hash. The hash of a block comes from
//! those of its rows, so it is quick to have it for all the positions of the previous image.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};

use xmf_threads::Workers;
use xmf_vp9_avx2::{Avx2, Work};

use super::coding::Class;
use crate::encoder::picture::Picture;

/// The macroblock has no such block at this place.
pub(super) const NO_REPEAT: [i16; 2] = [i16::MIN; 2];
/// The search is only worth its time if this part of the macroblocks are new.
const MIN_NEW_DIVISOR: usize = 64;
const SIDE: usize = 8;
const TABLE_BITS: u32 = 16;
/// The filter tells quickly that no block has a hash.
const FILTER_BITS: u32 = 19;
/// Number of blocks with the same place in the table that are looked at.
const MAX_COMPARED: usize = 8;
/// Longest vectors, in samples. The vertical one is the limit of most levels.
const MAX_COLUMNS: i32 = 2040;
/// A block can be found once in each part of the picture with this number of rows.
const BAND: usize = 272;
const MAX_BANDS: usize = 16;
/// Number of hashes that are looked at together.
const GROUP: usize = 8;

/// Blocks with the same samples.
#[derive(Clone, Copy)]
struct Block {
    hash: u32,
    /// Position of the first one in the samples of the source.
    start: usize,
    /// Where it is in the previous image, by band.
    found: [Option<[u16; 2]>; MAX_BANDS],
    /// The next block with the same place in the table, or 0.
    next: u32,
}

/// The search, with memory that stays between the frames.
#[derive(Default)]
pub(super) struct Repeats {
    /// The first block of each place, or 0.
    table: Vec<u32>,
    filter: Vec<u64>,
    blocks: Vec<Block>,
    /// The macroblock, the position in it, and the number of the block.
    parts: Vec<[u32; 3]>,
    /// For each 8x8 block, in raster order in its macroblock, where it was: the distance in samples.
    pub(super) vectors: Vec<[[i16; 2]; 4]>,
}

/// Factor of the hash of a row, and of a block.
const ROW: u32 = 0x9E37_79B1;
const COLUMN: u32 = 0x85EB_CA77;

const fn power(value: u32, exponent: u32) -> u32 {
    let mut result = 1u32;
    let mut i = 0;
    while i < exponent {
        result = result.wrapping_mul(value);
        i += 1;
    }
    result
}

/// The places in the table and in the filter are the highest bits.
#[inline(always)]
fn finish(hash: u32) -> u32 {
    (hash ^ (hash >> 15)).wrapping_mul(0xC2B2_AE3D)
}

fn hash_block(rows: &[u64; SIDE]) -> u32 {
    let hash = rows.iter().fold(0u32, |hash, row| {
        let samples = row.to_le_bytes();
        let row = samples
            .iter()
            .fold(0u32, |hash, &sample| hash.wrapping_mul(ROW).wrapping_add(sample.into()));
        hash.wrapping_mul(COLUMN).wrapping_add(row)
    });
    finish(hash)
}

/// The hashes of all the blocks that start in a row.
struct Hashes {
    /// Those of the last 8 rows of samples, before their last one.
    rows: [Vec<u32>; SIDE],
    count: usize,
    blocks: Vec<u32>,
    finished: Vec<u32>,
    steps: [Vec<u32>; 2],
}

impl Hashes {
    fn new(width: usize) -> Self {
        let zeros = || vec![0; width + 1 - SIDE];
        Hashes {
            rows: std::array::from_fn(|_| zeros()),
            count: 0,
            blocks: zeros(),
            finished: zeros(),
            steps: [vec![0; width], vec![0; width]],
        }
    }

    /// Adds the next row of samples. Returns the hashes of the blocks that end with it, after 8 rows.
    #[inline(always)]
    fn add(&mut self, samples: &[u8]) -> Option<&[u32]> {
        // Twice the number of samples at each step.
        let [pairs, quads] = &mut self.steps;
        for ((out, &a), &b) in pairs.iter_mut().zip(samples).zip(&samples[1..]) {
            *out = u32::from(a).wrapping_mul(ROW).wrapping_add(b.into());
        }
        for ((out, &a), &b) in quads.iter_mut().zip(&*pairs).zip(&pairs[2..]) {
            *out = a.wrapping_mul(const { power(ROW, 2) }).wrapping_add(b);
        }
        let last = &mut self.rows[self.count % SIDE];
        let quads = quads.iter().zip(&quads[4..]);
        let out = last.iter_mut().zip(&mut self.blocks).zip(&mut self.finished);
        for (((last, block), finished), (&a, &b)) in out.zip(quads) {
            let row = a.wrapping_mul(const { power(ROW, 4) }).wrapping_add(b);
            let old = last.wrapping_mul(const { power(COLUMN, 8) });
            *block = block.wrapping_mul(COLUMN).wrapping_add(row).wrapping_sub(old);
            *last = row;
            *finished = finish(*block);
        }
        self.count += 1;
        (self.count >= SIDE).then_some(&self.finished)
    }
}

fn is_flat(samples: u64) -> bool {
    samples == samples.rotate_left(8)
}

#[inline(always)]
fn read(samples: &[u8]) -> u64 {
    u64::from_le_bytes(samples[..SIDE].try_into().expect("the size of a row"))
}

fn place(hash: u32) -> usize {
    (hash >> (32 - TABLE_BITS)) as usize
}

/// Position in the filter, and bit.
#[inline(always)]
fn filter_bit(hash: u32) -> (usize, u64) {
    let bit = hash >> (32 - FILTER_BITS);
    ((bit >> 6) as usize, 1 << (bit & 63))
}

/// [`Repeats::search_band`] with the instructions of AVX2.
struct Search<'a> {
    repeats: &'a Repeats,
    source: &'a Picture,
    previous: &'a Picture,
    band: usize,
}

impl Work for Search<'_> {
    type Output = Vec<(u32, [u16; 2])>;

    #[inline(always)]
    fn run(self, _: Avx2) -> Self::Output {
        self.repeats.search_band(self.source, self.previous, self.band)
    }
}

impl Repeats {
    /// Finds the blocks of the macroblocks that `is_new` accepts. Returns whether there are enough of them.
    pub(super) fn find(
        &mut self,
        workers: &Workers,
        source: &Picture,
        previous: &Picture,
        width: usize,
        limit: i32,
        classes: &[Class],
        is_new: impl Fn(usize) -> bool,
    ) -> bool {
        let is_searched = |index: usize| classes[index] == Class::Changed && is_new(index);
        let searched = (0..classes.len()).filter(|&index| is_searched(index));
        if searched.clone().count() <= classes.len() / MIN_NEW_DIVISOR {
            return false;
        }
        self.table.clear();
        self.table.resize(1 << TABLE_BITS, 0);
        self.filter.clear();
        self.filter.resize(1 << (FILTER_BITS - 6), 0);
        self.blocks.clear();
        // The first one is not used.
        self.blocks.push(Block {
            hash: 0,
            start: 0,
            found: [None; MAX_BANDS],
            next: 0,
        });
        self.parts.clear();
        self.vectors.clear();
        self.vectors.resize(classes.len(), [NO_REPEAT; 4]);
        for index in searched {
            for part in 0..4 {
                self.add(source, position(index, part, width), [index as u32, part as u32]);
            }
        }

        let bands = previous.planes[0].height().div_ceil(BAND).min(MAX_BANDS);
        let next = AtomicUsize::new(0);
        let found = Mutex::new(Vec::with_capacity(bands));
        workers.run(workers.threads().min(bands), &|| loop {
            let band = next.fetch_add(1, Ordering::Relaxed);
            if band >= bands {
                return;
            }
            let places = self.search(source, previous, band);
            found
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push((band, places));
        });
        for (band, places) in found.into_inner().unwrap_or_else(PoisonError::into_inner) {
            for (block, place) in places {
                self.blocks[block as usize].found[band] = Some(place);
            }
        }

        let (new, old) = (&source.planes[0], &previous.planes[0]);
        for &[index, part, block] in &self.parts {
            let [index, part] = [index as usize, part as usize];
            let block = &self.blocks[block as usize];
            let to = position(index, part, width).map(|position| position as i32);
            // The vector of a neighbor needs fewer bits, and a whole word can come from the same place.
            let left = if part % 2 == 1 {
                self.vectors[index][part - 1]
            } else if index % width > 0 {
                self.vectors[index - 1][part + 1]
            } else {
                NO_REPEAT
            };
            let above = if part >= 2 {
                self.vectors[index][part - 2]
            } else if index >= width {
                self.vectors[index - width][part + 2]
            } else {
                NO_REPEAT
            };
            let same = [left, above]
                .into_iter()
                .filter(|&vector| vector != NO_REPEAT)
                .find(|vector| {
                    let [x, y] = [to[0] + i32::from(vector[0]), to[1] + i32::from(vector[1])];
                    let is_inside = |start: i32, size: usize| start >= 0 && start as usize + SIDE <= size;
                    if !is_inside(x, old.width()) || !is_inside(y, old.height()) {
                        return false;
                    }
                    let rows = std::array::from_fn(|row| read(&new.samples()[block.start + row * new.stride()..]));
                    is_same(old.samples(), old.stride(), old.position(x as usize, y as usize), &rows)
                });
            if let Some(vector) = same {
                self.vectors[index][part] = vector;
                continue;
            }
            let mut shortest = i32::MAX;
            for from in block.found.into_iter().flatten() {
                let offset = [i32::from(from[0]) - to[0], i32::from(from[1]) - to[1]];
                let [columns, rows] = offset.map(i32::abs);
                if columns <= MAX_COLUMNS && rows < limit && columns + rows < shortest {
                    shortest = columns + rows;
                    self.vectors[index][part] = offset.map(|offset| offset as i16);
                }
            }
        }
        true
    }

    /// Adds a block of the source, unless there is nothing to see on it.
    fn add(&mut self, source: &Picture, [x, y]: [usize; 2], [index, part]: [u32; 2]) {
        let plane = &source.planes[0];
        let start = plane.position(x, y);
        let rows: [u64; SIDE] = std::array::from_fn(|row| read(&plane.samples()[start + row * plane.stride()..]));
        if rows.iter().all(|&row| is_flat(row)) {
            return;
        }
        let hash = hash_block(&rows);
        let first = self.table[place(hash)];
        let mut at = first;
        for _ in 0..MAX_COMPARED {
            if at == 0 {
                break;
            }
            let block = &self.blocks[at as usize];
            if block.hash == hash && is_same(plane.samples(), plane.stride(), block.start, &rows) {
                self.parts.push([index, part, at]);
                return;
            }
            at = block.next;
        }
        let block = self.blocks.len() as u32;
        self.blocks.push(Block {
            hash,
            start,
            found: [None; MAX_BANDS],
            next: first,
        });
        self.table[place(hash)] = block;
        let (word, bit) = filter_bit(hash);
        self.filter[word] |= bit;
        self.parts.push([index, part, block]);
    }

    /// Finds the blocks that start in a band of the previous image, and where.
    fn search(&self, source: &Picture, previous: &Picture, band: usize) -> Vec<(u32, [u16; 2])> {
        let search = Search {
            repeats: self,
            source,
            previous,
            band,
        };
        match Avx2::detect() {
            Some(avx2) => avx2.run(search),
            None => self.search_band(source, previous, band),
        }
    }

    #[inline(always)]
    fn search_band(&self, source: &Picture, previous: &Picture, band: usize) -> Vec<(u32, [u16; 2])> {
        let filter: &[u64; 1 << (FILTER_BITS - 6)] = self.filter[..].try_into().expect("the size of the filter");
        let (new, old) = (&source.planes[0], &previous.planes[0]);
        let mut is_found = vec![false; self.blocks.len()];
        let mut found = Vec::new();
        let mut hashes = Hashes::new(old.width());
        for y in band * BAND..((band + 1) * BAND + SIDE - 1).min(old.height()) {
            let row = &old.samples()[old.position(0, y)..][..old.width()];
            let Some(hashes) = hashes.add(row) else {
                continue;
            };
            let top = y + 1 - SIDE;
            for (group, hashes) in hashes.chunks(GROUP).enumerate() {
                // Most of the time, there is nothing in the whole group.
                let has_bit = |hash: u32| {
                    let (word, bit) = filter_bit(hash);
                    filter[word] & bit != 0
                };
                if !hashes.iter().fold(false, |any, &hash| any | has_bit(hash)) {
                    continue;
                }
                for (x, &hash) in hashes.iter().enumerate() {
                    if !has_bit(hash) {
                        continue;
                    }
                    let x = GROUP * group + x;
                    let mut at = self.table[place(hash)];
                    for _ in 0..MAX_COMPARED {
                        if at == 0 {
                            break;
                        }
                        let block = &self.blocks[at as usize];
                        if block.hash == hash {
                            if !is_found[at as usize] {
                                let rows =
                                    std::array::from_fn(|row| read(&new.samples()[block.start + row * new.stride()..]));
                                if is_same(old.samples(), old.stride(), old.position(x, top), &rows) {
                                    is_found[at as usize] = true;
                                    found.push((at, [x as u16, top as u16]));
                                }
                            }
                            break;
                        }
                        at = block.next;
                    }
                }
            }
        }
        found
    }
}

fn is_same(samples: &[u8], stride: usize, start: usize, rows: &[u64; SIDE]) -> bool {
    rows.iter()
        .enumerate()
        .all(|(row, &expected)| read(&samples[start + row * stride..]) == expected)
}

/// Column and row of the first sample of a block.
fn position(index: usize, part: usize, width: usize) -> [usize; 2] {
    [
        16 * (index % width) + SIDE * (part % 2),
        16 * (index / width) + SIDE * (part / 2),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_a_block_anywhere() {
        let (width, height) = (12, 60);
        let new_picture = || Picture::new(width, height).expect("the picture is small");
        let (mut source, mut previous) = (new_picture(), new_picture());
        let noise = |x: usize, y: usize| (((x * 7919 + y * 104_729) * 40_503) >> 7) as u8;
        let draw = |picture: &mut Picture, [left, top]: [usize; 2]| {
            for (y, x) in (0..8).flat_map(|y| (0..8).map(move |x| (y, x))) {
                let at = picture.planes[0].position(left + x, top + y);
                picture.planes[0].samples_mut()[at] = noise(x, y);
            }
        };
        draw(&mut source, [40, 824]);
        // The nearest one is not the first.
        draw(&mut previous, [150, 3]);
        draw(&mut previous, [93, 901]);
        let mut repeats = Repeats::default();
        let workers = Workers::new(2);
        let classes = vec![Class::Changed; width * height];
        assert!(repeats.find(&workers, &source, &previous, width, 900, &classes, |_| true));
        for (index, vectors) in repeats.vectors.iter().enumerate() {
            for (part, &vector) in vectors.iter().enumerate() {
                let expected = if position(index, part, width) == [40, 824] {
                    [53, 77]
                } else {
                    NO_REPEAT
                };
                assert_eq!(vector, expected);
            }
        }
        assert!(!repeats.find(&workers, &source, &previous, width, 500, &classes, |index| index < 11));
    }
}
