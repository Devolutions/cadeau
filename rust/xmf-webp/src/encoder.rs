//! Compression of a picture into a file.

use crate::error::EncodeError;
use crate::lossless::{self, Effort};
use crate::pixels::{Input, PIXEL_LEN};
use crate::{lossy, memory};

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

/// Quality of a lossy file, from 0 to 100. Higher qualities give larger files.
///
/// The sizes are close to those of `cwebp -q`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct LossyQuality(u8);

impl LossyQuality {
    /// Smallest files.
    pub const LOWEST: Self = Self(0);
    /// Best quality. This is not lossless.
    pub const HIGHEST: Self = Self(100);

    /// Returns `None` if the quality is more than 100.
    pub fn new(quality: u8) -> Option<Self> {
        (quality <= Self::HIGHEST.0).then_some(Self(quality))
    }
}

impl Default for LossyQuality {
    /// 75.
    fn default() -> Self {
        Self(75)
    }
}

/// Compresses a picture without changing any pixel, even transparent ones.
///
/// The pixels are blue, green, red and alpha bytes. `stride` is the distance between rows, in bytes.
///
/// # Errors
///
/// Returns an error if the width or the height is not from 1 to 16383, if `pixels` or `stride` is too small for the
/// picture, or if there is not enough memory.
pub fn encode_lossless(
    pixels: &[u8],
    stride: usize,
    width: u32,
    height: u32,
    level: LosslessLevel,
) -> Result<Vec<u8>, EncodeError> {
    let input = Input::new(pixels, stride, width, height)?;
    let mut argb = memory::with_room(input.width() * input.height())?;
    for y in 0..input.height() {
        let row = input.row(y).chunks_exact(PIXEL_LEN);
        argb.extend(row.map(|pixel| u32::from_le_bytes([pixel[0], pixel[1], pixel[2], pixel[3]])));
    }
    let data = lossless::encode_picture(argb, input.width(), level.effort())?;
    write_file(&[(*b"VP8L", &data)])
}

/// Compresses a picture into a much smaller file, with small differences.
///
/// The transparency does not change, but the color of transparent pixels does. The arguments and the errors are those of
/// [`encode_lossless`].
pub fn encode_lossy(
    pixels: &[u8],
    stride: usize,
    width: u32,
    height: u32,
    quality: LossyQuality,
) -> Result<Vec<u8>, EncodeError> {
    /// The flag of files with transparent pixels.
    const ALPHA: u32 = 0x10;

    let input = Input::new(pixels, stride, width, height)?;
    let lossy::Encoded { frame, alpha } = lossy::encode(&input, quality.0)?;
    let Some(alpha) = alpha else {
        return write_file(&[(*b"VP8 ", &frame)]);
    };
    let mut header = [0; 10];
    header[..4].copy_from_slice(&ALPHA.to_le_bytes());
    header[4..7].copy_from_slice(&(width - 1).to_le_bytes()[..3]);
    header[7..].copy_from_slice(&(height - 1).to_le_bytes()[..3]);
    write_file(&[(*b"VP8X", &header), (*b"ALPH", &alpha), (*b"VP8 ", &frame)])
}

/// Returns a file with the given chunks.
fn write_file(chunks: &[([u8; 4], &[u8])]) -> Result<Vec<u8>, EncodeError> {
    let len = 12
        + chunks
            .iter()
            .map(|(_, data)| 8 + data.len().next_multiple_of(2))
            .sum::<usize>();
    let riff_len = u32::try_from(len - 8).map_err(|_| EncodeError::TooLarge)?;
    let mut file = memory::with_room(len)?;
    file.extend_from_slice(b"RIFF");
    file.extend_from_slice(&riff_len.to_le_bytes());
    file.extend_from_slice(b"WEBP");
    for (name, data) in chunks {
        let chunk_len = u32::try_from(data.len()).map_err(|_| EncodeError::TooLarge)?;
        file.extend_from_slice(name);
        file.extend_from_slice(&chunk_len.to_le_bytes());
        file.extend_from_slice(data);
        file.extend_from_slice(&[0][..data.len() % 2]);
    }
    Ok(file)
}
