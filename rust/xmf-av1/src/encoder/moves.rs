//! Finds parts of the picture that moved by whole samples, such as scrolled text and dragged windows.
//!
//! A hash of the 8x8 samples from each position chooses some positions. The choice only depends on the samples, so a part
//! that moves has the same ones. Each square of the new picture that also exists in the previous one, once, votes for a
//! motion. The motions with the most votes are then tried for all blocks. The cost only depends on the size of the parts
//! that changed.

use std::ops::Range;

use wide::{i16x8, CmpEq};

use super::changes::Changes;
use super::samples::Samples;

/// Side of the squares.
const SIDE: usize = 8;
/// Side of the superblocks.
const SUPERBLOCK: usize = 64;
const LANES: usize = 8;

/// Motions that are returned at most.
pub const MAX_MOVES: usize = 4;
/// Motions with less votes are ignored.
const MIN_VOTES: u32 = 4;
/// Motion vectors of the stream are shorter than this, in samples.
const LIMIT: i32 = 2047;

/// Bits of the hash that choose the positions: 1 of 64. Flat squares have the hash 0, and are never chosen.
const CHOICE_MASK: i16 = 0x7E00;
const CHOICE: i16 = 0x5400;

/// Motion to the place in the previous picture, in samples.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Move {
    pub x: i32,
    pub y: i32,
}

impl Move {
    /// Returns where a block comes from. `None` when a part of it is outside of the picture.
    pub fn apply(self, (x, y): (usize, usize), size: (usize, usize), end: (usize, usize)) -> Option<(usize, usize)> {
        let place = |position: usize, delta: i32, side: usize, end: usize| {
            let position = position.checked_add_signed(delta as isize)?;
            (position + side <= end).then_some(position)
        };
        Some((place(x, self.x, size.0, end.0)?, place(y, self.y, size.1, end.1)?))
    }

    /// Whether the chroma samples move by whole samples too.
    pub fn is_even(self) -> bool {
        (self.x | self.y) & 1 == 0
    }
}

/// Memory of the search.
#[derive(Debug, Clone, Default)]
pub struct MoveFinder {
    squares: Table<Position>,
    votes: Table<u32>,
    rows: HashRows,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Position {
    x: u16,
    y: u16,
    /// The square is at several places.
    is_repeated: bool,
}

impl MoveFinder {
    /// Returns the most frequent motions in the parts that changed, from the first one.
    pub fn find(
        &mut self,
        previous: Samples<'_>,
        current: Samples<'_>,
        (width, height): (usize, usize),
        changes: &Changes,
    ) -> Vec<Move> {
        self.squares.clear();
        self.votes.clear();
        if width < SIDE + LANES + 1 || height < SIDE {
            return Vec::new();
        }

        for (rows, columns) in changed_areas(changes, width, height) {
            let squares = &mut self.squares;
            self.rows.choose(previous, rows, columns, |x, y| {
                let position = Position {
                    x: x as u16,
                    y: y as u16,
                    is_repeated: false,
                };
                if let Some(other) = squares.insert(square_key(previous.at(x, y)), position) {
                    other.is_repeated = true;
                }
            });
        }
        for (rows, columns) in changed_areas(changes, width, height) {
            let (squares, votes) = (&self.squares, &mut self.votes);
            self.rows.choose(current, rows, columns, |x, y| {
                let Some(place) = squares.get(square_key(current.at(x, y))) else {
                    return;
                };
                let (dx, dy) = (i32::from(place.x) - x as i32, i32::from(place.y) - y as i32);
                if place.is_repeated || (dx, dy) == (0, 0) || dx.abs() > LIMIT || dy.abs() > LIMIT {
                    return;
                }
                let key = ((dx + LIMIT) as u64) << 16 | (dy + LIMIT) as u64;
                if let Some(count) = votes.insert(key, 1) {
                    *count += 1;
                }
            });
        }

        let mut moves: Vec<_> = self.votes.iter().filter(|(_, count)| *count >= MIN_VOTES).collect();
        // The key makes the order the same each time.
        moves.sort_unstable_by_key(|(key, count)| (std::cmp::Reverse(*count), *key));
        moves.truncate(MAX_MOVES);
        let moves = moves.iter().map(|(key, _)| Move {
            x: (key >> 16) as i32 - LIMIT,
            y: (key & 0xFFFF) as i32 - LIMIT,
        });
        moves.collect()
    }
}

/// Returns the rows and columns of each group of superblocks that changed. Squares can start there.
fn changed_areas(
    changes: &Changes,
    width: usize,
    height: usize,
) -> impl Iterator<Item = (Range<usize>, Range<usize>)> + '_ {
    let last_x = width - SIDE - LANES;
    let last_y = height - SIDE + 1;
    (0..changes.row_count()).flat_map(move |row| {
        let masks = changes.row(row);
        let mut column = 0;
        std::iter::from_fn(move || {
            let start = column + masks[column..].iter().position(|mask| *mask != 0)?;
            column = start + masks[start..].iter().take_while(|mask| **mask != 0).count();
            let rows = row * SUPERBLOCK..((row + 1) * SUPERBLOCK).min(last_y);
            Some((rows, start * SUPERBLOCK..(column * SUPERBLOCK).min(last_x)))
        })
    })
}

