//! The pictures that the caller gives.

use crate::encoder::EncodeError;

/// Samples of a plane, one byte each.
#[derive(Debug, Clone, Copy)]
pub struct ImagePlane<'a> {
    /// The rows, from top to bottom. The last one can end after its last sample.
    pub data: &'a [u8],
    /// Distance between the starts of two rows, in bytes.
    pub stride: usize,
}

/// Picture in YCbCr 4:2:0.
#[derive(Debug, Clone, Copy)]
pub struct Image<'a> {
    width: u32,
    height: u32,
    planes: [ImagePlane<'a>; 3],
}

impl<'a> Image<'a> {
    /// Creates an image from its Y, U and V planes. The chroma planes have half of the size, rounded up.
    ///
    /// # Errors
    ///
    /// Returns an error if a plane is too small.
    pub fn new(width: u32, height: u32, planes: [ImagePlane<'a>; 3]) -> Result<Self, EncodeError> {
        let image = Self { width, height, planes };
        for (p, plane) in planes.iter().enumerate() {
            let (width, height) = image.plane_size(p);
            let len = height
                .checked_sub(1)
                .and_then(|last_row| last_row.checked_mul(plane.stride)?.checked_add(width));
            if width == 0 || plane.stride < width || len.map_or(true, |len| plane.data.len() < len) {
                return Err(EncodeError::PlaneTooSmall);
            }
        }
        Ok(image)
    }

    /// Width, in pixels.
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Height, in pixels.
    pub fn height(&self) -> u32 {
        self.height
    }

    #[inline]
    fn plane_size(&self, p: usize) -> (usize, usize) {
        let size = |size: u32| if p == 0 { size } else { size / 2 + size % 2 } as usize;
        (size(self.width), size(self.height))
    }

    /// The samples of a plane from a position, if the image has `width` columns and `height` rows from there.
    #[inline]
    pub(crate) fn area(&self, p: usize, (x, y): (usize, usize), width: usize, height: usize) -> Option<ImagePlane<'a>> {
        let (plane_width, plane_height) = self.plane_size(p);
        let ImagePlane { data, stride } = self.planes[p];
        (x + width <= plane_width && y + height <= plane_height).then(|| ImagePlane {
            data: &data[y * stride + x..],
            stride,
        })
    }

    /// Samples of a row of a plane. The last row is repeated below the image.
    #[inline]
    pub(crate) fn row(&self, p: usize, y: usize) -> &'a [u8] {
        let (width, height) = self.plane_size(p);
        let plane = &self.planes[p];
        &plane.data[y.min(height - 1) * plane.stride..][..width]
    }

    /// Samples from the start of a block of `SIZE` x `SIZE` samples, and the stride. `None` if a part of the block is outside.
    #[inline]
    pub(crate) fn block<const SIZE: usize>(&self, p: usize, row: usize, col: usize) -> Option<(&'a [u8], usize)> {
        let (width, height) = self.plane_size(p);
        let ImagePlane { data, stride } = self.planes[p];
        let is_inside = (row + 1) * SIZE <= height && (col + 1) * SIZE <= width;
        is_inside.then(|| (&data[row * SIZE * stride + col * SIZE..], stride))
    }
}
