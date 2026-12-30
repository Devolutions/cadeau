//! Looks at the squares of 8x8 of a picture, before anything is coded.
//!
//! The quantizer, the sizes of the blocks and their kinds are chosen from this. So the modes are only tried for the
//! blocks that are coded.

use super::changes::{Changes, PictureView};
use super::distortion::{is_equal, subtract, transformed_sum};
use super::history::{FrameChanges, MAX_OLDER};
use super::motion::MotionSearch;
use super::moves::Move;
use super::rate::{RateControl, Residuals};
use super::samples::Samples;
use crate::block::MAX_COLOURS;

/// Motions that are compared for the squares.
pub const MOTIONS: usize = 5;
/// The last one is only for films. It is not the same for all superblocks.
const LOCAL: usize = MOTIONS - 1;

/// Squares of 8x8 that a superblock with a film has. Dense text has a few.
const MIN_FILM_SQUARES: usize = 12;

/// Side of the squares.
pub const SQUARE: usize = 8;
/// Squares on a side of a superblock.
const SUPERBLOCK: usize = 8;

/// A set of luma values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Colours([u64; 4]);

impl Colours {
    #[inline(always)]
    fn insert(&mut self, value: u8) {
        self.0[usize::from(value >> 6)] |= 1 << (value & 63);
    }

    pub fn union(self, other: Self) -> Self {
        Self(std::array::from_fn(|index| self.0[index] | other.0[index]))
    }

    /// All the values. No palette can have them.
    const ALL: Self = Self([u64::MAX; 4]);

    pub fn count(self) -> usize {
        self.0.iter().map(|bits| bits.count_ones() as usize).sum()
    }
}

/// How to get the samples of a square or a block from the previous picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Origin {
    /// They are new.
    #[default]
    New,
    Unchanged,
    /// They moved. This is the index of the motion.
    Moved(u8),
    /// They are at the same place in an older picture. This is its index.
    Older(u8),
    /// Outside of the picture, where all samples are good.
    Outside,
}

/// What is known about a square of 8x8, or a larger one.
#[derive(Debug, Clone, Copy, Default)]
pub struct Square {
    pub origin: Origin,
    pub colours: Colours,
    /// How many samples are not like the one on the left, and not like the one above.
    pub edges: u32,
    /// Mean of the samples.
    pub mean: i32,
    /// Sum of the transformed differences with the mean.
    pub detail: u32,
    /// The same with the decoded previous picture: without motion, then with each of the first motions of the frame, and
    /// last with the one of the superblock.
    pub differences: [u32; MOTIONS],
}

impl Square {
    const OUTSIDE: Self = Self {
        origin: Origin::Outside,
        colours: Colours([0; 4]),
        edges: 0,
        mean: 0,
        detail: 0,
        differences: [0; MOTIONS],
    };

    /// About how many bits a palette without errors takes. `None` when there are too many colours.
    pub fn palette_bits(&self) -> Option<u32> {
        let count = self.colours.count();
        (2..=MAX_COLOURS)
            .contains(&count)
            .then(|| palette_bits(count, self.edges))
    }

    /// Whether it changed and looks like a film or a photo. There, most samples are not like those around, but text has a
    /// flat background. `count` is the number of squares of 8x8.
    pub fn is_film(&self, count: usize) -> bool {
        /// Edges in a square of 8x8, out of 128.
        const MIN_EDGES: u32 = 80;

        let is_natural = self.colours.count() > MAX_COLOURS && self.edges > MIN_EDGES * count as u32;
        self.origin == Origin::New && is_natural
    }

    /// Smallest sum of transformed differences with a prediction.
    pub fn residual(&self) -> u32 {
        self.differences.into_iter().fold(self.detail, u32::min)
    }

