use core::fmt;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Cursor, Seek, Write as _};
use std::path::Path;

use xmf_jpeg::Quality as JpegQuality;
use xmf_webp::{LosslessLevel, LossyQuality};

use crate::{avif, bmp, jpeg, png, webp, AvifQuality, ImageError, ImageFormat};

pub(crate) const BYTES_PER_PIXEL: u32 = 4;

/// Enough for a 16384x16384 image, while a corrupt header cannot ask for all the memory.
const DEFAULT_MAX_DECODED_BYTES: usize = 1 << 30;

/// Size of the reads of a file. Larger ones do not make loading faster.
const READ_BLOCK_LEN: usize = 64 * 1024;

/// Settings for loading an image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct DecodeOptions {
    /// Largest size accepted for the decoded pixels, in bytes. The default is 1 GiB.
    pub max_decoded_bytes: usize,
}

impl Default for DecodeOptions {
    fn default() -> Self {
        Self {
            max_decoded_bytes: DEFAULT_MAX_DECODED_BYTES,
        }
    }
}

/// Settings for saving an image.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct EncodeOptions {
    /// Trade-off between speed and size for PNG. Ignored for the other formats.
    pub png_compression: PngCompression,
    /// How to compress WebP. Ignored for the other formats.
    pub webp_compression: WebPCompression,
    /// Quality of JPEG. Ignored for the other formats. The default is 90.
    pub jpeg_quality: JpegQuality,
    /// Quality of AVIF. Ignored for the other formats. The default is 90.
    pub avif_quality: AvifQuality,
}

/// How to compress a WebP image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum WebPCompression {
    /// No pixel changes, even transparent ones.
    Lossless(LosslessLevel),
    /// Much smaller files, with small differences. The transparency does not change.
    Lossy(LossyQuality),
}

impl Default for WebPCompression {
    /// Lossless, as for PNG and BMP.
    fn default() -> Self {
        Self::Lossless(LosslessLevel::default())
    }
}

/// Trade-off between speed and size when saving a PNG image.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[non_exhaustive]
pub enum PngCompression {
    /// Fastest, but the files can be several times larger than with [`Balanced`](Self::Balanced), above all when the image
    /// is simple.
    Fast,
    /// Files about as small as the ones made by libpng, and still faster.
    #[default]
    Balanced,
    /// Much slower than [`Balanced`](Self::Balanced), for slightly smaller files.
    High,
}

/// Memory for the pixels of a loaded image.
///
/// [`Image`] uses a `Vec`. Another type avoids copying the pixels afterwards, see
/// [`load_file_into`](Image::load_file_into).
pub trait PixelBuffer: Sized {
    /// Allocates `len` bytes, or returns `None` if there is not enough memory.
    ///
    /// `len` comes from the header of the file, which may have no pixels. Memory should thus not be touched yet.
    fn allocate(len: usize) -> Option<Self>;

    /// Returns the first `len` bytes, which are zero until they are written. `len` is at most the allocated size.
    ///
    /// The last call before the image is returned asks for all of them.
    fn prefix_mut(&mut self, len: usize) -> &mut [u8];
}

impl PixelBuffer for Vec<u8> {
    fn allocate(len: usize) -> Option<Self> {
        allocate(len).ok()
    }

    fn prefix_mut(&mut self, len: usize) -> &mut [u8] {
        if self.len() < len {
            self.resize(len, 0);
        }
        &mut self[..len]
    }
}

/// A loaded image, which owns its pixels.
#[derive(Clone, PartialEq, Eq)]
pub struct Image<B = Vec<u8>> {
    // INVARIANT: `ImageView::required_len` accepts the dimensions, and `data` has step * height bytes.
    data: B,
    width: u32,
    height: u32,
    step: u32,
}

impl<B> Image<B> {
    /// Callers must uphold the invariant of `data`.
    pub(crate) fn from_parts(data: B, width: u32, height: u32, step: u32) -> Self {
        Self {
            data,
            width,
            height,
            step,
        }
    }

