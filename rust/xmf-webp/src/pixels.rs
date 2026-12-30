//! The rows of the picture that is given back.

use crate::error::{DecodeError, Result};

/// Number of bytes of a pixel, which are blue, green, red and alpha.
pub(crate) const PIXEL_LEN: usize = 4;

/// Memory for the pixels of a decoded picture.
///
/// It can grow with the rows, so that a damaged file does not use the memory of a whole picture.
pub trait PixelBuffer {
    /// Returns the first `len` bytes. `len` is at most what the size of the picture needs.
    fn prefix_mut(&mut self, len: usize) -> &mut [u8];
}

impl PixelBuffer for &mut [u8] {
    fn prefix_mut(&mut self, len: usize) -> &mut [u8] {
        &mut self[..len]
    }
}

/// Rows of pixels, `stride` bytes apart.
pub(crate) struct Output<'a> {
    pixels: &'a mut dyn PixelBuffer,
    /// Position of the first row.
    start: usize,
    stride: usize,
    /// Number of bytes of a row that have pixels.
    row_len: usize,
}

impl<'a> Output<'a> {
    pub(crate) fn new(pixels: &'a mut dyn PixelBuffer, stride: usize, width: usize) -> Self {
        Self {
            pixels,
            start: 0,
            stride,
            row_len: width * PIXEL_LEN,
        }
    }

    /// Number of bytes from the first pixel to the last one.
    pub(crate) fn required_len(stride: usize, width: usize, height: usize) -> Result<usize> {
        let row_len = width.checked_mul(PIXEL_LEN).filter(|&len| len <= stride);
        row_len
            .and_then(|row_len| stride.checked_mul(height - 1)?.checked_add(row_len))
            .ok_or(DecodeError::BufferTooShort)
    }

    /// The part of a picture that starts at the given position.
    pub(crate) fn starting_at(self, x: usize, y: usize, width: usize) -> Self {
        Self {
            start: y * self.stride + x * PIXEL_LEN,
            row_len: width * PIXEL_LEN,
            ..self
        }
    }

    pub(crate) fn row(&mut self, y: usize) -> &mut [u8] {
        let start = self.start + y * self.stride;
        &mut self.pixels.prefix_mut(start + self.row_len)[start..]
    }

    /// A row and the next one.
    pub(crate) fn two_rows(&mut self, y: usize) -> [&mut [u8]; 2] {
        let start = self.start + y * self.stride;
        let rows = &mut self.pixels.prefix_mut(start + self.stride + self.row_len)[start..];
        let (upper, lower) = rows.split_at_mut(self.stride);
        [&mut upper[..self.row_len], lower]
    }
}
