//! The pictures that the caller gives.

use crate::common::frame::FrameBuffer;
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

    fn plane_size(&self, p: usize) -> (usize, usize) {
        let size = |size: u32| if p == 0 { size } else { size / 2 + size % 2 } as usize;
        (size(self.width), size(self.height))
    }

    /// Copies the image, and repeats its last samples up to the end of the macroblocks.
    pub(crate) fn copy_to(&self, frame: &mut FrameBuffer) {
        for (p, (src, dst)) in self.planes.iter().zip(&mut frame.planes).enumerate() {
            let (width, height) = self.plane_size(p);
            for y in 0..dst.height {
                let src = &src.data[y.min(height - 1) * src.stride..][..width];
                let start = dst.at(0, y);
                let row = &mut dst.data[start..][..dst.width];
                row[..width].copy_from_slice(src);
                row[width..].fill(src[width - 1]);
            }
        }
    }
}