    /// Width in pixels, never zero.
    #[inline]
    #[must_use]
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Height in pixels, never zero.
    #[inline]
    #[must_use]
    pub fn height(&self) -> u32 {
        self.height
    }

    /// Distance in bytes between the start of two rows, at least `width * 4`.
    #[inline]
    #[must_use]
    pub fn step(&self) -> u32 {
        self.step
    }

    /// Consumes the image and returns its pixels, exactly `step * height` bytes.
    #[inline]
    #[must_use]
    pub fn into_data(self) -> B {
        self.data
    }
}

impl<B: PixelBuffer> Image<B> {
    /// Loads an image from a file into another kind of memory, whatever its extension.
    ///
    /// # Errors
    ///
    /// See [`load_file_with`](Image::load_file_with).
    pub fn load_file_into(
        path: impl AsRef<Path>,
        format: ImageFormat,
        options: &DecodeOptions,
    ) -> Result<Self, ImageError> {
        Self::read(
            BufReader::with_capacity(READ_BLOCK_LEN, File::open(path)?),
            format,
            options,
        )
    }

    fn read(reader: impl BufRead + Seek, format: ImageFormat, options: &DecodeOptions) -> Result<Self, ImageError> {
        match format {
            ImageFormat::Png => png::decode(reader, options),
            ImageFormat::Bmp => bmp::decode(reader, options),
            ImageFormat::WebP => webp::decode(reader, options),
            ImageFormat::Jpeg => jpeg::decode(reader, options),
            ImageFormat::Avif => avif::decode(reader, options),
        }
    }
}

impl Image {
    /// Decodes an image held in memory, with the default options.
    ///
    /// # Errors
    ///
    /// See [`decode_with`](Self::decode_with).
    pub fn decode(encoded: &[u8], format: ImageFormat) -> Result<Self, ImageError> {
        Self::decode_with(encoded, format, &DecodeOptions::default())
    }

    /// Decodes an image held in memory.
    ///
    /// # Errors
    ///
    /// Fails if the image is malformed, is not supported, or exceeds the memory limit.
    pub fn decode_with(encoded: &[u8], format: ImageFormat, options: &DecodeOptions) -> Result<Self, ImageError> {
        Self::read(Cursor::new(encoded), format, options)
    }

    /// Loads an image from a file, whose extension gives the format.
    ///
    /// # Errors
    ///
    /// Fails if the extension is unknown, and for the reasons listed for [`load_file_with`](Self::load_file_with).
    pub fn load_file(path: impl AsRef<Path>) -> Result<Self, ImageError> {
        let path = path.as_ref();
        Self::load_file_with(path, ImageFormat::from_path(path)?, &DecodeOptions::default())
    }

    /// Loads an image from a file, whatever its extension.
    ///
    /// # Errors
    ///
    /// Fails if the file cannot be read, and for the reasons listed for [`decode_with`](Self::decode_with).
    pub fn load_file_with(
        path: impl AsRef<Path>,
        format: ImageFormat,
        options: &DecodeOptions,
    ) -> Result<Self, ImageError> {
        Self::load_file_into(path, format, options)
    }

    /// Saves the image to a file, whose extension gives the format.
    ///
    /// # Errors
    ///
    /// See [`ImageView::save_file`].
    pub fn save_file(&self, path: impl AsRef<Path>) -> Result<(), ImageError> {
        self.as_view().save_file(path)
    }

    /// Returns a view of the image.
    #[inline]
    #[must_use]
    pub fn as_view(&self) -> ImageView<'_> {
        ImageView {
            data: &self.data,
            width: self.width,
            height: self.height,
            step: self.step,
        }
    }

    /// BGRA pixels, exactly `step * height` bytes.
    #[inline]
    #[must_use]
    pub fn data(&self) -> &[u8] {
        &self.data
    }

    /// Mutable BGRA pixels, exactly `step * height` bytes.
    #[inline]
    #[must_use]
    pub fn data_mut(&mut self) -> &mut [u8] {
        &mut self.data
    }
}

