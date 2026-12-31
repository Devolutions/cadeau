//! The pixels of the caller.

use crate::error::{DecodeError, Result};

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
