use core::ops::Range;

use crate::error::{ConvertError, PlaneName};

/// Size of a BGRA pixel in bytes.
pub(crate) const BYTES_PER_PIXEL: usize = 4;

/// Rows of bytes to read, with the distance between the starts of two rows.
///
/// The last row may end before the stride does.
#[derive(Debug, Clone, Copy)]
pub struct Plane<'a> {
    /// The bytes, starting at the first row.
    pub data: &'a [u8],
    /// Distance between the starts of two rows, in bytes.
    pub stride: usize,
}

/// Rows of bytes to write, with the distance between the starts of two rows.
///
/// The last row may end before the stride does. Bytes between rows are never written.
#[derive(Debug)]
pub struct PlaneMut<'a> {
    /// The bytes, starting at the first row.
    pub data: &'a mut [u8],
    /// Distance between the starts of two rows, in bytes.
    pub stride: usize,
}

/// A YCbCr 4:2:0 image to read.
#[derive(Debug, Clone, Copy)]
pub struct Yuv420<'a> {
    /// Luma, one byte per pixel.
    pub y: Plane<'a>,
    /// Blue difference (Cb), one byte per 2x2 block.
    pub u: Plane<'a>,
    /// Red difference (Cr), one byte per 2x2 block.
    pub v: Plane<'a>,
}

/// A YCbCr 4:2:0 image to write.
#[derive(Debug)]
pub struct Yuv420Mut<'a> {
    /// Luma, one byte per pixel.
    pub y: PlaneMut<'a>,
    /// Blue difference (Cb), one byte per 2x2 block.
    pub u: PlaneMut<'a>,
    /// Red difference (Cr), one byte per 2x2 block.
    pub v: PlaneMut<'a>,
}

/// A YCbCr 4:4:4 image to read.
#[derive(Debug, Clone, Copy)]
pub struct Yuv444<'a> {
    /// Luma, one byte per pixel.
    pub y: Plane<'a>,
    /// Blue difference (Cb), one byte per pixel.
    pub u: Plane<'a>,
    /// Red difference (Cr), one byte per pixel.
    pub v: Plane<'a>,
}

/// A YCbCr 4:4:4 image to write.
#[derive(Debug)]
pub struct Yuv444Mut<'a> {
    /// Luma, one byte per pixel.
    pub y: PlaneMut<'a>,
    /// Blue difference (Cb), one byte per pixel.
    pub u: PlaneMut<'a>,
    /// Red difference (Cr), one byte per pixel.
    pub v: PlaneMut<'a>,
}

/// How many pixels share a sample of U and V.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Chroma {
    /// 2x2 pixels.
    Subsampled,
    /// None: each pixel has its own.
    Full,
}

/// Size of a frame in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Size {
    /// Width in pixels.
    pub width: usize,
    /// Height in pixels.
    pub height: usize,
}

/// Part of a frame, in pixels from its top left corner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Rect {
    /// Left edge.
    pub x: usize,
    /// Top edge.
    pub y: usize,
    /// Width in pixels.
    pub width: usize,
    /// Height in pixels.
    pub height: usize,
}

impl<'a> Plane<'a> {
    /// The bytes from the start of a row.
    pub(crate) fn row(self, y: usize) -> &'a [u8] {
        &self.data[y * self.stride..]
    }
}

impl PlaneMut<'_> {
    /// The bytes from the start of a row.
    pub(crate) fn row_mut(&mut self, y: usize) -> &mut [u8] {
        &mut self.data[y * self.stride..]
    }
}

impl Size {
    pub(crate) fn is_empty(self) -> bool {
        self.width == 0 || self.height == 0
    }
}

impl Rect {
    /// All of a frame.
    #[must_use]
    pub fn whole(size: Size) -> Self {
        Self {
            x: 0,
            y: 0,
            width: size.width,
            height: size.height,
        }
    }

    /// Checks that the rectangle is inside the frame.
    pub(crate) fn check(self, size: Size) -> Result<(), ConvertError> {
        let is_inside = |start: usize, len: usize, end: usize| start.checked_add(len).is_some_and(|sum| sum <= end);
        if is_inside(self.x, self.width, size.width) && is_inside(self.y, self.height, size.height) {
            Ok(())
        } else {
            Err(ConvertError::RectOutOfBounds { rect: self, size })
        }
    }

    /// Grows a rectangle that is inside the frame to whole blocks of this width and height, without leaving the frame.
    ///
    /// An empty one stays empty.
    pub(crate) fn grow(self, [block_width, block_height]: [usize; 2], size: Size) -> Self {
        if self.width == 0 || self.height == 0 {
            return Self::default();
        }
        // The planes have room for the frame, so the ends are far from the integer limit.
        let grow = |start: usize, len: usize, block: usize, end: usize| {
            let first = start / block * block;
            (first, (start + len).next_multiple_of(block).min(end) - first)
        };
        let (x, width) = grow(self.x, self.width, block_width, size.width);
        let (y, height) = grow(self.y, self.height, block_height, size.height);
        Self { x, y, width, height }
    }

    /// The part of the rectangle in these rows, if any.
    pub(crate) fn rows_in(self, rows: &Range<usize>) -> Option<Self> {
        let (start, end) = (self.y.max(rows.start), (self.y + self.height).min(rows.end));
        (start < end && self.width > 0).then(|| Self {
            y: start,
            height: end - start,
            ..self
        })
    }

    pub(crate) fn rows(self) -> Range<usize> {
        self.y..self.y + self.height
    }
}

/// Checks that the stride and the length of each plane can hold a frame.
///
/// `bgra`, `y`, `u` and `v` are `(length, stride)` pairs.
pub(crate) fn check_planes(
    size: Size,
    chroma: Chroma,
    bgra: (usize, usize),
    y: (usize, usize),
    u: (usize, usize),
    v: (usize, usize),
) -> Result<(), ConvertError> {
    if size.is_empty() {
        return Ok(());
    }

    let overflow = ConvertError::SizeOverflow { size };
    let bgra_row = size.width.checked_mul(BYTES_PER_PIXEL).ok_or(overflow)?;
    let (chroma_row, chroma_rows) = match chroma {
        Chroma::Subsampled => (size.width.div_ceil(2), size.height.div_ceil(2)),
        Chroma::Full => (size.width, size.height),
    };

    for (plane, buffer, row, rows) in [
        (PlaneName::Bgra, bgra, bgra_row, size.height),
        (PlaneName::Y, y, size.width, size.height),
        (PlaneName::U, u, chroma_row, chroma_rows),
        (PlaneName::V, v, chroma_row, chroma_rows),
    ] {
        check_plane(plane, buffer, row, rows, size)?;
    }

    Ok(())
}

/// Checks that a plane can hold some rows of `row` bytes. There is at least one. `size` is the one of the frame.
pub(crate) fn check_plane(
    plane: PlaneName,
    (len, stride): (usize, usize),
    row: usize,
    rows: usize,
    size: Size,
) -> Result<(), ConvertError> {
    if stride < row {
        return Err(ConvertError::StrideTooSmall {
            plane,
            stride,
            required: row,
        });
    }

    let required = (rows - 1)
        .checked_mul(stride)
        .and_then(|start| start.checked_add(row))
        .ok_or(ConvertError::SizeOverflow { size })?;

    if len < required {
        return Err(ConvertError::BufferTooSmall { plane, len, required });
    }
    Ok(())
}