impl fmt::Debug for Image {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        debug_image(f, "Image", self.as_view())
    }
}

/// Borrowed pixels with valid dimensions.
#[derive(Clone, Copy)]
pub struct ImageView<'a> {
    // INVARIANT: `required_len` accepts the dimensions, and data.len() is at least what it returns.
    data: &'a [u8],
    width: u32,
    height: u32,
    step: u32,
}

impl<'a> ImageView<'a> {
    /// Creates a view of the BGRA pixels in `data`, whose rows are `step` bytes apart.
    ///
    /// Bytes after the end of the last row are ignored.
    ///
    /// # Errors
    ///
    /// Fails for the reasons listed for [`required_len`](Self::required_len), or if `data` is shorter than that.
    pub fn new(data: &'a [u8], width: u32, height: u32, step: u32) -> Result<Self, ImageError> {
        let required = Self::required_len(width, height, step)?;

        if data.len() < required {
            return Err(ImageError::BufferTooShort {
                len: data.len(),
                required,
            });
        }

        Ok(Self {
            data,
            width,
            height,
            step,
        })
    }

    /// Returns the size in bytes of the smallest buffer holding an image.
    ///
    /// The padding after the last row is not required.
    ///
    /// # Errors
    ///
    /// Fails if a dimension is zero, if `step` is smaller than `width * 4`, or if a size overflows.
    pub fn required_len(width: u32, height: u32, step: u32) -> Result<usize, ImageError> {
        let row_len = packed_row_len(width, height)?;

        if step < row_len {
            return Err(ImageError::StepTooSmall { step, minimum: row_len });
        }

        // At most (2^32 - 2) * (2^32 - 1) + (2^32 - 1), which fits in 64 bits.
        let required = u64::from(height - 1) * u64::from(step) + u64::from(row_len);

        usize::try_from(required).map_err(|_| ImageError::LimitExceeded)
    }

    /// Encodes the image in memory, with the default options.
    ///
    /// # Errors
    ///
    /// See [`encode_with`](Self::encode_with).
    pub fn encode(&self, format: ImageFormat) -> Result<Vec<u8>, ImageError> {
        self.encode_with(format, &EncodeOptions::default())
    }

    /// Encodes the image in memory.
    ///
    /// # Errors
    ///
    /// Fails if the image is too large for the format, if there is not enough memory, or if the format is not in this build.
    pub fn encode_with(&self, format: ImageFormat, options: &EncodeOptions) -> Result<Vec<u8>, ImageError> {
        match format {
            ImageFormat::Png => png::encode(self, options),
            ImageFormat::Bmp => bmp::encode(self),
            ImageFormat::WebP => webp::encode(self, options),
            ImageFormat::Jpeg => jpeg::encode(self, options),
            ImageFormat::Avif => avif::encode(self, options),
        }
    }

    /// Saves the image to a file, whose extension gives the format.
    ///
    /// # Errors
    ///
    /// Fails if the extension is unknown, and for the reasons listed for [`save_file_with`](Self::save_file_with).
    pub fn save_file(&self, path: impl AsRef<Path>) -> Result<(), ImageError> {
        let path = path.as_ref();
        self.save_file_with(path, ImageFormat::from_path(path)?, &EncodeOptions::default())
    }

    /// Saves the image to a file, whatever its extension.
    ///
    /// The file is left untouched if the image cannot be encoded, and is removed if writing to it fails.
    ///
    /// # Errors
    ///
    /// Fails if the file cannot be written, and for the reasons listed for [`encode_with`](Self::encode_with).
    pub fn save_file_with(
        &self,
        path: impl AsRef<Path>,
        format: ImageFormat,
        options: &EncodeOptions,
    ) -> Result<(), ImageError> {
        let path = path.as_ref();
        let written = match format {
            ImageFormat::Png => {
                let encoded = png::encode(self, options)?;
                create_with(path, |file| file.write_all(&encoded))
            }
            ImageFormat::Bmp => {
                let headers = bmp::headers(self)?;
                create_with(path, |file| bmp::write(self, &headers, file))
            }
            ImageFormat::WebP => {
                let encoded = webp::encode(self, options)?;
                create_with(path, |file| file.write_all(&encoded))
            }
            ImageFormat::Jpeg => {
                let encoded = jpeg::encode(self, options)?;
                create_with(path, |file| file.write_all(&encoded))
            }
            ImageFormat::Avif => {
                let encoded = avif::encode(self, options)?;
                create_with(path, |file| file.write_all(&encoded))
            }
        };
        written.map_err(ImageError::Io)
    }

