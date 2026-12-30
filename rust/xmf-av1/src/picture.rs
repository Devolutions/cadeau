//! Memory of the frames.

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
    pub fn resize(&mut self, (width, height): (usize, usize), allocated: (usize, usize)) {
        self.stride = allocated.0;
        self.samples.resize(allocated.0 * allocated.1, S::default());
        (self.width, self.height) = (width, height);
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

    pub fn row_mut(&mut self, row: usize) -> &mut [S] {
        &mut self.samples[row * self.stride..][..self.width]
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

/// Values for each block of some size.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Grid<T> {
    cells: Vec<T>,
    columns: usize,
}

impl<T: Copy> Grid<T> {
    pub fn new(rows: usize, columns: usize, value: T) -> Self {
        Self {
            cells: vec![value; rows * columns],
            columns,
        }
    }

    pub fn columns(&self) -> usize {
        self.columns
    }

    pub fn rows(&self) -> usize {
        self.cells.len().checked_div(self.columns).unwrap_or(0)
    }

    pub fn as_slice(&self) -> &[T] {
        &self.cells
    }

    #[inline(always)]
    pub fn get(&self, row: usize, column: usize) -> T {
        self.cells[row * self.columns + column]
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
    pub fn fill(&mut self, (row, column): (usize, usize), (height, width): (usize, usize), value: T) {
        let end = (column + width).min(self.columns);
        if column < end {
            let lines = self.cells.chunks_exact_mut(self.columns).skip(row).take(height);
            lines.for_each(|line| line[column..end].fill(value));
        }
    }

    /// Copies another grid to a position.
    pub fn paste(&mut self, row: usize, column: usize, other: &Self) {
        for (index, line) in other.cells.chunks_exact(other.columns.max(1)).enumerate() {
            self.row_mut(row + index)[column..column + other.columns].copy_from_slice(line);
        }
    }
}