    /// Puts four squares together.
    pub fn merge(squares: [&Self; 4]) -> Self {
        let mut all = Self {
            origin: Origin::Outside,
            ..Self::OUTSIDE
        };
        let mut count = 0;
        for square in squares.into_iter().filter(|square| square.origin != Origin::Outside) {
            all.origin = match all.origin {
                Origin::Outside => square.origin,
                origin if origin == square.origin => origin,
                _ => Origin::New,
            };
            all.colours = all.colours.union(square.colours);
            all.edges += square.edges;
            all.mean += square.mean;
            all.detail += square.detail;
            for (sum, difference) in all.differences.iter_mut().zip(square.differences) {
                *sum = sum.saturating_add(difference);
            }
            count += 1;
        }
        if count > 0 {
            all.mean /= count;
        }
        for square in squares.into_iter().filter(|square| square.origin != Origin::Outside) {
            // Scale of the transformed sum of a flat square.
            all.detail += 16 * square.mean.abs_diff(all.mean);
        }
        all
    }
}

/// About how many bits a palette and its indices take, from recorded screens.
pub fn palette_bits(colours: usize, edges: u32) -> u32 {
    10 * colours as u32 + edges * 3 / 4
}

/// The pictures of a frame, and what is known about them.
#[derive(Debug, Clone, Copy)]
pub struct Pictures<'a> {
    pub source: PictureView<'a>,
    /// The source of the previous picture, and its decoded luma plane.
    pub previous: Option<(PictureView<'a>, Samples<'a>)>,
    pub changes: &'a Changes,
    /// Motions of large parts of the screen.
    pub moves: &'a [Move],
    /// The sources of older pictures.
    pub older: &'a [PictureView<'a>],
}

/// The squares of a picture.
#[derive(Debug, Clone, Default)]
pub struct Analysis {
    squares: Vec<Square>,
    columns: usize,
    rows: usize,
    /// The superblock where the next refinement starts.
    next_refinement: usize,
    /// The superblocks that have squares to refine.
    refined: Vec<bool>,
    moved_count: usize,
    older_counts: [usize; MAX_OLDER],
    new_count: usize,
    film_count: usize,
    /// The superblocks that look like a film.
    films: Vec<bool>,
    /// Motion of each of them.
    motions: Vec<Option<Move>>,
}

impl Analysis {
    /// Looks at the squares that changed, and returns what they need.
    pub fn run(&mut self, pictures: &Pictures<'_>) -> Residuals {
        (self.columns, self.rows) = (pictures.source.width / SQUARE, pictures.source.height / SQUARE);
        self.squares.clear();
        let unchanged = Square {
            origin: Origin::Unchanged,
            colours: Colours::ALL,
            ..Square::OUTSIDE
        };
        self.squares.resize(self.columns * self.rows, unchanged);
        self.refined.clear();
        self.refined.resize(
            self.columns.div_ceil(SUPERBLOCK) * self.rows.div_ceil(SUPERBLOCK),
            false,
        );
        (self.moved_count, self.film_count, self.new_count) = (0, 0, 0);
        self.older_counts = [0; MAX_OLDER];
        self.motions.resize(self.refined.len(), None);
        self.films.clear();
        self.films.resize(self.refined.len(), false);
        let mut residuals = Residuals::default();
        for superblock_row in 0..pictures.changes.row_count() {
            for (superblock_column, mask) in pictures.changes.row(superblock_row).iter().enumerate() {
                let superblock = (superblock_row, superblock_column);
                let mut film_count = 0;
                for (row, column) in self.squares_of(superblock, *mask) {
                    let square = look(pictures, (row, column), true);
                    match square.origin {
                        Origin::Moved(_) => self.moved_count += 1,
                        Origin::Older(index) => self.older_counts[usize::from(index)] += 1,
                        _ => self.new_count += 1,
                    }
                    film_count += usize::from(square.is_film(1));
                    self.squares[row * self.columns + column] = square;
                }
                self.film_count += film_count;
                self.find_motion(pictures, superblock, *mask, film_count);
                let index = superblock_row * self.columns.div_ceil(SUPERBLOCK) + superblock_column;
                self.films[index] = film_count >= MIN_FILM_SQUARES;
                for (row, column) in self.squares_of(superblock, *mask) {
                    add_residual(&self.squares[row * self.columns + column], &mut residuals);
                }
            }
        }
        residuals
    }

