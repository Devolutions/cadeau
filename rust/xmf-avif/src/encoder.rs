use xmf_av1::{configuration_record, encode_picture, Image, ImagePlane, PictureConfig};

use crate::error::EncodeError;
use crate::pixels::Input;
use crate::samples::Samples;
use crate::writer::{write_file, Frame, MATRIX};

/// Quality of a picture, from 0 to 100. It gives about the same differences as the same quality of WebP.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Quality(u8);

impl Quality {
    /// Smallest files.
    pub const LOWEST: Self = Self(0);
    /// Best quality. This is not lossless.
    pub const HIGHEST: Self = Self(100);

    /// Returns `None` if the quality is more than 100.
    pub fn new(quality: u8) -> Option<Self> {
        (quality <= Self::HIGHEST.0).then_some(Self(quality))
    }

    /// Differences are more visible in the transparency, and it is most often small, so this is halfway to the best quality.
    fn of_alpha(self) -> Self {
        Self(Self::HIGHEST.0 - (Self::HIGHEST.0 - self.0) / 2)
    }
}

impl Default for Quality {
    /// 90, as for JPEG.
    fn default() -> Self {
        Self(90)
    }
}

/// Compresses a picture into an AVIF file. This always loses something, even with the highest quality.
///
/// The pixels are BGRA. The colors are not multiplied by the transparency. Those of pixels that are not visible are lost.
/// The transparency also has small differences: an opaque pixel of a picture that is not opaque everywhere can become 254.
///
/// The colors are stored for squares of four pixels, so that small colored text is less sharp.
///
/// ```
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let pixels = [200; 16 * 8 * 4];
/// let file = xmf_avif::encode(&pixels, 16 * 4, 16, 8, xmf_avif::Quality::default())?;
/// let decoder = xmf_avif::Decoder::new(&file)?;
/// assert_eq!((decoder.width(), decoder.height()), (16, 8));
/// # Ok(())
/// # }
/// ```
///
/// # Errors
///
/// Fails if the width or the height is not between 1 and 16384, if `pixels` does not have all the rows, which are
/// `stride` bytes apart, or if there is not enough memory.
pub fn encode(pixels: &[u8], stride: usize, width: u32, height: u32, quality: Quality) -> Result<Vec<u8>, EncodeError> {
    let input = Input::new(pixels, stride, width, height)?;
    let samples = Samples::new(&input)?;

    let plane = |data, stride| ImagePlane { data, stride };
    let (luma_stride, chroma_stride) = (input.width(), input.width().div_ceil(2));
    let [u, v] = &samples.chroma;
    let planes = [
        plane(&samples.luma, luma_stride),
        plane(u, chroma_stride),
        plane(v, chroma_stride),
    ];
    let color = encode_frame(&Image::new(width, height, planes)?, quality)?;
    let alpha = match &samples.alpha {
        Some(alpha) => Some(encode_frame(
            &Image::gray(width, height, plane(alpha, luma_stride))?,
            quality.of_alpha(),
        )?),
        None => None,
    };
    write_file((width, height), &color, alpha.as_ref())
}

fn encode_frame(image: &Image<'_>, quality: Quality) -> Result<Frame, EncodeError> {
    let mut config = PictureConfig::new(quality.0);
    config.matrix_coefficients = MATRIX;
    config.is_full_range = true;
    let data = encode_picture(image, &config)?;
    // The encoder always writes a sequence header.
    let configuration = configuration_record(&data).map_err(|_| EncodeError::InvalidSize)?;
    Ok(Frame { data, configuration })
}
