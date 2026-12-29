use std::io::{BufRead, Seek};

use ::png::{
    expand_interlaced_row, BitDepth, ColorType, Compression, Decoder, DecodingError, Encoder, EncodingError, Info,
    InterlaceInfo, Limits, SrgbRenderingIntent, Transformations,
};

use crate::image::{allocate, decoded_len, packed_row_len, BYTES_PER_PIXEL};
use crate::{DecodeOptions, EncodeOptions, Image, ImageError, ImageFormat, ImageView, PixelBuffer, PngCompression};

/// Largest width and height allowed by the PNG specification.
const MAX_DIMENSION: u32 = (1 << 31) - 1;

fn decoding_error(error: DecodingError) -> ImageError {
    match error {
        DecodingError::LimitsExceeded => ImageError::LimitExceeded,
        DecodingError::IoError(error) => ImageError::from_read(ImageFormat::Png, error),
        error => ImageError::malformed(ImageFormat::Png, error),
    }
}

fn encoding_error(error: EncodingError) -> ImageError {
    match error {
        EncodingError::LimitsExceeded => ImageError::LimitExceeded,
        // The other errors need an invalid `ImageView`, and `io::Error` keeps the details.
        error => ImageError::Io(error.into()),
    }
}

pub(crate) fn decode<B: PixelBuffer>(
    reader: impl BufRead + Seek,
    options: &DecodeOptions,
) -> Result<Image<B>, ImageError> {
    let mut decode_options = ::png::DecodeOptions::default();
    decode_options.set_ignore_adler32(false);
    decode_options.set_ignore_text_chunk(true);
    decode_options.set_ignore_iccp_chunk(true);

    let mut decoder = Decoder::new_with_options(reader, decode_options);
    decoder.set_limits(Limits {
        bytes: options.max_decoded_bytes,
    });
    // Leaves only gray and color, both with alpha, at 8 or 16 bits per channel.
    decoder.set_transformations(Transformations::ALPHA);

    let (width, height) = decoder.read_header_info().map_err(decoding_error)?.size();
    let step = packed_row_len(width, height)?;
    let len = decoded_len(height, step, options)?;

    let mut reader = decoder.read_info().map_err(decoding_error)?;
    check_palette(reader.info())?;
    let layout = PixelLayout::new(reader.output_color_type())?;

    let step_len = step as usize;
    let mut data = B::allocate(len).ok_or(ImageError::OutOfMemory)?;
    // Grows with the rows, so that a file without pixels does not use the memory of a whole image.
    let mut decoded_len = 0;
    let mut pass_row = Vec::new();

    if reader.info().interlaced {
        pass_row = allocate(step_len)?;
        pass_row.resize(step_len, 0);
    }

    while let Some(row) = reader.next_interlaced_row().map_err(decoding_error)? {
        match row.interlace() {
            InterlaceInfo::Null(_) => {
                let start = decoded_len;
                decoded_len += step_len;
                layout.write_bgra(row.data(), &mut data.prefix_mut(decoded_len)[start..]);
            }
            InterlaceInfo::Adam7(pass) => {
                let pass_len = row.data().len() / layout.bytes_per_pixel() * BYTES_PER_PIXEL as usize;
                let pass_row = &mut pass_row[..pass_len];
                layout.write_bgra(row.data(), pass_row);
                // The rows of the first pass are 8 rows apart.
                decoded_len = decoded_len.saturating_add(step_len.saturating_mul(8)).min(len);
                expand_interlaced_row(data.prefix_mut(decoded_len), step_len, pass_row, pass, 32);
            }
        }
    }

    if decoded_len != len {
        return Err(ImageError::malformed(ImageFormat::Png, "missing rows"));
    }

    Ok(Image::from_parts(data, width, height, step))
}

/// Rejects the palettes on which `png` 0.18.1 panics when it decodes the first row.
fn check_palette(info: &Info<'_>) -> Result<(), ImageError> {
    let is_valid = |palette: &[u8]| (3..=256 * 3).contains(&palette.len()) && palette.len() % 3 == 0;

    if info.color_type != ColorType::Indexed || info.palette.as_deref().is_some_and(is_valid) {
        Ok(())
    } else {
        Err(ImageError::malformed(ImageFormat::Png, "missing or invalid palette"))
    }
}

