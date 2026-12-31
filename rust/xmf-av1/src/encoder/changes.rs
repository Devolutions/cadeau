//! Which parts of a picture are the same as in the previous one.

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
    /// The differences of each square of a row, not 0 where it changed.
    differences: Vec<u64>,
}

impl Changes {
    /// Compares two pictures of the same size, in all planes.
    pub fn compare(&mut self, previous: &PictureView<'_>, current: &PictureView<'_>) -> Result<(), OutOfMemory> {
        let (width, height) = (current.width, current.height);
        debug_assert!((previous.width, previous.height) == (width, height) && width % CELL == 0 && height % CELL == 0);
        self.reset(width, height, 0)?;
        resize(&mut self.differences, width / CELL, 0)?;
        let differences = &mut self.differences;
        for cell_row in 0..height / CELL {
            differences.fill(0);
            for y in cell_row * CELL..(cell_row + 1) * CELL {
                let (a, b) = (previous.planes[0].row(y, width), current.planes[0].row(y, width));
                add_differences::<CELL>(a, b, differences, |bytes| u64::from_ne_bytes(*bytes));
            }
            for (a, b) in previous.planes[1..].iter().zip(&current.planes[1..]) {
                for y in cell_row * CELL / 2..(cell_row + 1) * CELL / 2 {
                    let (a, b) = (a.row(y, width / 2), b.row(y, width / 2));
                    add_differences::<{ CELL / 2 }>(a, b, differences, |bytes| u32::from_ne_bytes(*bytes).into());
                }
            }
            let start = cell_row / 8 * self.columns;
            let masks = self.masks[start..start + self.columns].iter_mut();
            for (mask, differences) in masks.zip(differences.chunks(8)) {
                for (column, difference) in differences.iter().enumerate() {
                    *mask |= u64::from(*difference != 0) << (cell_row % 8 * 8 + column);
                }
            }
        }
        Ok(())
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

    pub fn row_count(&self) -> usize {
        self.masks.len().checked_div(self.columns).unwrap_or(0)
    }

    /// Returns how many squares changed.
    pub fn count(&self) -> usize {
        self.masks.iter().map(|mask| mask.count_ones() as usize).sum()
    }
}

/// Adds the differences of a row to those of each square. `W` is the width of a square in the plane.
#[inline(always)]
fn add_differences<const W: usize>(a: &[u8], b: &[u8], out: &mut [u64], load: impl Fn(&[u8; W]) -> u64) {
    let load = |bytes: &[u8]| load(bytes.try_into().expect("the chunks have this length"));
    for ((a, b), out) in a.chunks_exact(W).zip(b.chunks_exact(W)).zip(out) {
        *out |= load(a) ^ load(b);
    }
}

/// Returns the bits of a rectangle in a superblock, whose position and size are in squares of 8x8.
pub fn rectangle_mask((row, column): (usize, usize), (width, height): (usize, usize)) -> u64 {
    let line = (0xFF >> (8 - width)) << column;
    (row..row + height).fold(0, |mask, row| mask | line << (8 * row))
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
            changes.compare(&views[0], &views[1]).unwrap();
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
