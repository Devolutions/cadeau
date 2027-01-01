//! Finds parts of the picture that moved by whole samples, such as scrolled text and dragged windows.
//!
//! A hash of the 8x8 samples from each position chooses some positions. The choice only depends on the samples, so a part
//! that moves has the same ones. Each square of the new picture that also exists in the previous one, once, votes for a
//! motion. The motions with the most votes are then tried for all blocks. The cost only depends on the size of the parts
//! that changed.
//!
//! In a terminal or a table, most squares exist at several places. Then longer rows of samples vote for a vertical motion:
//! each one votes for all its places, and only the true motion gets votes from all of them.

use std::ops::Range;

use wide::{i16x8, CmpEq};

use super::changes::Changes;
use super::memory::{filled, reserve, resize, OutOfMemory};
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
#[derive(Debug, Clone)]
pub struct MoveFinder {
    squares: Table<Position>,
    votes: Table<u32>,
    rows: HashRows,
    lines: LineMatcher,
    last: Chosen,
}

/// The squares that the hash chose in the last picture: the next frame often needs them again.
#[derive(Debug, Clone, Default)]
struct Chosen {
    squares: Vec<ChosenSquare>,
    /// The superblocks whose squares are there.
    is_known: Vec<bool>,
}

#[derive(Debug, Clone, Copy)]
struct ChosenSquare {
    key: u64,
    x: u16,
    y: u16,
}

impl Chosen {
    /// The table has no room for more.
    const MOST: usize = 1 << Table::<Position>::BITS;

    fn start(&mut self, superblock_count: usize) -> Result<(), OutOfMemory> {
        self.squares.clear();
        reserve(&mut self.squares, Self::MOST)?;
        self.is_known.clear();
        resize(&mut self.is_known, superblock_count, true)
    }

