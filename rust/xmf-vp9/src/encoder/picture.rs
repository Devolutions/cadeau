//! 8-bit pictures with a border, as sources, references and reconstructions.

use std::collections::TryReserveError;
use std::ops::Range;

/// Samples around the visible part of the luma plane (`VP9_ENC_BORDER_IN_PIXELS`).
pub const BORDER: usize = 160;

/// Border that the references keep up to date, which is all that motion vectors can reach.
const INNER_BORDER: usize = 96;

/// Border of the sources.
const SOURCE_BORDER: usize = 16;

/// Border of the strips: the largest blocks can start inside the frame and end after it.
const STRIP_BORDER: usize = 64;

/// A vector of `len` copies of `value`, if there is enough memory.
pub fn try_filled<T: Clone>(value: T, len: usize) -> Result<Vec<T>, TryReserveError> {
    let mut values = Vec::new();
    values.try_reserve_exact(len)?;
    values.resize(len, value);
    Ok(values)
}

/// Samples of one plane, and the position of its first visible one.
#[derive(Clone, Debug, Default)]
pub struct Plane {
    pub data: Vec<u8>,
    pub stride: usize,
    origin: usize,
    /// First column that is in `data`, after a border.
    first: usize,
    /// Size with the padding that makes it a whole number of 8x8 luma blocks.
    pub width: usize,
    pub height: usize,
    pub crop_width: usize,
    pub crop_height: usize,
}

impl Plane {
    fn new(
        crop_width: usize,
        crop_height: usize,
        width: usize,
        height: usize,
        stride: usize,
        border: usize,
    ) -> Result<Self, TryReserveError> {
        Ok(Plane {
            data: try_filled(0, (height + 2 * border).saturating_mul(stride))?,
            stride,
            origin: border * stride + border,
            first: 0,
            width,
            height,
            crop_width,
            crop_height,
        })
    }

    /// Index of a sample.
    #[inline]
    pub fn at(&self, x: usize, y: usize) -> usize {
        self.origin + y * self.stride + x - self.first
    }

    /// Index of a sample that can be in the border.
    #[inline]
    pub fn at_signed(&self, x: isize, y: isize) -> usize {
        (self.origin as isize + y * self.stride as isize + x - self.first as isize) as usize
    }

    /// Copies the border columns and rows from the edges of the visible part.
    fn extend(&mut self, before: usize, right: usize, bottom: usize) {
        let (width, height) = (self.crop_width, self.crop_height);
        for y in 0..height {
            let start = self.at(0, y);
            let (first, last) = (self.data[start], self.data[start + width - 1]);
            self.data[start - before..start].fill(first);
            self.data[start + width..start + width + right].fill(last);
        }
        let line = before + width + right;
        let first = self.at(0, 0) - before;
        for y in 1..=before {
            self.data.copy_within(first..first + line, first - y * self.stride);
        }
        let last = self.at(0, height - 1) - before;
        for y in 1..=bottom {
            self.data.copy_within(last..last + line, last + y * self.stride);
        }
    }
}

/// Three planes in the order Y, U, V.
#[derive(Clone, Debug, Default)]
pub struct Picture {
    pub planes: [Plane; 3],
    /// Logarithm of the width and height of the luma, divided by those of the chroma.
    chroma_shift: usize,
}

impl Picture {
    pub fn new(width: usize, height: usize, chroma_shift: usize) -> Result<Self, TryReserveError> {
        Picture::with_columns(width, height, chroma_shift, 0..(width + 7) & !7, BORDER)
    }

    /// Some of the columns of a picture, for the reconstruction of a tile. The size of the planes is the one of the whole
    /// picture.
    pub fn strip(
        width: usize,
        height: usize,
        chroma_shift: usize,
        columns: Range<usize>,
    ) -> Result<Self, TryReserveError> {
        Picture::with_columns(width, height, chroma_shift, columns, STRIP_BORDER)
    }

    fn with_columns(
        width: usize,
        height: usize,
        chroma_shift: usize,
        columns: Range<usize>,
        border: usize,
    ) -> Result<Self, TryReserveError> {
        let (aligned_width, aligned_height) = ((width + 7) & !7, (height + 7) & !7);
        let stride = (columns.len() + 2 * border + 31) & !31;
        let plane = |shift: usize| -> Result<Plane, TryReserveError> {
            let plane = Plane::new(
                (width + shift) >> shift,
                (height + shift) >> shift,
                aligned_width >> shift,
                aligned_height >> shift,
                stride >> shift,
                border >> shift,
            )?;
            Ok(Plane {
                first: columns.start >> shift,
                ..plane
            })
        };
        Ok(Picture {
            planes: [plane(0)?, plane(chroma_shift)?, plane(chroma_shift)?],
            chroma_shift,
        })
    }

    /// Logarithm of the width and height of the luma, divided by those of a plane.
    fn shift(&self, plane: usize) -> usize {
        if plane == 0 {
            0
        } else {
            self.chroma_shift
        }
    }

    /// Copies the columns that a strip has. They are those of the luma.
    pub fn copy_strip(&mut self, strip: &Picture, columns: Range<usize>) {
        let shifts = [0, 1, 2].map(|plane| self.shift(plane));
        for ((plane, strip), shift) in self.planes.iter_mut().zip(&strip.planes).zip(shifts) {
            let (first, width) = (columns.start >> shift, columns.len() >> shift);
            for y in 0..plane.height {
                let start = plane.at(first, y);
                plane.data[start..start + width].copy_from_slice(&strip.data[strip.at(first, y)..][..width]);
            }
        }
    }

    /// Extends the borders of a reconstruction, so that it can be a reference.
    pub fn extend_reference(&mut self) {
        let shifts = [0, 1, 2].map(|plane| self.shift(plane));
        for (plane, shift) in self.planes.iter_mut().zip(shifts) {
            let border = INNER_BORDER >> shift;
            plane.extend(
                border,
                border + plane.width - plane.crop_width,
                border + plane.height - plane.crop_height,
            );
        }
    }

    /// Extends the borders of a source up to a whole number of 64x64 blocks.
    pub fn extend_source(&mut self) {
        let extent = |aligned: usize| (aligned + SOURCE_BORDER).max((aligned + 63) & !63);
        let luma = &self.planes[0];
        let (right, bottom) = (
            extent(luma.width) - luma.crop_width,
            extent(luma.height) - luma.crop_height,
        );
        let shifts = [0, 1, 2].map(|plane| self.shift(plane));
        for (plane, shift) in self.planes.iter_mut().zip(shifts) {
            plane.extend(SOURCE_BORDER >> shift, right >> shift, bottom >> shift);
        }
    }
}
