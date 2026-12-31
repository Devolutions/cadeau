//! Pictures with a border, so that motion vectors can point out of them.

use core::ops::Range;

use crate::common::memory::filled;
use crate::common::predict;

/// Width of the border around the luma plane. Chroma planes have half of it.
pub(crate) const BORDER: usize = 32;

/// Samples of a plane, whose size is a multiple of the macroblock size, with a border on each side.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct PlaneBuffer {
    pub(crate) data: Vec<u8>,
    pub(crate) stride: usize,
    /// Position of the first sample. In a [window](FrameBuffer::new_window), it can be before the start of `data`: then
    /// this wraps around.
    pub(super) origin: usize,
    pub(crate) width: usize,
    pub(crate) height: usize,
    pub(crate) border: usize,
}

impl PlaneBuffer {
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
        self.origin.wrapping_add(y * self.stride + x)
    }

    /// Creates the luma of two rows of macroblocks, without borders above and below.
    ///
    /// Returns `None` if there is not enough memory.
    pub(crate) fn new_luma_window(mb_cols: usize) -> Option<Self> {
        Self::new_window(mb_cols, 16, BORDER)
    }

    /// `size` is the one of a macroblock.
    fn new_window(mb_cols: usize, size: usize, border: usize) -> Option<Self> {
        let (width, height) = (mb_cols * size, 2 * size);
        let stride = width + 2 * border;
        Some(Self {
            data: filled(0, stride * height)?,
            stride,
            origin: border,
            width,
            height,
            border,
        })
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

/// Some samples of a row of macroblocks. The unit is a luma sample, and all values are even.
#[derive(Debug, Clone)]
pub(crate) struct Part {
    pub(crate) xs: Range<usize>,
    /// From the first line of the row of macroblocks.
    pub(crate) lines: Range<usize>,
}

impl Part {
    /// All lines of some macroblocks.
    pub(crate) fn of_mbs(cols: &Range<usize>) -> Self {
        Self {
            xs: cols.start * 16..cols.end * 16,
            lines: 0..16,
        }
    }

    /// The same part in a plane.
    fn in_plane(&self, p: usize) -> Self {
        let halves = if p == 0 { 1 } else { 2 };
        let scale = |range: &Range<usize>| range.start / halves..range.end / halves;
        Self {
            xs: scale(&self.xs),
            lines: scale(&self.lines),
        }
    }
}

/// The lines of a row of macroblocks in the three planes of a frame, with their borders.
#[derive(Debug)]
pub(crate) struct RowSamples<'a> {
    planes: [&'a mut [u8]; 3],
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

    /// Creates the planes for two rows of macroblocks of a frame: one that is processed, and the one above.
    ///
    /// The positions are the ones in the frame, from the first call of [`move_window`](Self::move_window). Returns `None`
    /// if there is not enough memory.
    pub(crate) fn new_window(mb_cols: usize) -> Option<Self> {
        let chroma = || PlaneBuffer::new_window(mb_cols, 8, BORDER / 2);
        Some(Self {
            planes: [PlaneBuffer::new_luma_window(mb_cols)?, chroma()?, chroma()?],
        })
    }

    /// Changes which rows of macroblocks a window has: `mb_row` and the one above. This does not move the samples.
    pub(crate) fn move_window(&mut self, mb_row: usize) {
        for plane in &mut self.planes {
            let lines = plane.height / 2;
            let start = lines * plane.stride + plane.border;
            plane.origin = start.wrapping_sub(mb_row * lines * plane.stride);
        }
    }

    /// The rows of macroblocks of a whole frame.
    pub(crate) fn rows_mut(&mut self) -> impl Iterator<Item = RowSamples<'_>> {
        fn rows(plane: &mut PlaneBuffer, lines: usize) -> impl Iterator<Item = &mut [u8]> {
            let (start, end) = (
                plane.border * plane.stride,
                (plane.border + plane.height) * plane.stride,
            );
            plane.data[start..end].chunks_exact_mut(lines * plane.stride)
        }
        let [y, u, v] = &mut self.planes;
        let chroma = rows(u, 8).zip(rows(v, 8));
        rows(y, 16)
            .zip(chroma)
            .map(|(y, (u, v))| RowSamples { planes: [y, u, v] })
    }

    /// Copies a part of the row `mb_row` to the frame that has `row`.
    pub(crate) fn copy_to_row(&self, mb_row: usize, part: &Part, row: &mut RowSamples<'_>) {
        for (p, (plane, row)) in self.planes.iter().zip(&mut row.planes).enumerate() {
            let Part { xs, lines } = part.in_plane(p);
            let first_line = mb_row * predict::mb_size(p);
            for y in lines {
                let (from, to) = (
                    plane.at(xs.start, first_line + y),
                    y * plane.stride + plane.border + xs.start,
                );
                row[to..to + xs.len()].copy_from_slice(&plane.data[from..from + xs.len()]);
            }
        }
    }

    /// Copies a part of the row `mb_row` from the frame that has `row`.
    pub(crate) fn copy_from_row(&mut self, mb_row: usize, part: &Part, row: &RowSamples<'_>) {
        for (p, (plane, row)) in self.planes.iter_mut().zip(&row.planes).enumerate() {
            let Part { xs, lines } = part.in_plane(p);
            let first_line = mb_row * predict::mb_size(p);
            for y in lines {
                let (from, to) = (
                    y * plane.stride + plane.border + xs.start,
                    plane.at(xs.start, first_line + y),
                );
                plane.data[to..to + xs.len()].copy_from_slice(&row[from..from + xs.len()]);
            }
        }
    }

    /// Whether a part of the row `mb_row` is the same in the frame that has `row`.
    pub(crate) fn has_same_part(&self, mb_row: usize, part: &Part, row: &RowSamples<'_>) -> bool {
        self.planes
            .iter()
            .zip(&row.planes)
            .enumerate()
            .all(|(p, (plane, row))| {
                let Part { xs, mut lines } = part.in_plane(p);
                let first_line = mb_row * predict::mb_size(p);
                lines.all(|y| {
                    let (a, b) = (
                        plane.at(xs.start, first_line + y),
                        y * plane.stride + plane.border + xs.start,
                    );
                    plane.data[a..a + xs.len()] == row[b..b + xs.len()]
                })
            })
    }

    /// Fills all borders.
    pub(crate) fn extend(&mut self) {
        for plane in &mut self.planes {
            plane.extend_rows(0..plane.height);
            plane.extend_top_and_bottom();
        }
    }
}
