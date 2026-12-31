//! Compression of a picture into a file.

use crate::error::EncodeError;
use crate::lossless::{self, Effort};
use crate::memory;
use crate::pixels::PIXEL_LEN;

/// Largest width and height.
const MAX_SIZE: u32 = 16383;

/// How much work is done to make a lossless file smaller, from 0 to 9.
///
/// The levels are those of `cwebp -z`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct LosslessLevel(u8);

impl LosslessLevel {
    /// Fastest compression.
    pub const FASTEST: Self = Self(0);
    /// Smallest files. This is very slow.
    pub const SMALLEST: Self = Self(9);

    /// Returns `None` if the level is more than 9.
    pub fn new(level: u8) -> Option<Self> {
        (level <= Self::SMALLEST.0).then_some(Self(level))
    }

    fn effort(self) -> Effort {
        let (method, quality) = match self.0 {
            0 => (0, 0),
            1 => (1, 20),
            2 => (2, 25),
            3 => (3, 30),
            4 => (3, 50),
            5 => (4, 50),
            6 => (4, 75),
            7 => (4, 90),
            8 => (5, 90),
            _ => (6, 100),
        };
        Effort { method, quality }
    }
}

impl Default for LosslessLevel {
    /// Level 6.
    fn default() -> Self {
        Self(6)
    }
}

/// Compresses a picture without changing any pixel, even transparent ones.
///
/// The pixels are blue, green, red and alpha bytes. `stride` is the distance between rows, in bytes.
pub fn encode_lossless(
    pixels: &[u8],
    stride: usize,
    width: u32,
    height: u32,
    level: LosslessLevel,
) -> Result<Vec<u8>, EncodeError> {
    let argb = read_pixels(pixels, stride, width, height)?;
    let data = lossless::encode_picture(argb, width as usize, level.effort())?;
    write_file(*b"VP8L", &data)
}

/// Returns the pixels, without the end of the rows.
fn read_pixels(pixels: &[u8], stride: usize, width: u32, height: u32) -> Result<Vec<u32>, EncodeError> {
    if !(1..=MAX_SIZE).contains(&width) || !(1..=MAX_SIZE).contains(&height) {
        return Err(EncodeError::InvalidSize);
    }
    let (width, height) = (width as usize, height as usize);
    let row_len = width * PIXEL_LEN;
    let len = stride.checked_mul(height - 1).and_then(|len| len.checked_add(row_len));
    if stride < row_len || !len.is_some_and(|len| len <= pixels.len()) {
        return Err(EncodeError::BufferTooShort);
    }
    let mut argb = memory::with_room(width * height)?;
    for row in pixels.chunks(stride).take(height) {
        let row = row[..row_len].chunks_exact(PIXEL_LEN);
        argb.extend(row.map(|pixel| u32::from_le_bytes([pixel[0], pixel[1], pixel[2], pixel[3]])));
    }
    Ok(argb)
}

/// Returns a file with one chunk.
fn write_file(name: [u8; 4], data: &[u8]) -> Result<Vec<u8>, EncodeError> {
    let chunk_len = u32::try_from(data.len()).map_err(|_| EncodeError::TooLarge)?;
    let padding = data.len() % 2;
    let len = data.len() + padding + 12;
    let riff_len = u32::try_from(len).map_err(|_| EncodeError::TooLarge)?;
    let mut file = memory::with_room(len + 8)?;
    file.extend_from_slice(b"RIFF");
    file.extend_from_slice(&riff_len.to_le_bytes());
    file.extend_from_slice(b"WEBP");
    file.extend_from_slice(&name);
    file.extend_from_slice(&chunk_len.to_le_bytes());
    file.extend_from_slice(data);
    file.extend_from_slice(&[0][..padding]);
    Ok(file)
}
