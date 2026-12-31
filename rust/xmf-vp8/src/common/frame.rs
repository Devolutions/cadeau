//! Pictures with a border, so that motion vectors can point out of them.

use core::ops::Range;

use crate::common::memory::filled;

/// Width of the border around the luma plane. Chroma planes have half of it.
pub(crate) const BORDER: usize = 32;

/// Samples of a plane, whose size is a multiple of the macroblock size, with a border on each side.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct PlaneBuffer {
    pub(crate) data: Vec<u8>,
    pub(crate) stride: usize,
    /// Position of the first sample.
    pub(crate) origin: usize,
    pub(crate) width: usize,
    pub(crate) height: usize,
    pub(crate) border: usize,
}

impl PlaneBuffer {
    /// Creates the luma plane of a frame, all zeros, or returns `None` if there is not enough memory.
    pub(crate) fn new_luma(mb_cols: usize, mb_rows: usize) -> Option<Self> {
        Self::new(mb_cols * 16, mb_rows * 16, BORDER)
    }

    /// Returns `None` if there is not enough memory.
    fn new(width: usize, height: usize, border: usize) -> Option<Self> {
        let stride = width + 2 * border;
        let len = stride * (height + 2 * border);
        Some(Self {
            data: filled(0, len)?,
            stride,
            origin: border * stride + border,
            width,
            height,
            border,
        })
    }

    /// Position of a sample.
    #[inline]
    pub(crate) fn at(&self, x: usize, y: usize) -> usize {
        self.origin + y * self.stride + x
    }

    /// Moves rows by `distance` to get to `rows`, with their left and right borders.
    fn move_up(&mut self, distance: usize, rows: Range<usize>) {
        let to = self.at(0, rows.start) - self.border;
        let from = to + distance * self.stride;
        self.data.copy_within(from..from + rows.len() * self.stride, to);
    }

    /// Repeats the samples at the edges of the given rows over the left and right borders.
    pub(crate) fn extend_rows(&mut self, rows: Range<usize>) {
        let (border, width) = (self.border, self.width);
        let start = self.at(0, rows.start) - border;
        for row in self.data[start..].chunks_exact_mut(self.stride).take(rows.len()) {
            let (first, last) = (row[border], row[border + width - 1]);
            row[..border].fill(first);
            row[border + width..].fill(last);
        }
    }

    /// Repeats the first and last rows, with their left and right borders, over the top and bottom borders.
    pub(crate) fn extend_top_and_bottom(&mut self) {
        let stride = self.stride;
        let first = self.border * stride;
        let last = first + (self.height - 1) * stride;
        for i in 0..self.border {
            self.data.copy_within(first..first + stride, i * stride);
            self.data.copy_within(last..last + stride, last + (i + 1) * stride);
        }
    }
}

/// The three planes of a picture.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct FrameBuffer {
    /// Y, U and V.
    pub(crate) planes: [PlaneBuffer; 3],
}

impl FrameBuffer {
    /// Creates a black-green (all zeros) frame, or returns `None` if there is not enough memory.
    pub(crate) fn new(mb_cols: usize, mb_rows: usize) -> Option<Self> {
        Self::with_border(mb_cols, mb_rows, BORDER)
    }

    /// `border` is the one of the luma plane. Intra prediction needs at least 8.
    pub(crate) fn with_border(mb_cols: usize, mb_rows: usize, border: usize) -> Option<Self> {
        Some(Self {
            planes: [
                PlaneBuffer::new(mb_cols * 16, mb_rows * 16, border)?,
                PlaneBuffer::new(mb_cols * 8, mb_rows * 8, border / 2)?,
                PlaneBuffer::new(mb_cols * 8, mb_rows * 8, border / 2)?,
            ],
        })
    }

    /// Moves rows of macroblocks to the start of the frame, except the first half of the first one, which is lost.
    pub(crate) fn move_up(&mut self, mb_start: usize, mb_count: usize) {
        for (plane, size) in self.planes.iter_mut().zip([16, 8, 8]) {
            plane.move_up(mb_start * size, size / 2..mb_count * size);
        }
    }

    /// Fills all borders.
    pub(crate) fn extend(&mut self) {
        for plane in &mut self.planes {
            plane.extend_rows(0..plane.height);
            plane.extend_top_and_bottom();
        }
    }
}
