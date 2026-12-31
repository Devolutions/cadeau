use crate::{ImageError, ImageFormat};

#[cfg(feature = "avif")]
pub(crate) use codec::{decode, encode};

/// Quality of an AVIF image, from 0 to 100.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct AvifQuality(u8);

impl AvifQuality {
    /// Smallest files.
    pub const LOWEST: Self = Self(0);
    /// Best quality. This is not lossless.
    pub const HIGHEST: Self = Self(100);

    /// Returns `None` if the quality is more than 100.
    pub fn new(quality: u8) -> Option<Self> {
        (quality <= Self::HIGHEST.0).then_some(Self(quality))
    }
}

impl Default for AvifQuality {
    /// 90, as for JPEG.
    fn default() -> Self {
        Self(90)
    }
}

fn unsupported(feature: &'static str) -> ImageError {
    ImageError::Unsupported {
        format: ImageFormat::Avif,
        feature,
    }
}

#[cfg(not(feature = "avif"))]
const NOT_IN_BUILD: &str = "the format is not in this build";

#[cfg(not(feature = "avif"))]
pub(crate) fn decode<B>(_: impl std::io::Read, _: &crate::DecodeOptions) -> Result<crate::Image<B>, ImageError> {
    Err(unsupported(NOT_IN_BUILD))
}

#[cfg(not(feature = "avif"))]
pub(crate) fn encode(_: &crate::ImageView<'_>, _: &crate::EncodeOptions) -> Result<Vec<u8>, ImageError> {
    Err(unsupported(NOT_IN_BUILD))
}

#[cfg(feature = "avif")]
mod codec {
    use std::io::Read;

    use xmf_avif::{DecodeError, Decoder, EncodeError, Quality};

    use super::unsupported;
    use crate::image::{decoded_len, packed_row_len};
    use crate::{DecodeOptions, EncodeOptions, Image, ImageError, ImageFormat, ImageView, PixelBuffer};

    /// Largest file that is read. The format has no limit, but the largest image needs less.
    const MAX_FILE_LEN: u64 = u32::MAX as u64;

    fn decoding_error(error: DecodeError) -> ImageError {
        match error {
            DecodeError::Unsupported(feature) => unsupported(feature),
            DecodeError::OutOfMemory => ImageError::OutOfMemory,
            error => ImageError::malformed(ImageFormat::Avif, error),
        }
    }

    fn encoding_error(error: EncodeError) -> ImageError {
        match error {
            EncodeError::OutOfMemory => ImageError::OutOfMemory,
            // The view has checked the rest.
            _ => unsupported("more than 16384 pixels in a direction"),
        }
    }

    /// Gives the memory of the image to the decoder.
    struct Pixels<B>(B);

    impl<B: PixelBuffer> xmf_avif::PixelBuffer for Pixels<B> {
        fn prefix_mut(&mut self, len: usize) -> &mut [u8] {
            self.0.prefix_mut(len)
        }
    }

    /// Decodes an image. If it is animated, this is its main picture.
    pub(crate) fn decode<B: PixelBuffer>(reader: impl Read, options: &DecodeOptions) -> Result<Image<B>, ImageError> {
        let mut file = Vec::new();
        reader
            .take(MAX_FILE_LEN)
            .read_to_end(&mut file)
            .map_err(|error| ImageError::from_read(ImageFormat::Avif, error))?;

        let decoder = Decoder::new(&file).map_err(decoding_error)?;
        // A crop can hide a part of the picture, which is decoded too.
        decoded_len(
            decoder.coded_height(),
            packed_row_len(decoder.coded_width(), 1)?,
            options,
        )?;
        let (width, height) = (decoder.width(), decoder.height());
        let step = packed_row_len(width, height)?;
        let len = decoded_len(height, step, options)?;

        let mut pixels = Pixels(B::allocate(len).ok_or(ImageError::OutOfMemory)?);
        decoder
            .decode_into(&mut pixels, step as usize)
            .map_err(decoding_error)?;
        Ok(Image::from_parts(pixels.0, width, height, step))
    }

    pub(crate) fn encode(view: &ImageView<'_>, options: &EncodeOptions) -> Result<Vec<u8>, ImageError> {
        let quality = Quality::new(options.avif_quality.0).unwrap_or(Quality::HIGHEST);
        xmf_avif::encode(view.data(), view.step() as usize, view.width(), view.height(), quality)
            .map_err(encoding_error)
    }
}
