use xmf_color::{yuv_to_bgra, ChromaFormat, Plane, PlaneMut, Rect, Size, YuvFormat, YuvImage};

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

    /// Converts an area of the picture. `bgra` has room for the whole picture, and the pixels outside of the area stay the same. Those
    /// of the area become the same as with [`to_bgra`](Self::to_bgra). What is outside of the picture is ignored.
    ///
    /// # Errors
    ///
    /// Same as [`to_bgra`](Self::to_bgra). Only the rows of the area must be in `bgra`.
    pub fn to_bgra_area(&self, bgra: &mut [u8], stride: usize, area: Rect) -> Result<(), Error> {
        let size = to_size(self.width, self.height)?;
        let (step_x, step_y) = chroma_steps(self.chroma);
        let ends = |start: usize, len: usize, limit: usize, step: usize| {
            let start = start.min(limit);
            let end = start.saturating_add(len).min(limit);
            // Pixels share their colors by pairs. An area that starts in the middle of one is converted in two parts.
            let middle = start.next_multiple_of(step).min(end);
            [start, middle, end]
        };
        let columns = ends(area.x, area.width, size.width, step_x);
        let rows = ends(area.y, area.height, size.height, step_y);
        for y in rows.windows(2) {
            for x in columns.windows(2) {
                let part = Rect {
                    x: x[0],
                    y: y[0],
                    width: x[1] - x[0],
                    height: y[1] - y[0],
                };
                if part.width > 0 && part.height > 0 {
                    let start = part
                        .y
                        .saturating_mul(stride)
                        .saturating_add(part.x * Self::BYTES_PER_PIXEL);
                    let pixels = bgra.get_mut(start..).unwrap_or_default();
                    self.part(part).to_bgra(pixels, stride)?;
                }
            }
        }
        Ok(())
    }

    /// An area of the picture, which is not empty, as a picture. It must start where the samples of U and V do, or have only one
    /// column or row.
    #[allow(clippy::cast_possible_truncation)] // The picture is larger, and its size has 32 bits.
    fn part(&self, area: Rect) -> Self {
        let sample_len = if self.bit_depth > 8 { 2 } else { 1 };
        let part = |plane: Plane<'a>, x: usize, y: usize| Plane {
            data: plane.data.get(y * plane.stride + x * sample_len..).unwrap_or_default(),
            stride: plane.stride,
        };
        let (step_x, step_y) = chroma_steps(self.chroma);
        let [y, u, v] = self.planes;
        let chroma = |plane| part(plane, area.x / step_x, area.y / step_y);
        Self {
            width: area.width as u32,
            height: area.height as u32,
            planes: [part(y, area.x, area.y), chroma(u), chroma(v)],
            alpha: self.alpha.map(|alpha| part(alpha, area.x, area.y)),
            ..*self
        }
    }
}

/// How many columns and rows share a sample of U and V.
fn chroma_steps(chroma: ChromaFormat) -> (usize, usize) {
    match chroma {
        ChromaFormat::Monochrome | ChromaFormat::I444 => (1, 1),
        ChromaFormat::I420 => (2, 2),
        ChromaFormat::I422 => (2, 1),
        ChromaFormat::I440 => (1, 2),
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

#[cfg(test)]
mod tests {
    use xmf_color::Range;

    use super::*;

    const WIDTH: usize = 35;
    const HEIGHT: usize = 19;

    #[test]
    #[allow(clippy::cast_possible_truncation)]
    fn areas_are_the_same_as_the_whole_picture() {
        // Two bytes for each sample, in all the formats. The values are below 1024.
        let samples: Vec<u8> = (0..4 * WIDTH * HEIGHT)
            .flat_map(|index| ((index * 7919 % 1021) as u16).to_ne_bytes())
            .collect();
        let areas = [
            [0, 0, WIDTH, HEIGHT],
            [1, 1, 1, 1],
            [3, 5, 20, 7],
            [4, 2, 9, 30],
            [34, 18, 9, 9],
        ];
        let others = [
            [40, 2, 5, 5],
            [2, 19, 5, 5],
            [7, 7, 0, 4],
            [1, 1, usize::MAX, usize::MAX],
        ];
        let matrices = [
            Colors::UNKNOWN,
            Colors {
                matrix: 6,
                range: Some(Range::Studio),
            },
        ];
        for chroma in [
            ChromaFormat::Monochrome,
            ChromaFormat::I420,
            ChromaFormat::I422,
            ChromaFormat::I440,
            ChromaFormat::I444,
        ] {
            for (bit_depth, colors) in [(8, matrices[0]), (8, matrices[1]), (10, matrices[1])] {
                let plane = |start: usize| Plane {
                    data: &samples[start..],
                    stride: 2 * WIDTH + 2,
                };
                let picture = Picture {
                    width: WIDTH as u32,
                    height: HEIGHT as u32,
                    bit_depth,
                    chroma,
                    colors,
                    time_ns: 0,
                    planes: [plane(0), plane(200), plane(400)],
                    alpha: Some(plane(600)),
                };
                let stride = 4 * WIDTH + 3;
                let mut whole = vec![1; stride * HEIGHT];
                picture.to_bgra(&mut whole, stride).expect("the format is supported");
                for [x, y, width, height] in areas.into_iter().chain(others) {
                    let mut pixels = vec![1; stride * HEIGHT];
                    let area = Rect { x, y, width, height };
                    picture
                        .to_bgra_area(&mut pixels, stride, area)
                        .expect("the format is supported");
                    for (at, (pixel, expected)) in pixels.iter().zip(&whole).enumerate() {
                        let (column, row) = (at % stride / 4, at / stride);
                        let is_inside = at % stride < 4 * WIDTH
                            && (x..x.saturating_add(width)).contains(&column)
                            && (y..y.saturating_add(height)).contains(&row);
                        let expected = if is_inside { *expected } else { 1 };
                        assert_eq!(*pixel, expected, "{chroma:?} {bit_depth} {area:?} {column} {row}");
                    }
                }
                let area = Rect {
                    x: 0,
                    y: 1,
                    width: 1,
                    height: HEIGHT,
                };
                assert!(picture.to_bgra_area(&mut whole[..stride * 2], stride, area).is_err());
            }
        }
    }
}