    /// The positions of the squares of a superblock that are in a mask, and in the picture.
    fn squares_of(&self, (row, column): (usize, usize), mask: u64) -> impl Iterator<Item = (usize, usize)> {
        let (rows, columns) = (self.rows, self.columns);
        let bits = std::iter::successors(Some(mask), |mask| Some(mask & mask.wrapping_sub(1)));
        bits.take_while(|mask| *mask != 0)
            .map(move |mask| {
                let bit = mask.trailing_zeros() as usize;
                (row * SUPERBLOCK + bit / 8, column * SUPERBLOCK + bit % 8)
            })
            .filter(move |place| place.0 < rows && place.1 < columns)
    }

    /// Finds the motion of a superblock that looks like a film, and compares its squares with it.
    fn find_motion(&mut self, pictures: &Pictures<'_>, (row, column): (usize, usize), mask: u64, film_count: usize) {
        const MIN_SQUARES: usize = 8;
        const FIRST_STEP: i32 = 16;

        let superblock_columns = self.columns.div_ceil(SUPERBLOCK);
        let index = row * superblock_columns + column;
        let last = self.motions[index].take();
        let Some((_, reference)) = pictures.previous.filter(|_| film_count >= MIN_SQUARES) else {
            return;
        };
        let source = pictures.source.planes[0];
        let end = (pictures.source.width, pictures.source.height);
        let position = (column * SUPERBLOCK * SQUARE, row * SUPERBLOCK * SQUARE);
        let side = |start: usize, end: usize| 1 << (end - start).min(SUPERBLOCK * SQUARE).ilog2();
        let size = (side(position.0, end.0), side(position.1, end.1));
        let search = MotionSearch::new(source, reference, size, position, end, Move::default(), 0);
        let Some(mut found) = search.compare(Move::default()) else {
            return;
        };
        let left = (column > 0).then(|| self.motions[index - 1]).flatten();
        let above = (row > 0).then(|| self.motions[index - superblock_columns]).flatten();
        for motion in [last, left, above]
            .into_iter()
            .flatten()
            .chain(pictures.moves.iter().copied())
        {
            found = search.compare(motion).map_or(found, |other| found.or(other));
        }
        let motion = search.refine(found, FIRST_STEP).motion;
        self.motions[index] = Some(motion);
        for (row, column) in self.squares_of((row, column), mask) {
            let square = &mut self.squares[row * self.columns + column];
            if square.origin == Origin::New {
                square.differences[LOCAL] =
                    difference(pictures.source.planes[0], reference, (row, column), motion, end);
            }
        }
    }

    /// Whether a superblock looks like a film. The position is in squares.
    pub fn has_film_at(&self, row: usize, column: usize) -> bool {
        self.films[row / SUPERBLOCK * self.columns.div_ceil(SUPERBLOCK) + column / SUPERBLOCK]
    }

    /// The motion of a superblock that looks like a film. The position is in squares.
    pub fn motion(&self, row: usize, column: usize) -> Option<Move> {
        self.motions[row / SUPERBLOCK * self.columns.div_ceil(SUPERBLOCK) + column / SUPERBLOCK]
    }

