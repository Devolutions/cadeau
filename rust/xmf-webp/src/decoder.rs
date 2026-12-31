use crate::alpha;
use crate::color::Converter;
use crate::container::{Compression, Container};
use crate::error::{DecodeError, Result};
use crate::lossless;
use crate::pixels::{Output, PixelBuffer, PIXEL_LEN};

/// Decoder of a WebP file.
///
/// Its size is known before anything as large as the picture is allocated, so that pictures that are too large can be
/// refused.
///
/// ```no_run
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let file = std::fs::read("picture.webp")?;
/// let decoder = xmf_webp::Decoder::new(&file)?;
/// let mut pixels = vec![0; decoder.width() as usize * decoder.height() as usize * 4];
/// decoder.decode(&mut pixels, decoder.width() as usize * 4)?;
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct Decoder<'a> {
    container: Container<'a>,
}

impl<'a> Decoder<'a> {
    /// Reads the headers of a file.
    ///
    /// # Errors
    ///
    /// Returns an error if the file is not a WebP file, or if its headers are not valid.
    pub fn new(file: &'a [u8]) -> Result<Self> {
        Ok(Self {
            container: Container::parse(file)?,
        })
    }

    /// Width in pixels, from 1 to 16384, or to 16777216 for an animation.
    #[must_use]
    pub fn width(&self) -> u32 {
        self.container.width
    }

    /// Height in pixels, from 1 to 16384, or to 16777216 for an animation.
    #[must_use]
    pub fn height(&self) -> u32 {
        self.container.height
    }

    /// Whether the file says that some pixels may be transparent.
    #[must_use]
    pub fn has_alpha(&self) -> bool {
        self.container.has_alpha
    }

    /// Whether the file has an animation. Only its first frame is decoded.
    #[must_use]
    pub fn is_animated(&self) -> bool {
        self.container.is_animated
    }

    /// How the picture is compressed, or the first frame of an animation.
    #[must_use]
    pub fn compression(&self) -> Compression {
        self.container.picture.compression
    }

    /// Decodes the picture into rows of pixels, which start `stride` bytes apart.
    ///
    /// Each pixel is made of the bytes blue, green, red and alpha. The colors are not multiplied by alpha.
    ///
    /// If the first frame of an animation does not fill the picture, the other pixels are transparent.
    ///
    /// # Errors
    ///
    /// Returns an error if the buffer is too short, or if the file is damaged. `pixels` may then be partly written.
    pub fn decode(&self, mut pixels: &mut [u8], stride: usize) -> Result<()> {
        if self.required_len(stride)? > pixels.len() {
            return Err(DecodeError::BufferTooShort);
        }
        self.decode_into(&mut pixels, stride)
    }

    /// Number of bytes from the first pixel to the last one, when the rows start `stride` bytes apart.
    ///
    /// # Errors
    ///
    /// Returns an error if the rows are longer than `stride`, or if the number is too large.
    pub fn required_len(&self, stride: usize) -> Result<usize> {
        Output::required_len(stride, self.width() as usize, self.height() as usize)
    }

    /// Same as [`decode`](Self::decode), with memory that can grow with the rows.
    ///
    /// The buffer must have [`required_len`](Self::required_len) bytes once it is as large as it can be.
    ///
    /// # Errors
    ///
    /// Returns an error if the rows are longer than `stride`, or if the file is damaged.
    pub fn decode_into(&self, pixels: &mut dyn PixelBuffer, stride: usize) -> Result<()> {
        self.required_len(stride)?;
        let Container {
            width, height, picture, ..
        } = self.container;
        let mut output = Output::new(pixels, stride, width as usize);
        let (picture_width, picture_height) = (picture.width as usize, picture.height as usize);
        if (width, height) != (picture.width, picture.height) {
            for y in 0..height as usize {
                output.row(y).fill(0);
            }
            output = output.starting_at(picture.x as usize, picture.y as usize, picture_width);
        }

        match picture.compression {
            Compression::Lossless => lossless::decode_picture(picture.data, |y, row| {
                for (out, pixel) in output.row(y).chunks_exact_mut(PIXEL_LEN).zip(row) {
                    out.copy_from_slice(&pixel.to_le_bytes());
                }
            }),
            Compression::Lossy => {
                let alpha = match picture.alpha {
                    Some(data) => alpha::decode(data, picture_width, picture_height)?,
                    None => Vec::new(),
                };
                let mut converter = Converter::new(picture_width, picture_height, &alpha)?;
                let config = xmf_vp8::DecoderConfig {
                    // The caller has accepted the size.
                    max_frame_pixels: u64::MAX,
                    ..xmf_vp8::DecoderConfig::default()
                };
                xmf_vp8::decode_key_frame(picture.data, &config, |rows| {
                    converter.convert(&rows, &mut output);
                })?;
                Ok(())
            }
        }
    }
}