    fn add(&mut self, square: ChosenSquare) {
        if self.squares.len() < Self::MOST {
            self.squares.push(square);
        } else {
            self.is_known.clear();
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Position {
    x: u16,
    y: u16,
    /// The square is at several places.
    is_repeated: bool,
}

impl MoveFinder {
    pub fn new() -> Result<Self, OutOfMemory> {
        Ok(Self {
            squares: Table::new()?,
            votes: Table::new()?,
            rows: HashRows::default(),
            lines: LineMatcher::default(),
            last: Chosen::default(),
        })
    }

    /// Forgets the last picture: the next call of [`Self::find`] is not with the picture after it.
    pub fn forget(&mut self) {
        self.last.is_known.clear();
    }

    /// Returns the most frequent motions in the parts that changed, from the first one. `previous` is the `current` of
    /// the last call, unless there was a call of [`Self::forget`] since.
    ///
    /// `is_film` says which superblocks to ignore: the squares of a film are never exactly somewhere else.
    pub fn find(
        &mut self,
        previous: Samples<'_>,
        current: Samples<'_>,
        (width, height): (usize, usize),
        changes: &Changes,
        is_film: impl Fn(usize, usize) -> bool,
    ) -> Result<Vec<Move>, OutOfMemory> {
        self.squares.clear();
        self.votes.clear();
        if width < SIDE + LANES + 1 || height < SIDE {
            return Ok(Vec::new());
        }
        let (superblock_rows, superblock_columns) = changes.size();
        let is_used = |row: usize, column: usize| changes.superblock(row, column) != 0 && !is_film(row, column);

        let squares = &mut self.squares;
        let mut add = |key: u64, x: u16, y: u16| {
            let position = Position {
                x,
                y,
                is_repeated: false,
            };
            if let Some(other) = squares.insert(key, position) {
                other.is_repeated = true;
            }
        };
        let is_known = |row: usize, column: usize| {
            let is_known = self.last.is_known.get(row * superblock_columns + column);
            is_known.is_some_and(|is_known| *is_known)
        };
        for square in &self.last.squares {
            let (row, column) = (usize::from(square.y) / SUPERBLOCK, usize::from(square.x) / SUPERBLOCK);
            if is_known(row, column) && is_used(row, column) {
                add(square.key, square.x, square.y);
            }
        }
        let is_missing = |row: usize, column: usize| is_used(row, column) && !is_known(row, column);
        for (rows, columns) in areas(changes.size(), &is_missing, width, height) {
            self.rows.choose(previous, rows, columns, |x, y| {
                add(square_key(previous.at(x, y)), x as u16, y as u16);
            });
        }

        self.last.start(superblock_rows * superblock_columns)?;
        for (index, is_known) in self.last.is_known.iter_mut().enumerate() {
            *is_known = is_used(index / superblock_columns, index % superblock_columns);
        }
        let mut repeated_count = 0;
        for (rows, columns) in areas(changes.size(), &is_used, width, height) {
            let (squares, votes, last) = (&self.squares, &mut self.votes, &mut self.last);
            self.rows.choose(current, rows, columns, |x, y| {
                let key = square_key(current.at(x, y));
                last.add(ChosenSquare {
                    key,
                    x: x as u16,
                    y: y as u16,
                });
                let Some(place) = squares.get(key) else {
                    return;
                };
                repeated_count += u32::from(place.is_repeated);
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

        let mut best: Vec<(u64, u32)> = Vec::new();
        for (key, count) in self.votes.iter().filter(|(_, count)| *count >= MIN_VOTES) {
            // The key makes the order the same each time.
            let is_better =
                |other: &(u64, u32)| (std::cmp::Reverse(other.1), other.0) < (std::cmp::Reverse(count), key);
            best.insert(best.iter().take_while(|other| is_better(other)).count(), (key, count));
            best.truncate(MAX_MOVES);
        }
        let most_votes = best.first().map_or(0, |(_, count)| *count);
        let moves = best.iter().map(|(key, _)| Move {
            x: (key >> 16) as i32 - LIMIT,
            y: (key & 0xFFFF) as i32 - LIMIT,
        });
        let mut moves: Vec<_> = moves.collect();
        if repeated_count >= MIN_VOTES && repeated_count > most_votes {
            if let Some(found) = self.lines.find(previous, current, (width, height), changes)? {
                moves.retain(|other| *other != found);
                moves.insert(0, found);
                moves.truncate(MAX_MOVES);
            }
        }
        Ok(moves)
    }
}

/// Finds a vertical motion from rows of samples as wide as a superblock.
#[derive(Debug, Clone, Default)]
struct LineMatcher {
    /// The keys of the rows of the previous picture, with their positions, in order.
    keys: Vec<(u64, u16)>,
    /// Those of the new picture.
    new_keys: Vec<(u64, u16)>,
    /// Votes for each motion, from `-LIMIT`.
    votes: Vec<u32>,
}

impl LineMatcher {
    fn find(
        &mut self,
        previous: Samples<'_>,
        current: Samples<'_>,
        (width, height): (usize, usize),
        changes: &Changes,
    ) -> Result<Option<Move>, OutOfMemory> {
        /// Columns of superblocks to look at: those that changed the most.
        const COLUMNS: usize = 8;
        /// Rows that are at more places say nothing.
        const MAX_PLACES: usize = 64;
        /// Rows that the motion explains at least: about two lines of text.
        const MIN_ROWS: u32 = 16;

        let mut columns = Vec::new();
        reserve(&mut columns, width / SUPERBLOCK)?;
        columns.extend((0..width / SUPERBLOCK).map(|column| {
            let changed = (0..changes.row_count()).filter(|row| changes.superblock(*row, column) != 0);
            (std::cmp::Reverse(changed.count()), column)
        }));
        columns.sort_unstable();
        self.votes.clear();
        resize(&mut self.votes, 2 * LIMIT as usize + 1, 0)?;
        for (count, column) in columns.into_iter().take(COLUMNS) {
            if count.0 == 0 {
                break;
            }
            let has_changed = |y: &usize| changes.superblock(y / SUPERBLOCK, column) != 0;
            for (keys, samples) in [(&mut self.keys, previous), (&mut self.new_keys, current)] {
                let samples = samples.at(column * SUPERBLOCK, 0);
                let rows = (0..height).filter(has_changed);
                keys.clear();
                reserve(keys, height)?;
                keys.extend(rows.filter_map(|y| Some((line_key(samples.row(y, SUPERBLOCK))?, y as u16))));
            }
            self.keys.sort_unstable();
            for &(key, y) in &self.new_keys {
                let start = self.keys.partition_point(|other| other.0 < key);
                let places = self.keys[start..].iter().take_while(|other| other.0 == key);
                if places.clone().take(MAX_PLACES + 1).count() > MAX_PLACES {
                    continue;
                }
                for (_, place) in places {
                    let index = i32::from(*place) - i32::from(y) + LIMIT;
                    if let Some(votes) = usize::try_from(index).ok().and_then(|index| self.votes.get_mut(index)) {
                        *votes += 1;
                    }
                }
            }
        }
        // The shortest one when several motions explain as much.
        let motions = (-LIMIT..=LIMIT).zip(&self.votes);
        let best = motions.max_by_key(|(y, votes)| (**votes, std::cmp::Reverse(y.abs()), *y));
        let best = best.filter(|(y, votes)| *y != 0 && **votes >= MIN_ROWS);
        Ok(best.map(|(y, _)| Move { x: 0, y }))
    }
}

/// Number for a row of samples. `None` when they are all the same.
fn line_key(samples: &[u8]) -> Option<u64> {
    let first = u64::from_ne_bytes([*samples.first()?; 8]);
    let (mut key, mut is_flat) = (0u64, true);
    for values in samples.chunks_exact(8) {
        let value = u64::from_le_bytes(values.try_into().expect("there are 8 samples"));
        is_flat &= value == first;
        key = (key.rotate_left(29) ^ value).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }
    (!is_flat).then_some(key ^ key >> 32)
}

/// Returns the rows and columns of each group of superblocks that is used. Squares can start there. The number of columns
/// is a multiple of 8, as the width.
fn areas<'a>(
    (superblock_rows, superblock_columns): (usize, usize),
    is_used: &'a impl Fn(usize, usize) -> bool,
    width: usize,
    height: usize,
) -> impl Iterator<Item = (Range<usize>, Range<usize>)> + 'a {
    let last_x = width - SIDE - LANES;
    let last_y = height - SIDE + 1;
    (0..superblock_rows).flat_map(move |row| {
        let is_used = move |column: &usize| is_used(row, *column);
        let mut column = 0;
        std::iter::from_fn(move || {
            let start = (column..superblock_columns).find(is_used)?;
            column = start + (start..superblock_columns).take_while(is_used).count();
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

/// Columns whose hashes are made together: their rows fit in the fastest cache.
const GROUP: usize = 512;
/// Vectors for each row of a group.
const VECTORS: usize = GROUP / LANES;

/// The last rows of the partial hashes: of 1, 2 and 4 rows of samples.
#[derive(Debug, Clone)]
struct HashRows {
    one: [i16x8; VECTORS],
    two: [[i16x8; VECTORS]; 2],
    four: [[i16x8; VECTORS]; 4],
}

impl Default for HashRows {
    fn default() -> Self {
        let row = [i16x8::ZERO; VECTORS];
        Self {
            one: row,
            two: [row; 2],
            four: [row; 4],
        }
    }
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
        if rows.is_empty() {
            return;
        }
        for start in columns.clone().step_by(GROUP) {
            self.choose_group(samples, rows.clone(), start..columns.end.min(start + GROUP), &mut found);
        }
    }

    fn choose_group(
        &mut self,
        samples: Samples<'_>,
        rows: Range<usize>,
        columns: Range<usize>,
        found: &mut impl FnMut(usize, usize),
    ) {
        /// Odd numbers. The hash of twice as many samples is the one of the first half times a power, plus the other one.
        const ROW_FACTOR: i16 = 0x6A35;
        const COLUMN_FACTOR: i16 = 0x3C6F;
        /// Samples after a square that the hashes of a row need.
        const MARGIN: usize = 2 * LANES;

        /// Joins the hashes of the samples before with those of the next ones.
        #[inline(always)]
        fn join(before: &[i16], after: &[i16], factor: i16, out: &mut [i16]) {
            for ((before, after), out) in before.iter().zip(after).zip(out) {
                *out = before.wrapping_mul(factor).wrapping_add(*after);
            }
        }
        let load = |values: &[i16]| i16x8::new(values.try_into().expect("the chunks have 8 values"));
        let power = |factor: i16, exponent| i16x8::splat(factor.wrapping_pow(exponent));
        let row_factor = power(ROW_FACTOR, 4);
        let column_factors = [1, 2, 4].map(|exponent| power(COLUMN_FACTOR, exponent));

        let count = columns.len();
        let (mut first, mut second) = ([0i16; GROUP + MARGIN], [0i16; GROUP + MARGIN]);
        let (first, second) = (&mut first[..count + MARGIN - 2], &mut second[..count + MARGIN - 4]);
        for y in rows.start..rows.end + SIDE - 1 {
            let height = y - rows.start;
            let line = samples.at(columns.start, y).row(0, count + MARGIN);
            // Differences between samples, so that flat rows give 0.
            for (((out, a), b), c) in first.iter_mut().zip(line).zip(&line[1..]).zip(&line[2..]) {
                let [a, b, c] = [a, b, c].map(|sample| i16::from(*sample));
                *out = (b - a).wrapping_mul(ROW_FACTOR).wrapping_add(c - b);
            }
            join(first, &first[2..], ROW_FACTOR.wrapping_pow(2), second);

            let rows = second.chunks_exact(LANES).zip(second[4..].chunks_exact(LANES));
            let (one, two, four) = (&mut self.one, &mut self.two[height % 2], &mut self.four[height % 4]);
            let partial = one.iter_mut().zip(two).zip(four);
            for (group, ((before, after), ((one, two), four))) in rows.zip(partial).enumerate().take(count / LANES) {
                let last = std::mem::replace(one, load(before) * row_factor + load(after));
                let last = std::mem::replace(two, last * column_factors[0] + *one);
                let last = std::mem::replace(four, last * column_factors[1] + *two);
                let hash = last * column_factors[2] + *four;
                let mut chosen = (hash & i16x8::splat(CHOICE_MASK))
                    .cmp_eq(i16x8::splat(CHOICE))
                    .move_mask();
                if height + 1 < SIDE {
                    continue;
                }
                while chosen != 0 {
                    found(
                        columns.start + group * LANES + chosen.trailing_zeros() as usize,
                        y + 1 - SIDE,
                    );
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
    /// The other ones.
    used: Vec<u16>,
}

impl<T: Copy + Default> Table<T> {
    const BITS: u32 = 15;
    /// How many cells are tried for a key.
    const TRIES: usize = 8;

    fn new() -> Result<Self, OutOfMemory> {
        let mut used = Vec::new();
        reserve(&mut used, 1 << Self::BITS)?;
        Ok(Self {
            cells: filled((0, T::default()), 1 << Self::BITS)?,
            used,
        })
    }

    fn clear(&mut self) {
        for cell in self.used.drain(..) {
            self.cells[usize::from(cell)] = (0, T::default());
        }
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
        let start = places.start;
        let mut cells = self.cells[places].iter_mut().enumerate();
        let (index, cell) = cells.find(|(_, cell)| cell.0 == 0 || cell.0 == key)?;
        if cell.0 == key {
            return Some(&mut cell.1);
        }
        self.used.push((start + index) as u16);
        *cell = (key, value);
        None
    }

    fn iter(&self) -> impl Iterator<Item = (u64, T)> + '_ {
        self.used.iter().map(|cell| self.cells[usize::from(*cell)])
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
        find_with(&mut MoveFinder::new().unwrap(), previous, current)
    }

    fn find_with(finder: &mut MoveFinder, previous: &[u8], current: &[u8]) -> Vec<Move> {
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
        finder
            .find(previous, current, (WIDTH, HEIGHT), &changes, |_, _| false)
            .unwrap()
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
    fn hashes_are_those_of_the_samples() {
        const SIZE: (usize, usize) = (1104, 20);

        let samples: Vec<_> = page().into_iter().cycle().take(SIZE.0 * SIZE.1).collect();
        let samples = Samples::new(&samples, SIZE.0);
        let power = |factor: i16, exponent: usize| factor.wrapping_pow(exponent as u32);
        let hash = |x: usize, y: usize| {
            let mut hash = 0i16;
            for (row, column) in (0..64).map(|index| (index / 8, index % 8)) {
                let line = samples.row(y + row, SIZE.0);
                let difference = i16::from(line[x + column + 1]) - i16::from(line[x + column]);
                let factor = power(0x3C6F, 7 - row).wrapping_mul(power(0x6A35, 7 - column));
                hash = hash.wrapping_add(difference.wrapping_mul(factor));
            }
            hash
        };
        let (rows, columns) = (3..13, 64..SIZE.0 - 16);
        let places = rows.clone().flat_map(|y| columns.clone().map(move |x| (x, y)));
        let expected: Vec<_> = places.filter(|(x, y)| hash(*x, *y) & CHOICE_MASK == CHOICE).collect();
        let mut found = Vec::new();
        HashRows::default().choose(samples, rows, columns, |x, y| found.push((x, y)));
        found.sort_unstable_by_key(|(x, y)| (*y, *x));
        assert!(expected.len() > 20);
        assert_eq!(found, expected);
    }

    #[test]
    fn squares_of_the_last_picture_are_kept() {
        let page = page();
        let all = (0..HEIGHT, 0..WIDTH);
        let pages = [
            page.clone(),
            moved(&page, all.clone(), 0, 12),
            // Only a part of what changed before, and then more.
            moved(&page, (0..90, 100..WIDTH), 0, 24),
            moved(&page, all, 0, 36),
        ];
        let mut finder = MoveFinder::new().unwrap();
        let mut counts = Vec::new();
        for pages in pages.windows(2) {
            let found = find_with(&mut finder, &pages[0], &pages[1]);
            assert_eq!(found, find(&pages[0], &pages[1]));
            counts.push(found.len());
        }
        assert!(counts.contains(&1), "{counts:?}");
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

    /// A page made of the same few lines, in another order: no small square says how far it moved.
    #[test]
    fn repeated_lines_are_found() {
        const LINE: usize = 20;
        let page = page();
        let line = |number: usize| {
            let start = (number * number * 7 + number / 3) % 4 * LINE * WIDTH;
            &page[start..start + LINE * WIDTH]
        };
        let screen = |first: usize| -> Vec<u8> { (first..first + HEIGHT / LINE).flat_map(line).copied().collect() };
        for count in [1, 2, 3] {
            let y = (count * LINE) as i32;
            assert_eq!(find(&screen(5), &screen(5 + count)).first(), Some(&Move { x: 0, y }));
            assert_eq!(
                find(&screen(5 + count), &screen(5)).first(),
                Some(&Move { x: 0, y: -y })
            );
        }
    }

    #[test]
    fn small_pictures_have_no_moves() {
        let samples = [0; 64 * 64];
        let view = Samples::new(&samples, 64);
        let mut changes = Changes::default();
        for size in [(8, 8), (16, 8), (24, 8), (8, 64)] {
            changes.set_all(size.0, size.1).unwrap();
            let found = MoveFinder::new()
                .unwrap()
                .find(view, view, size, &changes, |_, _| false);
            assert_eq!(found, Ok(vec![]));
        }
    }
}