    /// Chooses squares that did not change, but whose quality is bad: they are coded again when there are enough saved
    /// bits. `qualities` has the quantizer of each square.
    pub fn refine(&mut self, pictures: &Pictures<'_>, qualities: &[u8], rate: &RateControl, residuals: &mut Residuals) {
        /// More would take too much time.
        const MAX_SQUARES: usize = 2000;

        let bits = rate.refinement_bits();
        if bits <= 0.0 || pictures.previous.is_none() {
            return;
        }
        let columns = self.columns.div_ceil(SUPERBLOCK);
        let count = columns * self.rows.div_ceil(SUPERBLOCK);
        // Smaller differences are not worth the bits.
        const MIN_GAIN: u8 = 25;
        let quantizer = rate.steady_quantizer();
        let mut chosen = Residuals::default();
        let mut chosen_count = 0;
        for index in 0..count {
            let superblock = (self.next_refinement + index) % count;
            let (first_row, first_column) = (superblock / columns * SUPERBLOCK, superblock % columns * SUPERBLOCK);
            for row in first_row..self.rows.min(first_row + SUPERBLOCK) {
                for column in first_column..self.columns.min(first_column + SUPERBLOCK) {
                    let index = row * self.columns + column;
                    let is_bad = qualities[index] > quantizer.saturating_add(MIN_GAIN);
                    if is_bad && self.squares[index].origin == Origin::Unchanged {
                        let square = look(pictures, (row, column), false);
                        add_residual(&square, &mut chosen);
                        self.squares[index] = square;
                        chosen_count += 1;
                        self.refined[superblock] = true;
                    }
                }
            }
            if chosen_count > MAX_SQUARES || chosen_count > 0 && chosen.bits(quantizer) > bits {
                self.next_refinement = superblock + 1;
                break;
            }
        }
        residuals.append(&chosen);
    }

    /// Whether a superblock has squares to refine. The position is in squares.
    pub fn is_refined(&self, row: usize, column: usize) -> bool {
        self.refined[row / SUPERBLOCK * self.columns.div_ceil(SUPERBLOCK) + column / SUPERBLOCK]
    }

    /// Whether a part of the picture looks like a film or a photo.
    pub fn has_film(&self) -> bool {
        self.film_count > self.squares.len() / 64
    }

    /// Whether what is new is mostly a film: its flat parts do not look like one.
    pub fn has_new_film(&self) -> bool {
        self.has_film() && self.film_count * 8 > self.new_count
    }

    pub fn square_count(&self) -> usize {
        self.squares.len()
    }

    /// Counts the squares, without those that are coded again.
    pub fn frame_changes(&self) -> FrameChanges {
        FrameChanges {
            all: self.squares.len(),
            new: self.new_count + self.older_counts.iter().sum::<usize>(),
            older: self.older_counts,
        }
    }

    /// Number of squares that are somewhere in another picture, but not at the same place in the previous one.
    pub fn copied_count(&self) -> usize {
        self.moved_count + self.older_counts.iter().sum::<usize>()
    }

    /// The position is in squares.
    pub fn square(&self, row: usize, column: usize) -> &Square {
        if row < self.rows && column < self.columns {
            &self.squares[row * self.columns + column]
        } else {
            &Square::OUTSIDE
        }
    }
}

fn add_residual(square: &Square, residuals: &mut Residuals) {
    if square.origin == Origin::New {
        residuals.add(square.residual(), square.palette_bits());
    }
}

/// Returns the first older picture that has the same samples at a position.
fn older(pictures: &Pictures<'_>, (x, y): (usize, usize)) -> Option<u8> {
    let is_same = |other: &PictureView<'_>| {
        let planes = pictures.source.planes.iter().zip(&other.planes).enumerate();
        planes.into_iter().all(|(plane, (source, other))| {
            let shift = usize::from(plane > 0);
            let side = SQUARE >> shift;
            is_equal(
                source.at(x >> shift, y >> shift),
                other.at(x >> shift, y >> shift),
                (side, side),
            )
        })
    };
    pictures.older.iter().position(is_same).map(|index| index as u8)
}