/// Number for the samples of a square.
fn square_key(samples: Samples<'_>) -> u64 {
    let rows = samples.rows::<SIDE>().take(SIDE);
    let key = rows.fold(0u64, |key, row| {
        (key.rotate_left(29) ^ u64::from_le_bytes(*row)).wrapping_mul(0x9E37_79B9_7F4A_7C15)
    });
    key ^ key >> 32
}

/// The last rows of the partial hashes: of 1, 2 and 4 rows of samples.
#[derive(Debug, Clone, Default)]
struct HashRows {
    one: [Vec<i16>; 2],
    two: [Vec<i16>; 4],
    four: [Vec<i16>; 8],
}

impl HashRows {
    /// Calls `found` with the position of each square that the hash chooses.
    fn choose(
        &mut self,
        samples: Samples<'_>,
        rows: Range<usize>,
        columns: Range<usize>,
        mut found: impl FnMut(usize, usize),
    ) {
        /// Odd numbers. The hash of twice as many samples is the one of the first half times a power, plus the other one.
        const ROW_FACTOR: i16 = 0x6A35;
        const COLUMN_FACTOR: i16 = 0x3C6F;
        const fn squared(factor: i16) -> i16 {
            factor.wrapping_mul(factor)
        }

        if rows.is_empty() || columns.is_empty() {
            return;
        }
        let groups = columns.len().div_ceil(LANES);
        let all = self.one.iter_mut().chain(&mut self.two).chain(&mut self.four);
        all.for_each(|row| row.resize(groups * LANES, 0));

        for y in rows.start..rows.end + SIDE - 1 {
            let line = samples.at(columns.start, y);
            let height = y - rows.start;
            let line = line.row(0, columns.len() + SIDE + LANES);
            for (group, out) in self.one[height % 2].chunks_exact_mut(LANES).enumerate() {
                let load = |offset: usize| -> i16x8 {
                    let bytes = line[group * LANES + offset..].first_chunk::<LANES>();
                    i16x8::new(bytes.expect("the row has these samples").map(i16::from))
                };
                // Differences between samples, so that flat rows give 0. Nine samples are enough for 8 of them.
                let values: [i16x8; 9] = std::array::from_fn(load);
                let one: [i16x8; 8] = std::array::from_fn(|index| values[index + 1] - values[index]);
                let factor = i16x8::splat(ROW_FACTOR);
                let two = [0, 2, 4, 6].map(|index| one[index] * factor + one[index + 1]);
                let factor = i16x8::splat(squared(ROW_FACTOR));
                let four = [0, 2].map(|index| two[index] * factor + two[index + 1]);
                let factor = i16x8::splat(squared(squared(ROW_FACTOR)));
                out.copy_from_slice((four[0] * factor + four[1]).as_array_ref());
            }

            /// Joins the hashes of the rows above with those of the next rows.
            #[inline(always)]
            fn join(above: &[i16], below: &[i16], factor: i16, out: &mut [i16]) {
                for ((above, below), out) in above.iter().zip(below).zip(out) {
                    *out = above.wrapping_mul(factor).wrapping_add(*below);
                }
            }
            let factor = COLUMN_FACTOR;
            join(
                &self.one[(height + 1) % 2],
                &self.one[height % 2],
                factor,
                &mut self.two[height % 4],
            );
            let factor = squared(factor);
            join(
                &self.two[(height + 2) % 4],
                &self.two[height % 4],
                factor,
                &mut self.four[height % 8],
            );
            if height + 1 < SIDE {
                continue;
            }
            let factor = i16x8::splat(squared(factor));
            let (above, below) = (&self.four[(height + 4) % 8], &self.four[height % 8]);
            let first_row = y + 1 - SIDE;
            for (group, (above, below)) in above.chunks_exact(LANES).zip(below.chunks_exact(LANES)).enumerate() {
                let load = |values: &[i16]| i16x8::new(values.try_into().expect("there are 8 values"));
                let hash = load(above) * factor + load(below);
                let is_chosen = (hash & i16x8::splat(CHOICE_MASK)).cmp_eq(i16x8::splat(CHOICE));
                let mut chosen = is_chosen.move_mask();
                while chosen != 0 {
                    let x = columns.start + group * LANES + chosen.trailing_zeros() as usize;
                    if x < columns.end {
                        found(x, first_row);
                    }
                    chosen &= chosen - 1;
                }
            }
        }
    }
}

/// Values with a key. What does not fit is lost.
#[derive(Debug, Clone)]
struct Table<T> {
    /// The key 0 is for the free cells.
    cells: Vec<(u64, T)>,
}

impl<T: Copy + Default> Default for Table<T> {
    fn default() -> Self {
        Self {
            cells: vec![(0, T::default()); 1 << Self::BITS],
        }
    }
}

