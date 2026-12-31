//! The pictures that the caller gives.

use super::error::EncodeError;
use super::picture::Picture;
use crate::frame::ChromaFormat;

/// Samples of a plane, one byte each.
#[derive(Debug, Clone, Copy)]
pub struct ImagePlane<'a> {
    /// The rows, from top to bottom. The last one can end after its last sample.
    pub data: &'a [u8],
    /// Distance between the starts of two rows, in bytes.
    pub stride: usize,
}

/// Picture in YCbCr.
#[derive(Debug, Clone, Copy)]
pub struct Image<'a> {
    width: u32,
    height: u32,
    chroma_format: ChromaFormat,
    planes: [ImagePlane<'a>; 3],
}

impl<'a> Image<'a> {
    /// Creates a 4:2:0 image from its Y, U and V planes. The chroma planes have half of the size, rounded up.
    ///
    /// # Errors
    ///
    /// Returns an error if a plane is too small.
    pub fn new(width: u32, height: u32, planes: [ImagePlane<'a>; 3]) -> Result<Self, EncodeError> {
        Self::with_chroma_format(width, height, ChromaFormat::I420, planes)
    }

    /// Creates an image from its Y, U and V planes. The halves of odd sizes are rounded up.
    ///
    /// # Errors
    ///
    /// Returns an error if a plane is too small.
    pub fn with_chroma_format(
        width: u32,
        height: u32,
        chroma_format: ChromaFormat,
        planes: [ImagePlane<'a>; 3],
    ) -> Result<Self, EncodeError> {
        let image = Self {
            width,
            height,
            chroma_format,
            planes,
        };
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

    /// Chroma subsampling.
    pub fn chroma_format(&self) -> ChromaFormat {
        self.chroma_format
    }

    fn plane_size(&self, p: usize) -> (usize, usize) {
        let (halves_width, halves_height) = match self.chroma_format {
            _ if p == 0 => (false, false),
            ChromaFormat::I420 => (true, true),
            ChromaFormat::I422 => (true, false),
            ChromaFormat::I440 => (false, true),
            ChromaFormat::I444 => (false, false),
        };
        let size = |size: u32, is_half: bool| if is_half { size / 2 + size % 2 } else { size } as usize;
        (size(self.width, halves_width), size(self.height, halves_height))
    }

    /// Copies the image to a picture of the same size.
    pub(crate) fn copy_to(&self, picture: &mut Picture) {
        for (p, (src, dst)) in self.planes.iter().zip(&mut picture.planes).enumerate() {
            let (width, height) = self.plane_size(p);
            for (y, row) in src.data.chunks(src.stride).take(height).enumerate() {
                let start = dst.at(0, y);
                dst.data[start..start + width].copy_from_slice(&row[..width]);
            }
        }
    }
}