/// Sum of the transformed differences between a square and a place of the reference. The largest value when a part of the
/// place is outside of the picture.
fn difference(
    source: Samples<'_>,
    reference: Samples<'_>,
    (row, column): (usize, usize),
    motion: Move,
    end: (usize, usize),
) -> u32 {
    const SIZE: (usize, usize) = (SQUARE, SQUARE);
    let (x, y) = (column * SQUARE, row * SQUARE);
    motion.apply((x, y), SIZE, end).map_or(u32::MAX, |from| {
        let mut residual = [0; SQUARE * SQUARE];
        subtract(source.at(x, y), reference.at(from.0, from.1), SIZE, &mut residual);
        transformed_sum(&residual, SIZE)
    })
}

/// Looks at a square, whose position is in squares.
fn look(pictures: &Pictures<'_>, (row, column): (usize, usize), can_move: bool) -> Square {
    let (x, y) = (column * SQUARE, row * SQUARE);
    let mut square = Square {
        differences: [u32::MAX; MOTIONS],
        ..Square::default()
    };
    if can_move {
        if let Some(index) = moved(pictures, (x, y)) {
            square.origin = Origin::Moved(index);
            square.colours = Colours::ALL;
            return square;
        }
        if let Some(index) = older(pictures, (x, y)) {
            square.origin = Origin::Older(index);
            square.colours = Colours::ALL;
            return square;
        }
    }

    let source = pictures.source.planes[0].at(x, y);
    let mut sum = 0;
    let left = pictures.source.planes[0].at(x.saturating_sub(1), y);
    let above = pictures.source.planes[0].at(x, y.saturating_sub(1));
    let mut rows = [[0; SQUARE]; SQUARE];
    for (out, row) in rows.iter_mut().zip(source.rows::<SQUARE>()) {
        *out = *row;
    }
    let mut above_row: [u8; SQUARE] = *above.rows().next().expect("the plane has this row");
    for (row, left) in rows.iter().zip(left.rows::<SQUARE>()) {
        let mut edges = 0;
        for index in 0..SQUARE {
            square.colours.insert(row[index]);
            sum += i32::from(row[index]);
            edges += u8::from(row[index] != left[index]) + u8::from(row[index] != above_row[index]);
        }
        square.edges += u32::from(edges);
        above_row = *row;
    }
    square.mean = (sum + 32) >> 6;

    const SIZE: (usize, usize) = (SQUARE, SQUARE);
    let mut residual = [0; SQUARE * SQUARE];
    if square.edges > 0 {
        let mean = [square.mean as u8; SQUARE * SQUARE];
        subtract(source, Samples::new(&mean, SQUARE), SIZE, &mut residual);
        square.detail = transformed_sum(&residual, SIZE);
    }
    if let Some((_, reference)) = pictures.previous {
        let end = (pictures.source.width, pictures.source.height);
        let motions = std::iter::once(Move::default()).chain(pictures.moves.iter().copied());
        for (sum, motion) in square.differences[..LOCAL].iter_mut().zip(motions) {
            *sum = difference(pictures.source.planes[0], reference, (row, column), motion, end);
        }
    }
    square
}

/// Finds the motion of a square that moved without any change.
fn moved(pictures: &Pictures<'_>, (x, y): (usize, usize)) -> Option<u8> {
    let (previous, _) = pictures.previous?;
    let source = &pictures.source;
    let is_same = |motion: &Move| {
        let end = (previous.width, previous.height);
        let Some((from_x, from_y)) = motion.apply((x, y), (SQUARE, SQUARE), end) else {
            return false;
        };
        let is_same = |plane: usize, shift: usize| {
            let side = SQUARE >> shift;
            is_equal(
                source.planes[plane].at(x >> shift, y >> shift),
                previous.planes[plane].at(from_x >> shift, from_y >> shift),
                (side, side),
            )
        };
        // The chroma samples of the other motions are between two samples of the previous picture.
        let has_whole_chroma = motion.is_even();
        is_same(0, 0) && (!has_whole_chroma || is_same(1, 1) && is_same(2, 1))
    };
    pictures.moves.iter().position(is_same).map(|index| index as u8)
}