impl<T: Copy + Default> Table<T> {
    const BITS: u32 = 15;
    /// How many cells are tried for a key.
    const TRIES: usize = 8;

    fn clear(&mut self) {
        self.cells.fill((0, T::default()));
    }

    /// Returns the cells where a key can be.
    fn places(key: u64) -> (u64, Range<usize>) {
        let key = key.max(1);
        let start = (key.wrapping_mul(0xD6E8_FEB8_6659_FD93) >> (64 - Self::BITS)) as usize;
        (key, start..(start + Self::TRIES).min(1 << Self::BITS))
    }

    fn get(&self, key: u64) -> Option<T> {
        let (key, places) = Self::places(key);
        let cells = self.cells[places].iter().take_while(|cell| cell.0 != 0);
        cells.clone().find(|cell| cell.0 == key).map(|cell| cell.1)
    }

    /// Adds a value, or returns the one that has the key.
    fn insert(&mut self, key: u64, value: T) -> Option<&mut T> {
        let (key, places) = Self::places(key);
        let cell = self.cells[places]
            .iter_mut()
            .find(|cell| cell.0 == 0 || cell.0 == key)?;
        if cell.0 == key {
            return Some(&mut cell.1);
        }
        *cell = (key, value);
        None
    }

    fn iter(&self) -> impl Iterator<Item = (u64, T)> + '_ {
        self.cells.iter().copied().filter(|cell| cell.0 != 0)
    }
}

#[cfg(test)]
mod tests {
    use super::super::changes::PictureView;
    use super::*;

    const WIDTH: usize = 320;
    const HEIGHT: usize = 200;

    /// Something like text: small dark marks on a clear background.
    fn page() -> Vec<u8> {
        let mut number = 0x1234_5678u32;
        let mut samples = vec![240; WIDTH * HEIGHT];
        for _ in 0..1500 {
            number ^= number << 13;
            number ^= number >> 17;
            number ^= number << 5;
            let (x, y) = (number as usize % (WIDTH - 4), (number >> 12) as usize % (HEIGHT - 6));
            for row in y..y + 6 {
                samples[row * WIDTH + x] = (number >> 24) as u8;
            }
            samples[y * WIDTH + x + 2] = 0;
        }
        samples
    }

    fn find(previous: &[u8], current: &[u8]) -> Vec<Move> {
        let chroma = vec![0; WIDTH * HEIGHT / 4];
        let view = |samples| PictureView {
            planes: [
                Samples::new(samples, WIDTH),
                Samples::new(&chroma, WIDTH / 2),
                Samples::new(&chroma, WIDTH / 2),
            ],
            width: WIDTH,
            height: HEIGHT,
        };
        let mut changes = Changes::default();
        changes.compare(&view(previous), &view(current));
        let (previous, current) = (Samples::new(previous, WIDTH), Samples::new(current, WIDTH));
        MoveFinder::default().find(previous, current, (WIDTH, HEIGHT), &changes)
    }

    /// Copies the samples of a rectangle from a place that is `x` and `y` away.
    fn moved(samples: &[u8], (rows, columns): (Range<usize>, Range<usize>), x: i32, y: i32) -> Vec<u8> {
        let mut out = samples.to_vec();
        for row in rows {
            for column in columns.clone() {
                let (from_x, from_y) = (column as i32 + x, row as i32 + y);
                let is_inside = (0..WIDTH as i32).contains(&from_x) && (0..HEIGHT as i32).contains(&from_y);
                out[row * WIDTH + column] = if is_inside {
                    samples[from_y as usize * WIDTH + from_x as usize]
                } else {
                    255
                };
            }
        }
        out
    }

    #[test]
    fn scrolling_is_found() {
        let page = page();
        let all = (0..HEIGHT, 0..WIDTH);
        for (x, y) in [(0, 1), (0, 37), (0, -120), (5, 0), (-63, 0), (17, -9)] {
            assert_eq!(
                find(&page, &moved(&page, all.clone(), x, y)).first(),
                Some(&Move { x, y })
            );
        }
        assert_eq!(find(&page, &page), []);
    }

    #[test]
    fn two_parts_can_move() {
        let page = page();
        let next = moved(&page, (0..HEIGHT, 0..150), 0, 16);
        let next = moved(&next, (0..HEIGHT, 180..WIDTH), 0, -11);
        let moves = find(&page, &next);
        assert!(
            moves.contains(&Move { x: 0, y: 16 }) && moves.contains(&Move { x: 0, y: -11 }),
            "{moves:?}"
        );
    }

    #[test]
    fn small_pictures_have_no_moves() {
        let samples = [0; 64 * 64];
        let view = Samples::new(&samples, 64);
        let mut changes = Changes::default();
        for size in [(8, 8), (16, 8), (24, 8), (8, 64)] {
            changes.set_all(size.0, size.1);
            assert_eq!(MoveFinder::default().find(view, view, size, &changes), []);
        }
    }
}
