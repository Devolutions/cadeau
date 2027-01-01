use std::io::Read;

use xmf_webp::{encode_lossless, encode_lossy, DecodeError, Decoder, EncodeError};

use crate::image::{decoded_len, packed_row_len};
use crate::{DecodeOptions, EncodeOptions, Image, ImageError, ImageFormat, ImageView, PixelBuffer, WebPCompression};

/// Largest size of a WebP file, which has 32 bits in its header.
const MAX_FILE_LEN: u64 = u32::MAX as u64 + 8;

fn decoding_error(error: DecodeError) -> ImageError {
    match error {
        DecodeError::Unsupported(feature) => ImageError::Unsupported {
            format: ImageFormat::WebP,
            feature,
        },
        DecodeError::OutOfMemory => ImageError::OutOfMemory,
        error => ImageError::malformed(ImageFormat::WebP, error),
    }
}

fn encoding_error(error: EncodeError) -> ImageError {
    match error {
        EncodeError::OutOfMemory => ImageError::OutOfMemory,
        // The view has checked the rest.
        _ => ImageError::Unsupported {
            format: ImageFormat::WebP,
            feature: "more than 16383 pixels in a direction",
        },
    }
}

/// Gives the memory of the image to the decoder.
struct Pixels<B>(B);

impl<B: PixelBuffer> xmf_webp::PixelBuffer for Pixels<B> {
    fn prefix_mut(&mut self, len: usize) -> &mut [u8] {
        self.0.prefix_mut(len)
    }
}

/// Decodes an image. If it is animated, this is its first frame.
pub(crate) fn decode<B: PixelBuffer>(reader: impl Read, options: &DecodeOptions) -> Result<Image<B>, ImageError> {
    if !cfg!(feature = "webp") {
        return Err(ImageError::not_in_build(ImageFormat::WebP));
    }
    let mut file = Vec::new();
    reader
        .take(MAX_FILE_LEN)
        .read_to_end(&mut file)
        .map_err(|error| ImageError::from_read(ImageFormat::WebP, error))?;

    let decoder = Decoder::new(&file).map_err(decoding_error)?;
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
    if !cfg!(feature = "webp") {
        return Err(ImageError::not_in_build(ImageFormat::WebP));
    }
    let (pixels, step) = (view.data(), view.step() as usize);
    let (width, height) = (view.width(), view.height());
    match options.webp_compression {
        WebPCompression::Lossless(level) => encode_lossless(pixels, step, width, height, level),
        WebPCompression::Lossy(quality) => encode_lossy(pixels, step, width, height, quality),
    }
    .map_err(encoding_error)
}
