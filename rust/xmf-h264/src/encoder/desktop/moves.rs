//! Finds the parts of the screen that moved.

use std::ops::Range;

use super::capture::Difference;
use super::coding::Class;
use super::config::MovedArea;
use crate::encoder::picture::Picture;

/// A part of the screen that moved has at least this number of macroblocks.
const MIN_MACROBLOCKS: usize = 8;
/// Largest number of macroblocks to look for, and how different their samples must be.
const MAX_ANCHORS: usize = 48;
const MIN_ANCHOR_DETAIL: i32 = 1000;
/// Number of samples of a row that are compared at first.
const KEY_LEN: usize = 16;
/// Number of places that are compared in full, and part of the macroblocks to look for that must come from there.
const MAX_OFFSETS: usize = 6;
const ANCHOR_DIVISOR: usize = 12;
/// Number of moves in a frame.
const MAX_MOVES: usize = 3;
/// Number of rows of a macroblock that must come from the same place for its vector to be worth a try.
const MIN_EQUAL_ROWS: u32 = 5;

/// How a macroblock compares with another place of the previous image.
enum Origin {
    Same,
    /// A part is the same.
    Near,
    Other,
}

/// Where the macroblocks come from.
pub(super) struct Moves<'a> {
    pub(super) source: &'a Picture,
    pub(super) previous: &'a Picture,
    /// Number of columns and rows of macroblocks.
    pub(super) size: [usize; 2],
    /// Longest vector, in samples.
    pub(super) limit: i32,
    pub(super) classes: &'a mut [Class],
    pub(super) offsets: &'a mut [[i16; 2]],
}

