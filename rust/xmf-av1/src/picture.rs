//! Memory of the frames.

use crate::header::Colour;
use crate::memory::{copy, filled, resize, OutOfMemory};
use crate::predict::inter::ReferencePlane;

/// Samples of a plane. There can be more of them after the visible ones, for the blocks that cross the edges.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Plane<S> {
    pub samples: Vec<S>,
    pub stride: usize,
    /// Visible size.
    pub width: usize,
    pub height: usize,
}

impl<S: Copy + Default> Plane<S> {
    /// Changes the size. The samples keep any values. The memory holds `allocated` columns and rows.
    pub fn resize(&mut self, (width, height): (usize, usize), allocated: (usize, usize)) -> Result<(), OutOfMemory> {
        resize(&mut self.samples, allocated.0 * allocated.1, S::default())?;
        self.stride = allocated.0;
        (self.width, self.height) = (width, height);
        Ok(())
    }

    /// Becomes a copy of another plane.
    pub fn copy_from(&mut self, other: &Self) -> Result<(), OutOfMemory> {
        copy(&mut self.samples, &other.samples)?;
        self.stride = other.stride;
        (self.width, self.height) = (other.width, other.height);
        Ok(())
    }

    /// Returns the visible samples, for the prediction of another frame.
    pub fn as_reference(&self) -> ReferencePlane<'_, S> {
        ReferencePlane {
            samples: &self.samples,
            stride: self.stride,
            width: self.width,
            height: self.height,
        }
    }

    pub fn row(&self, row: usize) -> &[S] {
        &self.samples[row * self.stride..][..self.width]
    }

    /// Copies the visible samples of `other` to a position.
    pub fn paste(&mut self, row: usize, column: usize, other: &Self) {
        let width = other.width.min(self.width.saturating_sub(column));
        let lines = self.samples.chunks_exact_mut(self.stride).skip(row);
        for (line, other) in lines.zip(other.samples.chunks_exact(other.stride)).take(other.height) {
            line[column..column + width].copy_from_slice(&other[..width]);
        }
    }
}

/// Gives planes the size of a tile, in units of 4 luma samples, with some rows of luma samples before it.
///
/// Blocks can cross the ends of a frame, so there is place until the end of the superblocks, which have this side.
pub fn resize_planes<S: Copy + Default>(
    planes: &mut [Plane<S>; 3],
    colour: &Colour,
    side: usize,
    (rows, columns): (usize, usize),
    margin: usize,
) -> Result<(), OutOfMemory> {
    planes[colour.plane_count()..].fill(Plane::default());
    let allocated = (
        columns.next_multiple_of(side) * 4,
        rows.next_multiple_of(side) * 4 + margin,
    );
    for (index, plane) in planes.iter_mut().enumerate().take(colour.plane_count()) {
        let (x, y) = colour.shifts(index);
        plane.resize(
            ((columns * 4) >> x, (rows * 4) >> y),
            (allocated.0 >> x, allocated.1 >> y),
        )?;
    }
    Ok(())
}

/// Values for each block of some size.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Grid<T> {
    cells: Vec<T>,
    columns: usize,
}

impl<T: Copy> Grid<T> {
    pub fn new(rows: usize, columns: usize, value: T) -> Result<Self, OutOfMemory> {
        let cells = filled(value, rows * columns)?;
        Ok(Self { cells, columns })
    }

    /// Changes the size, and gives the same value to all cells.
    pub fn reset(&mut self, rows: usize, columns: usize, value: T) -> Result<(), OutOfMemory> {
        self.cells.clear();
        resize(&mut self.cells, rows * columns, value)?;
        self.columns = columns;
        Ok(())
    }

    pub fn rows(&self) -> usize {
        self.cells.len().checked_div(self.columns).unwrap_or(0)
    }

    pub fn as_slice(&self) -> &[T] {
        &self.cells
    }

    #[inline(always)]
    pub fn row(&self, row: usize) -> &[T] {
        &self.cells[row * self.columns..][..self.columns]
    }

    #[inline(always)]
    pub fn row_mut(&mut self, row: usize) -> &mut [T] {
        &mut self.cells[row * self.columns..][..self.columns]
    }

    /// Gives the same value to a rectangle. Its part outside of the grid is ignored.
    #[inline]
    pub fn fill(&mut self, place: (usize, usize), size: (usize, usize), value: T) {
        self.fill_lines(place, size, |line, _| line.fill(value));
    }

    /// Calls `work` for each line of a rectangle, with its number. The part outside of the grid is ignored.
    #[inline(always)]
    pub fn fill_lines(
        &mut self,
        (row, column): (usize, usize),
        (height, width): (usize, usize),
        work: impl Fn(&mut [T], usize),
    ) {
        let end = (column + width).min(self.columns);
        if column >= end {
            return;
        }
        let Some(cells) = self.cells.get_mut(row * self.columns + column..) else {
            return;
        };
        let lines = cells.chunks_mut(self.columns).take(height).enumerate();
        // Most rectangles are small. With a constant width, they do not need a call for each row.
        match end - column {
            1 => lines.for_each(|(index, line)| work(&mut line[..1], index)),
            2 => lines.for_each(|(index, line)| work(&mut line[..2], index)),
            4 => lines.for_each(|(index, line)| work(&mut line[..4], index)),
            8 => lines.for_each(|(index, line)| work(&mut line[..8], index)),
            16 => lines.for_each(|(index, line)| work(&mut line[..16], index)),
            width => lines.for_each(|(index, line)| work(&mut line[..width], index)),
        }
    }

    /// The last row, or nothing when the grid is empty.
    pub fn last_row(&self) -> &[T] {
        self.rows().checked_sub(1).map_or(&[], |last| self.row(last))
    }

    /// Fills this with the rows of a larger grid from `row`.
    pub fn load(&mut self, other: &Self, row: usize) {
        let length = self.cells.len();
        let cells = &other.cells[row * self.columns..];
        self.cells.copy_from_slice(&cells[..length]);
    }

    /// Copies another grid to a position.
    pub fn paste(&mut self, row: usize, column: usize, other: &Self) {
        for (index, line) in other.cells.chunks_exact(other.columns.max(1)).enumerate() {
            self.row_mut(row + index)[column..column + other.columns].copy_from_slice(line);
        }
    }
}
