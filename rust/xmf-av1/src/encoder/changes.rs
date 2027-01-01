//! Which parts of a picture are the same as in the previous one.

use bytemuck::cast;
use wide::u8x16;

use super::distortion::{is_equal, vectors};
use super::memory::{resize, OutOfMemory};
use super::samples::Samples;

/// Side of the squares that are compared.
const CELL: usize = 8;
/// Side of the superblocks.
const SUPERBLOCK: usize = 64;

/// The planes of a picture.
#[derive(Debug, Clone, Copy)]
pub struct PictureView<'a> {
    pub planes: [Samples<'a>; 3],
    /// Size of the luma plane: multiples of 8.
    pub width: usize,
    pub height: usize,
}

/// Squares of 8x8 that changed.
///
/// Each superblock has 64 bits: a byte for each row of squares, from the lowest one, and a bit for each column. Squares
/// outside of the picture did not change.
#[derive(Debug, Clone, Default)]
pub struct Changes {
    masks: Vec<u64>,
    columns: usize,
}

impl Changes {
    /// Starts to compare two pictures. The size is the one of the luma plane.
    pub fn start(&mut self, width: usize, height: usize) -> Result<(), OutOfMemory> {
        self.reset(width, height, 0)
    }

    /// Compares a row of squares in two pictures of the same size, in all planes.
    pub fn compare_row(&mut self, previous: &PictureView<'_>, current: &PictureView<'_>, row: usize) {
        const HALF: usize = CELL / 2;
        const HALF_SUPERBLOCK: usize = SUPERBLOCK / 2;

        let width = current.width;
        debug_assert!((previous.width, previous.height) == (width, current.height) && width % CELL == 0);
        let start = row / 8 * self.columns;
        let masks = self.masks[start..start + self.columns].iter_mut();
        let pictures = [previous, current];
        let luma = pictures.map(|picture| picture.planes[0].at(0, row * CELL));
        let chroma = [1, 2].map(|plane| pictures.map(|picture| picture.planes[plane].at(0, row * HALF)));
        for (column, mask) in masks.enumerate() {
            let x = column * SUPERBLOCK;
            let bits = if x + SUPERBLOCK <= width {
                let luma = differences::<SUPERBLOCK, 4>(luma.map(|plane| plane.at(x, 0)), CELL);
                let [u, v] = chroma
                    .map(|planes| differences::<HALF_SUPERBLOCK, 2>(planes.map(|plane| plane.at(x / 2, 0)), HALF));
                let luma: [u64; 8] = cast(luma);
                let chroma: [u32; 8] = cast([u[0] | v[0], u[1] | v[1]]);
                let squares = luma.into_iter().zip(chroma).enumerate();
                squares.fold(0, |bits, (index, (luma, chroma))| {
                    bits | u64::from(luma | u64::from(chroma) != 0) << index
                })
            } else {
                (0..(width - x) / CELL).fold(0, |bits, index| {
                    let x = x + index * CELL;
                    let is_same = |[a, b]: [Samples<'_>; 2], x: usize, side: usize| {
                        is_equal(a.at(x, 0), b.at(x, 0), (side, side))
                    };
                    let is_same = is_same(luma, x, CELL) && chroma.iter().all(|planes| is_same(*planes, x / 2, HALF));
                    bits | u64::from(!is_same) << index
                })
            };
            *mask |= bits << (row % 8 * 8);
        }
    }

    /// Says that the whole picture changed.
    pub fn set_all(&mut self, width: usize, height: usize) -> Result<(), OutOfMemory> {
        self.reset(width, height, u64::MAX)
    }

    fn reset(&mut self, width: usize, height: usize, mask: u64) -> Result<(), OutOfMemory> {
        self.columns = width.div_ceil(SUPERBLOCK);
        self.masks.clear();
        resize(&mut self.masks, self.columns * height.div_ceil(SUPERBLOCK), mask)
    }

    /// Returns the squares of a superblock that changed. The position is in superblocks.
    pub fn superblock(&self, row: usize, column: usize) -> u64 {
        self.masks[row * self.columns + column]
    }

    /// The superblocks of a row.
    pub fn row(&self, row: usize) -> &[u64] {
        &self.masks[row * self.columns..][..self.columns]
    }

