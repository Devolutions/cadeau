use xmf_color::{yuv_to_bgra, ChromaFormat, Plane, PlaneMut, Size, YuvFormat, YuvImage};

use crate::{Colors, DecodeError, Error};

/// Decoded picture, in the memory of its decoder.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct Picture<'a> {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Bits of a sample.
    pub bit_depth: u8,
    /// Size of the U and V planes.
    pub chroma: ChromaFormat,
    /// Colors of the stream, or those of the file if the stream does not tell them.
    pub colors: Colors,
    /// Time of the packet that the picture comes from.
    pub time_ns: u64,
    /// Y, U and V. Above 8 bits, a sample has two bytes, in the order of the processor. The last two have no meaning if the
    /// picture is monochrome.
    pub planes: [Plane<'a>; 3],
    /// Alpha, with the size and the bits of Y: 0 is transparent, and the largest value is opaque. `None` for an opaque picture.
    ///
    /// The colors are not multiplied by it.
    pub alpha: Option<Plane<'a>>,
}

/// Makes a [`Picture`] from the frame of any codec, as they all have the same functions.
macro_rules! picture {
    ($frame:expr, $bit_depth:expr, $chroma:expr, $colors:expr) => {
        Picture {
            width: $frame.width(),
            height: $frame.height(),
            bit_depth: $bit_depth,
            chroma: $chroma,
            colors: $colors,
            time_ns: 0,
            planes: $frame.planes().map(|plane| Plane {
                data: plane.data(),
                stride: plane.stride(),
            }),
            alpha: None,
        }
    };
}

impl<'a> Picture<'a> {
    /// Number of bytes of a BGRA pixel.
    pub const BYTES_PER_PIXEL: usize = 4;

    pub(crate) fn from_vp8(frame: &'a xmf_vp8::Frame) -> Self {
        picture!(frame, 8, ChromaFormat::I420, Colors::UNKNOWN)
    }

    pub(crate) fn from_vp9(frame: &'a xmf_vp9::Frame) -> Self {
        use xmf_vp9::{ChromaFormat as Chroma, ColorRange, ColorSpace};

        let chroma = match frame.chroma_format() {
            Chroma::I420 => ChromaFormat::I420,
            Chroma::I422 => ChromaFormat::I422,
            Chroma::I440 => ChromaFormat::I440,
            Chroma::I444 => ChromaFormat::I444,
        };
        let matrix = match frame.color_space() {
            ColorSpace::Srgb => 0,
            ColorSpace::Bt709 => 1,
            ColorSpace::Bt601 => 5,
            ColorSpace::Smpte170 => 6,
            ColorSpace::Smpte240 => 7,
            ColorSpace::Bt2020 => 9,
            ColorSpace::Unknown | ColorSpace::Reserved => Colors::UNKNOWN_MATRIX,
        };
        let colors = Colors::new(matrix, frame.color_range() == ColorRange::Full);
        picture!(frame, frame.bit_depth(), chroma, colors)
    }

    #[cfg(feature = "av1")]
    pub(crate) fn from_av1(frame: &'a xmf_av1::Frame) -> Self {
        use xmf_av1::{ChromaFormat as Chroma, ColorRange};

        let chroma = match frame.chroma_format() {
            Chroma::Monochrome => ChromaFormat::Monochrome,
            Chroma::I420 => ChromaFormat::I420,
            Chroma::I444 => ChromaFormat::I444,
        };
        let is_full_range = frame.color_range() == ColorRange::Full;
        let colors = Colors::new(frame.matrix_coefficients().into(), is_full_range);
        picture!(frame, frame.bit_depth(), chroma, colors)
    }

    #[cfg(feature = "h264")]
    pub(crate) fn from_h264(frame: &'a xmf_h264::Frame) -> Self {
        let color = frame.color();
        let colors = Colors::new(color.matrix.into(), color.full_range);
        picture!(frame, 8, ChromaFormat::I420, colors)
    }

    /// Converts the picture to BGRA, with an alpha of 255 if the picture is opaque.
    ///
    /// `bgra` has a row every `stride` bytes, from top to bottom.
    ///
    /// # Errors
    ///
    /// Fails without writing anything with [`Error::UnsupportedColors`] when there is no conversion for these colors, and with
    /// [`Error::Convert`] when `bgra` cannot hold the picture.
    pub fn to_bgra(&self, bgra: &mut [u8], stride: usize) -> Result<(), Error> {
        let (matrix, range) = self.colors.for_conversion().ok_or(Error::UnsupportedColors)?;
        let image = YuvImage {
            planes: self.planes,
            format: YuvFormat {
                bit_depth: self.bit_depth,
                chroma: self.chroma,
                matrix,
                range,
            },
        };
        let size = to_size(self.width, self.height)?;
        yuv_to_bgra(&image, &mut PlaneMut { data: bgra, stride }, size)?;
        if let Some(alpha) = self.alpha {
            let rows = bgra.chunks_mut(stride).zip(alpha.data.chunks(alpha.stride));
            for (pixels, alpha) in rows.take(size.height) {
                let pixels = pixels[..size.width * Self::BYTES_PER_PIXEL].chunks_exact_mut(Self::BYTES_PER_PIXEL);
                if self.bit_depth == 8 {
                    pixels.zip(alpha).for_each(|(pixel, alpha)| pixel[3] = *alpha);
                } else {
                    let alpha = alpha
                        .chunks_exact(2)
                        .map(|sample| u16::from_ne_bytes([sample[0], sample[1]]));
                    pixels
                        .zip(alpha)
                        .for_each(|(pixel, alpha)| pixel[3] = to_8_bits(alpha, self.bit_depth));
                }
            }
        }
        Ok(())
    }
}

/// Reduces a sample, so that the largest one gives 255.
#[allow(clippy::cast_possible_truncation)] // The result is at most 255.
fn to_8_bits(sample: u16, bit_depth: u8) -> u8 {
    let max = (1u32 << bit_depth) - 1;
    ((u32::from(sample).min(max) * 255 + max / 2) / max) as u8
}

/// Fails on a processor that cannot have such a picture in memory.
pub(crate) fn to_size(width: u32, height: u32) -> Result<Size, Error> {
    let size = |size: u32| usize::try_from(size).map_err(|_| DecodeError::TooLarge { width, height });
    Ok(Size {
        width: size(width)?,
        height: size(height)?,
    })
}