    /// Width in pixels, never zero.
    #[inline]
    #[must_use]
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Height in pixels, never zero.
    #[inline]
    #[must_use]
    pub fn height(&self) -> u32 {
        self.height
    }

    /// Distance in bytes between the start of two rows, at least `width * 4`.
    #[inline]
    #[must_use]
    pub fn step(&self) -> u32 {
        self.step
    }

    /// Returns the pixels, with the padding between the rows.
    pub(crate) fn data(&self) -> &'a [u8] {
        self.data
    }

    /// Returns the rows from top to bottom, without their padding.
    pub(crate) fn rows(&self) -> impl Iterator<Item = &'a [u8]> {
        let row_len = self.width as usize * BYTES_PER_PIXEL as usize;
        self.data
            .chunks(self.step as usize)
            .take(self.height as usize)
            .map(move |row| &row[..row_len])
    }

    /// Returns all the pixels, unless there is padding between the rows.
    pub(crate) fn packed_pixels(&self) -> Option<&'a [u8]> {
        (self.step as usize == self.width as usize * BYTES_PER_PIXEL as usize).then(|| &self.data[..self.packed_len()])
    }

    /// Returns the size in bytes of the pixels without padding.
    pub(crate) fn packed_len(&self) -> usize {
        // Cannot overflow: this is at most `required_len`.
        self.width as usize * BYTES_PER_PIXEL as usize * self.height as usize
    }
}

impl fmt::Debug for ImageView<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        debug_image(f, "ImageView", *self)
    }
}

/// Creates a file, and removes it if `write` fails.
fn create_with(path: &Path, write: impl FnOnce(&mut File) -> io::Result<()>) -> io::Result<()> {
    let mut file = File::create(path)?;

    let result = write(&mut file);
    if result.is_err() {
        drop(file);
        // The write error is the one worth reporting.
        let _ = fs::remove_file(path);
    }
    result
}

/// Leaves the pixels out, as they would fill the logs.
fn debug_image(f: &mut fmt::Formatter<'_>, name: &str, view: ImageView<'_>) -> fmt::Result {
    f.debug_struct(name)
        .field("width", &view.width)
        .field("height", &view.height)
        .field("step", &view.step)
        .finish_non_exhaustive()
}

/// Returns the size in bytes of a row without padding, once the dimensions are checked.
pub(crate) fn packed_row_len(width: u32, height: u32) -> Result<u32, ImageError> {
    match width.checked_mul(BYTES_PER_PIXEL) {
        Some(row_len) if row_len != 0 && height != 0 => Ok(row_len),
        _ => Err(ImageError::InvalidDimensions { width, height }),
    }
}

/// Returns the size in bytes of the decoded pixels, once checked against the limit.
pub(crate) fn decoded_len(height: u32, step: u32, options: &DecodeOptions) -> Result<usize, ImageError> {
    usize::try_from(u64::from(height) * u64::from(step))
        .ok()
        .filter(|&len| len <= options.max_decoded_bytes)
        .ok_or(ImageError::LimitExceeded)
}

/// Returns an empty buffer able to hold `len` bytes, without aborting if there is not enough memory.
pub(crate) fn allocate(len: usize) -> Result<Vec<u8>, ImageError> {
    let mut buffer = Vec::new();
    buffer.try_reserve_exact(len).map_err(|_| ImageError::OutOfMemory)?;
    Ok(buffer)
}