impl Moves<'_> {
    /// Uses an area of the caller.
    pub(super) fn add(&mut self, area: &MovedArea) {
        let to = area.to;
        let [width, height] = self.size.map(|size| 16 * size as i64);
        let offset = [
            i64::from(area.from[0]) - i64::from(to.left),
            i64::from(area.from[1]) - i64::from(to.top),
        ];
        let limit = i64::from(self.limit);
        if offset == [0; 2] || offset.iter().any(|offset| offset.abs() >= limit) {
            return;
        }
        // All the macroblocks that it touches.
        let range = |start: u32, len: u32, size: i64| {
            let end = (i64::from(start) + i64::from(len)).min(size);
            let start = i64::from(start).min(end);
            (start / 16) as usize..((end + 15) / 16) as usize
        };
        if to.width == 0 || to.height == 0 {
            return;
        }
        let (columns, rows) = (range(to.left, to.width, width), range(to.top, to.height, height));
        self.try_offset(columns, rows, offset.map(|offset| offset as i32));
    }

    /// Compares the macroblocks that changed with those at this distance.
    fn try_offset(&mut self, columns: Range<usize>, rows: Range<usize>, offset: [i32; 2]) {
        let width = self.size[0];
        for (y, x) in rows.flat_map(|y| columns.clone().map(move |x| (y, x))) {
            let index = y * width + x;
            if self.classes[index] != Class::Changed {
                continue;
            }
            match self.origin([x, y], offset) {
                Origin::Same => self.classes[index] = Class::Moved,
                Origin::Near => {}
                Origin::Other => continue,
            }
            self.offsets[index] = offset.map(|offset| offset as i16);
        }
    }

    fn origin(&self, mb: [usize; 2], offset: [i32; 2]) -> Origin {
        let mut from = [0; 2];
        for i in 0..2 {
            let position = 16 * mb[i] as i32 + offset[i];
            if !(0..=16 * (self.size[i] as i32 - 1)).contains(&position) {
                return Origin::Other;
            }
            from[i] = position as usize;
        }
        let equal_rows = |plane: usize, side: usize| {
            let (new, old) = (&self.source.planes[plane], &self.previous.planes[plane]);
            let half = plane.min(1);
            let new_at = new.position(mb[0] * side, mb[1] * side);
            let old_at = old.position(from[0] >> half, from[1] >> half);
            (0..side)
                .filter(|&row| {
                    new.samples()[new_at + row * new.stride()..][..side]
                        == old.samples()[old_at + row * old.stride()..][..side]
                })
                .count() as u32
        };
        let luma = equal_rows(0, 16);
        if luma < MIN_EQUAL_ROWS {
            return Origin::Other;
        }
        // The chroma between two samples is an average.
        let has_same_chroma =
            offset.iter().all(|offset| offset % 2 == 0) && equal_rows(1, 8) == 8 && equal_rows(2, 8) == 8;
        if luma == 16 && has_same_chroma {
            Origin::Same
        } else {
            Origin::Near
        }
    }

    /// Finds the parts that moved, for example because a window did, or because its content scrolled.
    pub(super) fn find(&mut self, differences: &[Difference]) {
        for _ in 0..MAX_MOVES {
            let Some((offset, columns, rows)) = self.find_offset(differences) else {
                return;
            };
            self.try_offset(columns, rows, offset);
        }
    }

    /// Finds where the most macroblocks come from. Also returns the columns and the rows of those that changed.
    fn find_offset(&self, differences: &[Difference]) -> Option<([i32; 2], Range<usize>, Range<usize>)> {
        let width = self.size[0];
        let (mut left, mut right, mut top, mut bottom) = (usize::MAX, 0, usize::MAX, 0);
        let mut anchors = Vec::new();
        for (y, classes) in self.classes.chunks_exact(width).enumerate() {
            if !classes.contains(&Class::Changed) {
                continue;
            }
            for (x, _) in classes.iter().enumerate().filter(|(_, &class)| class == Class::Changed) {
                (left, right) = (left.min(x), right.max(x + 1));
                (top, bottom) = (top.min(y), y + 1);
                if differences[y * width + x].detail >= MIN_ANCHOR_DETAIL {
                    anchors.push([x, y]);
                }
            }
        }
        if anchors.len() < MIN_MACROBLOCKS {
            return None;
        }
        let count = anchors.len().min(MAX_ANCHORS);
        for i in 0..count {
            anchors[i] = anchors[i * anchors.len() / count];
        }
        anchors.truncate(count);

        // The rows of these macroblocks, by their hash. One row out of 16 of the previous image is then enough.
        let mut table = [0u16; TABLE_LEN];
        let mut keys = Vec::with_capacity(16 * count);
        let plane = &self.source.planes[0];
        for [x, y] in anchors.iter().map(|anchor| anchor.map(|position| 16 * position)) {
            for y in y..y + 16 {
                let row = &plane.samples()[plane.position(x, y)..][..KEY_LEN];
                let hash = hash(row);
                if hash == hash_of_flat(row[0]) {
                    continue;
                }
                let slot = (hash >> (64 - TABLE_BITS)) as usize;
                if table[slot] == 0 {
                    keys.push((hash, [x as i32, y as i32]));
                    table[slot] = keys.len() as u16;
                }
            }
        }
        let mut votes: Vec<([i32; 2], u32)> = Vec::new();
        let plane = &self.previous.planes[0];
        for y in (16 * top..16 * bottom).step_by(16) {
            let row = &plane.samples()[plane.position(16 * left, y)..][..16 * (right - left)];
            for (x, samples) in row.windows(KEY_LEN).enumerate() {
                let hash = hash(samples);
                let slot = table[(hash >> (64 - TABLE_BITS)) as usize];
                if slot == 0 || keys[usize::from(slot) - 1].0 != hash {
                    continue;
                }
                let to = keys[usize::from(slot) - 1].1;
                let offset = [(16 * left + x) as i32 - to[0], y as i32 - to[1]];
                if offset == [0; 2] || offset.iter().any(|offset| offset.abs() >= self.limit) {
                    continue;
                }
                if let Some(vote) = votes.iter_mut().find(|vote| vote.0 == offset) {
                    vote.1 += 1;
                } else if votes.len() < MAX_VOTES {
                    votes.push((offset, 1));
                }
            }
        }
        votes.sort_by_key(|vote| std::cmp::Reverse(vote.1));
        let score = |offset: [i32; 2]| {
            let same = |anchor: &&[usize; 2]| matches!(self.origin(**anchor, offset), Origin::Same);
            anchors.iter().filter(same).count()
        };
        let candidates = votes.iter().take(MAX_OFFSETS).map(|vote| (score(vote.0), vote.0));
        let (score, offset) = candidates.max_by_key(|candidate| candidate.0)?;
        (score >= (count / ANCHOR_DIVISOR).max(2)).then_some((offset, left..right, top..bottom))
    }
}

/// Size of the table of the rows to look for.
const TABLE_BITS: u32 = 12;
const TABLE_LEN: usize = 1 << TABLE_BITS;
/// Largest number of places to compare.
const MAX_VOTES: usize = 256;

/// A number for the samples of [`KEY_LEN`] columns.
#[inline(always)]
fn hash(row: &[u8]) -> u64 {
    let half = |at: usize| u64::from_le_bytes(row[at..at + 8].try_into().expect("the size of a half"));
    (half(0).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ half(8)).wrapping_mul(0xD6E8_FEB8_6659_FD93)
}

fn hash_of_flat(sample: u8) -> u64 {
    hash(&[sample; KEY_LEN])
}
