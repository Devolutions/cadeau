//! Decoder of baseline and progressive pictures.

mod bit_reader;
mod coefficients;
mod color;
mod entropy;
mod huffman;
mod markers;
mod planes;
mod transform;
mod upsample;

use crate::decoder::coefficients::Coefficients;
use crate::decoder::entropy::{read_block, ScanReader};
use crate::decoder::markers::{ColorSpace, Frame, Parser, Scan};
use crate::decoder::planes::Planes;
use crate::error::{DecodeError, Result};
use crate::pixels::{Output, PixelBuffer};

/// Decoder of a JPEG file.
///
/// Color profiles and the orientation that some cameras add are ignored.
#[derive(Debug, Clone)]
pub struct Decoder<'a> {
    /// After the headers of the first scan.
    parser: Parser<'a>,
    first_scan: Scan,
    space: ColorSpace,
    width: u16,
    height: u16,
}

impl<'a> Decoder<'a> {
    /// Reads the headers of a file.
    ///
    /// # Errors
    ///
    /// Returns an error if the file is not a JPEG file, if its headers are not valid, or if it uses something that few
    /// files use: arithmetic coding, more than 8 bits, or no loss.
    pub fn new(file: &'a [u8]) -> Result<Self> {
        let mut parser = Parser::new(file)?;
        let first_scan = parser.next_scan()?.ok_or(DecodeError::Corrupt("no picture"))?;
        let frame = parser.frame()?;
        Ok(Self {
            first_scan,
            space: parser.color_space()?,
            width: frame.width as u16,
            height: frame.height as u16,
            parser,
        })
    }

    /// Width in pixels, from 1 to 65535.
    #[must_use]
    pub fn width(&self) -> u32 {
        self.width.into()
    }

    /// Height in pixels, from 1 to 65535.
    #[must_use]
    pub fn height(&self) -> u32 {
        self.height.into()
    }

    /// Decodes the picture into rows of pixels, which start `stride` bytes apart.
    ///
    /// Each pixel is made of the bytes blue, green, red and alpha, which is always 255.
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
        Output::required_len(stride, self.width.into(), self.height.into())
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
        let mut output = Output::new(pixels, stride, self.width.into());
        let frame = self.parser.frame()?;
        if !frame.is_progressive && self.first_scan.components.len() == frame.components.len() {
            return self.decode_only_scan(frame, &mut output);
        }

        let mut parser = self.parser.clone();
        let mut coefficients = Coefficients::new(frame);
        let mut rest = coefficients.read_scan(parser.rest(), &self.first_scan)?;
        while frame.is_progressive || !coefficients.is_complete() {
            parser.set_rest(rest);
            match parser.next_scan()? {
                Some(scan) => rest = coefficients.read_scan(parser.rest(), &scan)?,
                None => break,
            }
        }
        if !coefficients.is_complete() {
            return Err(DecodeError::Corrupt("missing scan"));
        }
        let frame = parser.frame()?;
        let mut planes = Planes::new(frame, self.space)?;
        coefficients.output(frame, &mut planes, &mut output)
    }

    /// Decodes a picture that has all its components in one scan, without keeping the coefficients.
    fn decode_only_scan(&self, frame: &Frame, output: &mut Output<'_>) -> Result<()> {
        let mut planes = Planes::new(frame, self.space)?;
        let mut reader = ScanReader::new(self.parser.rest(), &self.first_scan);
        let mut block = [0; 64];
        for unit_y in 0..frame.unit_rows() {
            for unit_x in 0..frame.units_per_row() {
                reader.start_unit()?;
                for (component, prediction) in self.first_scan.components.iter().zip(0..) {
                    let tables = component.tables()?;
                    let prediction: usize = prediction;
                    for y in 0..component.v {
                        for x in unit_x * component.h..(unit_x + 1) * component.h {
                            let (difference, last) = read_block(&mut reader.bits, tables, &mut block);
                            let prediction = &mut reader.predictions[prediction];
                            *prediction = prediction.wrapping_add(difference);
                            block[0] = *prediction;
                            planes.set_block(component.index, (x, y), &block, last);
                            if last > 0 {
                                block = [0; 64];
                            }
                        }
                    }
                }
            }
            reader.check()?;
            planes.output(unit_y, output);
        }
        Ok(())
    }
}
