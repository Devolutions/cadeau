//! 8-bit 4:2:0 pictures with a border, as sources, references and reconstructions.

use std::collections::TryReserveError;

/// Samples around the visible part of the luma plane (`VP9_ENC_BORDER_IN_PIXELS`).
pub const BORDER: usize = 160;

/// Border that the references keep up to date, which is all that motion vectors can reach.
const INNER_BORDER: usize = 96;

/// Border of the sources.
const SOURCE_BORDER: usize = 16;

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
            width,
            height,
            crop_width,
            crop_height,
        })
    }

    /// Index of a sample.
    #[inline]
    pub fn at(&self, x: usize, y: usize) -> usize {
        self.origin + y * self.stride + x
    }

    /// Index of a sample that can be in the border.
    #[inline]
    pub fn at_signed(&self, x: isize, y: isize) -> usize {
        (self.origin as isize + y * self.stride as isize + x) as usize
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
}

impl Picture {
    pub fn new(width: usize, height: usize) -> Result<Self, TryReserveError> {
        let (aligned_width, aligned_height) = ((width + 7) & !7, (height + 7) & !7);
        let stride = (aligned_width + 2 * BORDER + 31) & !31;
        let chroma = || {
            Plane::new(
                (width + 1) / 2,
                (height + 1) / 2,
                aligned_width / 2,
                aligned_height / 2,
                stride / 2,
                BORDER / 2,
            )
        };
        Ok(Picture {
            planes: [
                Plane::new(width, height, aligned_width, aligned_height, stride, BORDER)?,
                chroma()?,
                chroma()?,
            ],
        })
    }

    /// Extends the borders of a reconstruction, so that it can be a reference.
    pub fn extend_reference(&mut self) {
        for (i, plane) in self.planes.iter_mut().enumerate() {
            let border = if i == 0 { INNER_BORDER } else { INNER_BORDER / 2 };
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
        for (i, plane) in self.planes.iter_mut().enumerate() {
            let shift = usize::from(i > 0);
            plane.extend(SOURCE_BORDER >> shift, right >> shift, bottom >> shift);
        }
    }
}
