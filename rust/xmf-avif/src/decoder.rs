use xmf_av1::{DecoderConfig, Frame};

use crate::color::{copy_alpha, set_alpha, Converter};
use crate::container::{Cells, Container};
use crate::error::{DecodeError, Result, WRONG_SIZE};
use crate::memory::grow;
use crate::pixels::{required_len, PixelBuffer, PIXEL_LEN};
use crate::transform::Area;

/// Decoder of an AVIF file.
///
/// Its size is known before anything as large as the picture is allocated, so that pictures that are too large can be
/// refused. A crop can make a picture small when what must be decoded is large, see
/// [`coded_width`](Self::coded_width). Decoding needs up to 4 more bytes for each pixel, and 1 more with transparency.
///
/// ```no_run
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let file = std::fs::read("picture.avif")?;
/// let decoder = xmf_avif::Decoder::new(&file)?;
/// let mut pixels = vec![0; decoder.width() as usize * decoder.height() as usize * 4];
/// decoder.decode(&mut pixels, decoder.width() as usize * 4)?;
/// # Ok(())
/// # }
/// ```
#[derive(Debug)]
pub struct Decoder<'a> {
    container: Container<'a>,
}

impl<'a> Decoder<'a> {
    /// Reads the boxes of a file.
    ///
    /// # Errors
    ///
    /// Returns an error if the file is not an AVIF file, or if its boxes are not valid.
    pub fn new(file: &'a [u8]) -> Result<Self> {
        Ok(Self {
            container: Container::parse(file)?,
        })
    }

    /// Width in pixels, after the crop and the rotation.
    #[must_use]
    pub fn width(&self) -> u32 {
        self.container.transform.width
    }

    /// Height in pixels, after the crop and the rotation.
    #[must_use]
    pub fn height(&self) -> u32 {
        self.container.transform.height
    }

    /// Width of what must be decoded, before the crop and the rotation.
    #[must_use]
    pub fn coded_width(&self) -> u32 {
        self.container.width
    }

    /// Height of what must be decoded, before the crop and the rotation.
    #[must_use]
    pub fn coded_height(&self) -> u32 {
        self.container.height
    }

    /// Whether some pixels may be transparent.
    #[must_use]
    pub fn has_alpha(&self) -> bool {
        self.container.alpha.is_some()
    }

    /// Whether the file has an animation. Only its main picture is decoded.
    #[must_use]
    pub fn is_animated(&self) -> bool {
        self.container.is_animated
    }

    /// Decodes the picture into rows of pixels, which start `stride` bytes apart.
    ///
    /// Each pixel is made of the bytes blue, green, red and alpha. The colors are not multiplied by alpha.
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
        required_len(stride, self.width() as usize, self.height() as usize)
    }

    /// Same as [`decode`](Self::decode), with memory that can grow with the picture.
    ///
    /// The buffer must have [`required_len`](Self::required_len) bytes once it is as large as it can be.
    ///
    /// # Errors
    ///
    /// Returns an error if the rows are longer than `stride`, or if the file is damaged.
    pub fn decode_into(&self, pixels: &mut dyn PixelBuffer, stride: usize) -> Result<()> {
        let len = self.required_len(stride)?;
        let Container {
            width,
            height,
            transform,
            is_premultiplied,
            color_format,
            ..
        } = self.container;
        let size = (width as usize, height as usize);

        // The transparency of the whole picture, before the rotation.
        let mut alpha = Vec::new();
        if let Some(cells) = &self.container.alpha {
            decode_cells(cells, size, |[column, row, width, height], frame| {
                grow(&mut alpha, (row + height) * size.0, u8::MAX)?;
                let out = &mut alpha[row * size.0 + column..];
                copy_alpha(frame, width, height, out, size.0);
                Ok(())
            })?;
        }

        let mut converter = Converter::default();
        decode_cells(&self.container.color, size, |cell, frame| {
            let Some([column, row, width, height]) = transform.visible(cell) else {
                return Ok(());
            };
            // The last pixel of the cell is in one of its corners.
            let ends = [(0, 0), (width - 1, 0), (0, height - 1), (width - 1, height - 1)];
            let ends = ends.map(|(x, y)| transform.place(column + x, row + y, PIXEL_LEN, stride).start);
            let end = ends.into_iter().fold(0, usize::max) + PIXEL_LEN;
            let out = pixels.prefix_mut(end);

            let area = [column - cell[0], row - cell[1], width, height];
            converter.convert(frame, color_format, area, |[x, y, width, _], block| {
                let (column, row) = (cell[0] + x, cell[1] + y);
                let place = transform.place(column, row, PIXEL_LEN, stride);
                for (index, line) in block.chunks_exact_mut(width * PIXEL_LEN).enumerate() {
                    if let Some(alpha) = alpha.get((row + index) * size.0 + column..) {
                        set_alpha(line, alpha, is_premultiplied);
                    }
                    // All these positions are between the corners.
                    let start = place.start_of_row(index);
                    if usize::try_from(place.next) == Ok(PIXEL_LEN) {
                        out[start..][..line.len()].copy_from_slice(line);
                    } else {
                        let mut position = start;
                        for pixel in line.chunks_exact(PIXEL_LEN) {
                            out[position..][..PIXEL_LEN].copy_from_slice(pixel);
                            position = position.wrapping_add_signed(place.next);
                        }
                    }
                }
            })
        })?;
        // The rows may not have come in order.
        pixels.prefix_mut(len);
        Ok(())
    }
}

/// Decodes the frames one after the other. `use_frame` gets the area of the picture that each one is for.
fn decode_cells(
    cells: &Cells<'_>,
    (width, height): (usize, usize),
    mut use_frame: impl FnMut(Area, &Frame) -> Result<()>,
) -> Result<()> {
    let mut decoder = xmf_av1::Decoder::new(DecoderConfig {
        // The caller has accepted the size.
        max_frame_pixels: u64::from(cells.width) * u64::from(cells.height),
        ..DecoderConfig::default()
    });
    let (cell_width, cell_height) = (cells.width as usize, cells.height as usize);
    for (index, location) in cells.frames.iter().enumerate() {
        let (row, column) = (index / cells.columns * cell_height, index % cells.columns * cell_width);
        // The last ones can be larger than what is left.
        let area = [
            column,
            row,
            cell_width.min(width - column),
            cell_height.min(height - row),
        ];
        decoder.decode(&location.read()?)?;
        let frame = decoder
            .next_frame()
            .ok_or(DecodeError::Corrupt("a picture has no frame"))?;
        if (frame.width(), frame.height()) != (cells.width, cells.height) {
            return Err(WRONG_SIZE);
        }
        use_frame(area, frame)?;
    }
    Ok(())
}
