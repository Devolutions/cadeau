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

impl Size {
    fn is_empty(self) -> bool {
        self.width == 0 || self.height == 0
    }
}

impl Rect {
    pub(crate) fn whole(size: Size) -> Self {
        Self {
            x: 0,
            y: 0,
            width: size.width,
            height: size.height,
        }
    }

    /// Grows the rectangle to whole 2x2 blocks, without leaving the frame.
    ///
    /// The result starts at even coordinates, and has an odd size only at an odd edge of the frame.
    pub(crate) fn align_to_blocks(self, size: Size) -> Result<Self, ConvertError> {
        let error = ConvertError::RectOutOfBounds { rect: self, size };

        let right = self.x.checked_add(self.width).filter(|right| *right <= size.width);
        let bottom = self.y.checked_add(self.height).filter(|bottom| *bottom <= size.height);
        let (Some(right), Some(bottom)) = (right, bottom) else {
            return Err(error);
        };

        if self.width == 0 || self.height == 0 {
            return Ok(Self::default());
        }

        let (x, y) = (self.x & !1, self.y & !1);

        // `size` was validated, so the right and bottom edges are far from the integer limit.
        Ok(Self {
            x,
            y,
            width: (right + right % 2).min(size.width) - x,
            height: (bottom + bottom % 2).min(size.height) - y,
        })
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
