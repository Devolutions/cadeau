use crate::{ImageError, ImageFormat};

#[cfg(feature = "avif")]
pub(crate) use decoding::decode;

fn unsupported(feature: &'static str) -> ImageError {
    ImageError::Unsupported {
        format: ImageFormat::Avif,
        feature,
    }
}

/// There is no encoder yet.
pub(crate) fn saving_error() -> ImageError {
    unsupported("saving")
}

#[cfg(not(feature = "avif"))]
pub(crate) fn decode<B>(_: impl std::io::Read, _: &crate::DecodeOptions) -> Result<crate::Image<B>, ImageError> {
    Err(unsupported("the format is not in this build"))
}

#[cfg(feature = "avif")]
mod decoding {
    use std::io::Read;

    use xmf_avif::{DecodeError, Decoder};

    use super::unsupported;
    use crate::image::{decoded_len, packed_row_len};
    use crate::{DecodeOptions, Image, ImageError, ImageFormat, PixelBuffer};

    /// Largest file that is read. The format has no limit, but the largest image needs less.
    const MAX_FILE_LEN: u64 = u32::MAX as u64;

    fn decoding_error(error: DecodeError) -> ImageError {
        match error {
            DecodeError::Unsupported(feature) => unsupported(feature),
            DecodeError::OutOfMemory => ImageError::OutOfMemory,
            error => ImageError::malformed(ImageFormat::Avif, error),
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
}
