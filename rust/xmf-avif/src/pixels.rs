//! The pixels of the caller.

use crate::error::{DecodeError, EncodeError, Result};

/// Number of bytes of a pixel, which are blue, green, red and alpha.
pub(crate) const PIXEL_LEN: usize = 4;

/// Memory for the pixels of a decoded picture.
///
/// It can grow with the parts of the picture, so that a damaged file does not use the memory of a whole one.
pub trait PixelBuffer {
    /// Returns the first `len` bytes. `len` is at most what the size of the picture needs.
    fn prefix_mut(&mut self, len: usize) -> &mut [u8];
}

impl PixelBuffer for &mut [u8] {
    fn prefix_mut(&mut self, len: usize) -> &mut [u8] {
        &mut self[..len]
    }
}

/// Number of bytes from the first pixel to the last one, when the rows start `stride` bytes apart.
pub(crate) fn required_len(stride: usize, width: usize, height: usize) -> Result<usize> {
    let row_len = width.checked_mul(PIXEL_LEN).filter(|&len| len <= stride);
    row_len
        .and_then(|row_len| stride.checked_mul(height.checked_sub(1)?)?.checked_add(row_len))
        .filter(|&len| isize::try_from(len).is_ok())
        .ok_or(DecodeError::BufferTooShort)
}

/// Rows of pixels to encode.
pub(crate) struct Input<'a> {
    pixels: &'a [u8],
    /// Distance between the rows, in bytes.
    stride: usize,
    width: usize,
    height: usize,
}

impl<'a> Input<'a> {
    /// Largest width and height of an encoded picture, which is the limit of `xmf-av1`.
    const MAX_SIZE: u32 = 16384;

    /// Checks the size of the picture and of the buffer.
    pub(crate) fn new(
        pixels: &'a [u8],
        stride: usize,
        width: u32,
        height: u32,
    ) -> core::result::Result<Self, EncodeError> {
        let is_size = |size| (1..=Self::MAX_SIZE).contains(&size);
        if !is_size(width) || !is_size(height) {
            return Err(EncodeError::InvalidSize);
        }
        let (width, height) = (width as usize, height as usize);
        match required_len(stride, width, height) {
            Ok(len) if len <= pixels.len() => Ok(Self {
                pixels,
                stride,
                width,
                height,
            }),
            _ => Err(EncodeError::BufferTooShort),
        }
    }

    pub(crate) fn width(&self) -> usize {
        self.width
    }

    pub(crate) fn height(&self) -> usize {
        self.height
    }

    pub(crate) fn row(&self, y: usize) -> &'a [u8] {
        &self.pixels[y * self.stride..][..self.width * PIXEL_LEN]
    }
}