    /// All the superblocks, row by row.
    pub fn superblocks(&self) -> &[u64] {
        &self.masks
    }

    /// The rows and columns of the squares that changed.
    pub fn squares(&self) -> impl Iterator<Item = (usize, usize)> + '_ {
        (0..self.row_count()).flat_map(|row| {
            let masks = self.row(row).iter().enumerate();
            masks.flat_map(move |(column, mask)| {
                let bits = (0..64).filter(move |bit| mask >> bit & 1 == 1);
                bits.map(move |bit| (row * 8 + bit / 8, column * 8 + bit % 8))
            })
        })
    }

    /// The numbers of rows and columns of superblocks.
    pub fn size(&self) -> (usize, usize) {
        (self.row_count(), self.columns)
    }

    pub fn row_count(&self) -> usize {
        self.masks.len().checked_div(self.columns).unwrap_or(0)
    }

    /// Returns how many squares changed.
    pub fn count(&self) -> usize {
        self.masks.iter().map(|mask| mask.count_ones() as usize).sum()
    }
}

/// Returns a vector for each 16 columns, whose bits are not 0 where rows of `W` samples have differences.
#[inline(always)]
fn differences<const W: usize, const VECTORS: usize>([a, b]: [Samples<'_>; 2], height: usize) -> [u8x16; VECTORS] {
    let mut all = [u8x16::ZERO; VECTORS];
    for (a, b) in a.rows::<W>().zip(b.rows::<W>()).take(height) {
        for (all, (a, b)) in all.iter_mut().zip(vectors(a).zip(vectors(b))) {
            *all |= a ^ b;
        }
    }
    all
}

/// Returns the bits of a rectangle in a superblock, whose position and size are in squares of 8x8.
pub fn rectangle_mask((row, column): (usize, usize), (width, height): (usize, usize)) -> u64 {
    let line = (0xFF >> (8 - width)) << column;
    (row..row + height).fold(0, |mask, row| mask | line << (8 * row))
}

#[cfg(test)]
impl Changes {
    /// Compares two pictures of the same size.
    pub fn compare(&mut self, previous: &PictureView<'_>, current: &PictureView<'_>) {
        self.start(current.width, current.height).unwrap();
        for row in 0..current.height / CELL {
            self.compare_row(previous, current, row);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_changed_sample_is_found() {
        let (width, height) = (136, 72);
        let planes = [
            vec![7u8; width * height],
            vec![8; width * height / 4],
            vec![9; width * height / 4],
        ];
        let view = |planes: &[Vec<u8>; 3]| -> Vec<u8> { planes.concat() };
        let picture = |data: &[u8]| -> [Vec<u8>; 3] {
            let (y, chroma) = data.split_at(width * height);
            let (u, v) = chroma.split_at(width * height / 4);
            [y.to_vec(), u.to_vec(), v.to_vec()]
        };
        let compare = |a: &[Vec<u8>; 3], b: &[Vec<u8>; 3]| {
            let views = [a, b].map(|planes| PictureView {
                planes: [0, 1, 2].map(|plane| Samples::new(&planes[plane], if plane == 0 { width } else { width / 2 })),
                width,
                height,
            });
            let mut changes = Changes::default();
            changes.compare(&views[0], &views[1]);
            changes
        };
        assert_eq!(compare(&planes, &planes).count(), 0);

        let data = view(&planes);
        for index in (0..data.len()).step_by(37) {
            let mut other = data.clone();
            other[index] ^= 0x80;
            let changes = compare(&planes, &picture(&other));
            assert_eq!(changes.count(), 1);
            let (row, column) = if index < width * height {
                (index / width / 8, index % width / 8)
            } else {
                let index = (index - width * height) % (width * height / 4);
                (index / (width / 2) / 4, index % (width / 2) / 4)
            };
            let expected = rectangle_mask((row % 8, column % 8), (1, 1));
            assert_eq!(changes.superblock(row / 8, column / 8), expected);
        }
    }

    #[test]
    fn rectangles_have_their_squares() {
        assert_eq!(rectangle_mask((0, 0), (8, 8)), u64::MAX);
        assert_eq!(rectangle_mask((7, 7), (1, 1)), 1 << 63);
        assert_eq!(rectangle_mask((2, 4), (4, 2)), 0xF0F0_0000);
    }
}