/// Layout of the pixels returned by the decoder. The 16-bit channels are big endian.
#[derive(Clone, Copy)]
enum PixelLayout {
    GrayAlpha8,
    GrayAlpha16,
    Rgba8,
    Rgba16,
}

impl PixelLayout {
    fn new(output: (ColorType, BitDepth)) -> Result<Self, ImageError> {
        match output {
            (ColorType::GrayscaleAlpha, BitDepth::Eight) => Ok(Self::GrayAlpha8),
            (ColorType::GrayscaleAlpha, BitDepth::Sixteen) => Ok(Self::GrayAlpha16),
            (ColorType::Rgba, BitDepth::Eight) => Ok(Self::Rgba8),
            (ColorType::Rgba, BitDepth::Sixteen) => Ok(Self::Rgba16),
            _ => Err(ImageError::Unsupported {
                format: ImageFormat::Png,
                feature: "color type",
            }),
        }
    }

    fn bytes_per_pixel(self) -> usize {
        match self {
            Self::GrayAlpha8 => 2,
            Self::GrayAlpha16 | Self::Rgba8 => 4,
            Self::Rgba16 => 8,
        }
    }

    fn write_bgra(self, source: &[u8], bgra: &mut [u8]) {
        match self {
            Self::GrayAlpha8 => convert_pixels(source, bgra, |&[gray, alpha]| [gray, gray, gray, alpha]),
            Self::GrayAlpha16 => convert_pixels(source, bgra, |&[g1, g0, a1, a0]| {
                let gray = scale_16_to_8([g1, g0]);
                [gray, gray, gray, scale_16_to_8([a1, a0])]
            }),
            Self::Rgba8 => convert_pixels(source, bgra, swap_red_and_blue),
            Self::Rgba16 => convert_pixels(source, bgra, |&[r1, r0, g1, g0, b1, b0, a1, a0]| {
                [
                    scale_16_to_8([b1, b0]),
                    scale_16_to_8([g1, g0]),
                    scale_16_to_8([r1, r0]),
                    scale_16_to_8([a1, a0]),
                ]
            }),
        }
    }
}

fn convert_pixels<const N: usize>(source: &[u8], target: &mut [u8], convert: impl Fn(&[u8; N]) -> [u8; 4]) {
    for (source, target) in source.chunks_exact(N).zip(target.chunks_exact_mut(4)) {
        let source = source.try_into().expect("chunks have exactly N bytes");
        target.copy_from_slice(&convert(source));
    }
}

fn swap_red_and_blue(&[c0, c1, c2, alpha]: &[u8; 4]) -> [u8; 4] {
    [c2, c1, c0, alpha]
}

/// Scales a big endian channel to 8 bits, rounding to the nearest value like libpng does.
fn scale_16_to_8(channel: [u8; 2]) -> u8 {
    let scaled = u32::from(u16::from_be_bytes(channel)) * 255 + 32_895;
    // Same as `scaled >> 16`, which always fits in 8 bits.
    scaled.to_be_bytes()[1]
}

pub(crate) fn encode(view: &ImageView<'_>, options: &EncodeOptions) -> Result<Vec<u8>, ImageError> {
    if view.width() > MAX_DIMENSION || view.height() > MAX_DIMENSION {
        return Err(ImageError::Unsupported {
            format: ImageFormat::Png,
            feature: "width or height over 2^31 - 1",
        });
    }

    let len = view.packed_len();
    let mut rgba = allocate(len)?;
    rgba.resize(len, 0);

    for (source, target) in view.rows().zip(rgba.chunks_exact_mut(len / view.height() as usize)) {
        convert_pixels(source, target, swap_red_and_blue);
    }

    let mut output = Vec::new();
    let mut encoder = Encoder::new(&mut output, view.width(), view.height());
    encoder.set_color(ColorType::Rgba);
    encoder.set_depth(BitDepth::Eight);
    encoder.set_compression(match options.png_compression {
        PngCompression::Fast => Compression::Fast,
        PngCompression::Balanced => Compression::Balanced,
        PngCompression::High => Compression::High,
    });
    encoder.set_source_srgb(SrgbRenderingIntent::Perceptual); // Written by libpng too.

    let mut writer = encoder.write_header().map_err(encoding_error)?;
    writer.write_image_data(&rgba).map_err(encoding_error)?;
    writer.finish().map_err(encoding_error)?;

    Ok(output)
}
