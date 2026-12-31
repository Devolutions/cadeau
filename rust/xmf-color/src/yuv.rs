//! Converts all the formats that video decoders give to BGRA.

use bytemuck::cast;
use wide::{i16x8, i32x8, u8x16};

use crate::convert::yuv420_to_bgra;
use crate::error::{ConvertError, PlaneName};
use crate::plane::{check_plane, Plane, PlaneMut, Size, Yuv420, Yuv444, BYTES_PER_PIXEL};
use crate::yuv444::yuv444_to_bgra;

/// How many pixels share a sample of U and V.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ChromaFormat {
    /// There is no U or V. Their planes are ignored.
    Monochrome,
    /// Blocks of 2x2 pixels.
    I420,
    /// Two pixels of a row.
    I422,
    /// Two pixels of a column.
    I440,
    /// One pixel.
    I444,
}

/// How Y, U and V are made from colors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Matrix {
    /// They are G, B and R. This is only possible with [`ChromaFormat::I444`].
    Identity,
    /// ITU-R BT.709, for most videos in high definition.
    Bt709,
    /// FCC rules of 1953.
    Fcc,
    /// ITU-R BT.601, for videos in standard definition.
    Bt601,
    /// SMPTE 240M.
    Smpte240,
    /// ITU-R BT.2020, with non-constant luminance.
    Bt2020,
}

/// Values that the samples can have.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Range {
    /// From 16 to 235 for Y with 8 bits, and from 16 to 240 for U and V.
    Studio,
    /// All values.
    Full,
}

/// Format of a [`YuvImage`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct YuvFormat {
    /// From 8 to 12.
    pub bit_depth: u8,
    /// Size of U and V.
    pub chroma: ChromaFormat,
    /// Meaning of Y, U and V.
    pub matrix: Matrix,
    /// Meaning of the lowest and highest values.
    pub range: Range,
}

/// An image to read, as decoders give it.
#[derive(Debug, Clone, Copy)]
pub struct YuvImage<'a> {
    /// Y, U and V. Above 8 bits, a sample has two bytes, in the order of the processor.
    pub planes: [Plane<'a>; 3],
    /// What the samples are.
    pub format: YuvFormat,
}

/// Converts an image of any format to BGRA with 8 bits, and with an alpha of 255.
///
/// Images like those of [`yuv420_to_bgra`] and [`yuv444_to_bgra`] give the same bytes as these functions. For the others,
/// colors are at most 0.6 away from the exact ones. Each pixel has the U and the V of its block, without interpolation. Colors with a high
/// dynamic range are not adapted to a usual screen.
///
/// An empty image is accepted and does nothing.
///
/// # Errors
///
/// Fails without writing anything when a plane cannot hold an image of this size, or when the format is not possible.
pub fn yuv_to_bgra(src: &YuvImage<'_>, dst: &mut PlaneMut<'_>, size: Size) -> Result<(), ConvertError> {
    let format = src.format;
    let [y, u, v] = src.planes;
    if (format.bit_depth, format.matrix, format.range) == (8, Matrix::Bt709, Range::Full) {
        match format.chroma {
            ChromaFormat::I420 => return yuv420_to_bgra(Yuv420 { y, u, v }, dst, size),
            ChromaFormat::I444 => return yuv444_to_bgra(Yuv444 { y, u, v }, dst, size),
            _ => {}
        }
    }
    let is_possible = format.matrix != Matrix::Identity || format.chroma == ChromaFormat::I444;
    if !(8..=12).contains(&format.bit_depth) || !is_possible {
        return Err(ConvertError::UnsupportedFormat { format });
    }
    if size.width == 0 || size.height == 0 {
        return Ok(());
    }

    let overflow = ConvertError::SizeOverflow { size };
    let sample_len = if format.bit_depth > 8 { 2 } else { 1 };
    let (step_x, step_y) = match format.chroma {
        ChromaFormat::Monochrome | ChromaFormat::I444 => (1, 1),
        ChromaFormat::I420 => (2, 2),
        ChromaFormat::I422 => (2, 1),
        ChromaFormat::I440 => (1, 2),
    };
    let has_chroma = format.chroma != ChromaFormat::Monochrome;
    let bgra_row = size.width.checked_mul(BYTES_PER_PIXEL).ok_or(overflow)?;
    let chroma_row = size.width.div_ceil(step_x) * sample_len;
    let chroma_rows = size.height.div_ceil(step_y);
    check_plane(
        PlaneName::Bgra,
        (dst.data.len(), dst.stride),
        bgra_row,
        size.height,
        size,
    )?;
    check_plane(
        PlaneName::Y,
        (y.data.len(), y.stride),
        size.width * sample_len,
        size.height,
        size,
    )?;
    if has_chroma {
        check_plane(PlaneName::U, (u.data.len(), u.stride), chroma_row, chroma_rows, size)?;
        check_plane(PlaneName::V, (v.data.len(), v.stride), chroma_row, chroma_rows, size)?;
    }

    let factors = Factors::new(format);
    let middle = 1 << (format.bit_depth - 1);
    // The samples of a row, one for each pixel, up to a whole vector.
    let len = size.width.div_ceil(PIXELS) * PIXELS;
    let [mut luma, mut blue, mut red] = [vec![0; len], vec![middle; len], vec![middle; len]];
    for line in 0..size.height {
        load(y, line, sample_len, 1, &mut luma[..size.width]);
        if has_chroma && line % step_y == 0 {
            load(u, line / step_y, sample_len, step_x, &mut blue[..size.width]);
            load(v, line / step_y, sample_len, step_x, &mut red[..size.width]);
        }
        let row = &mut dst.data[line * dst.stride..][..bgra_row];
        let samples = luma
            .chunks_exact(PIXELS)
            .zip(blue.chunks_exact(PIXELS).zip(red.chunks_exact(PIXELS)));
        for (bgra, (y, (u, v))) in row.chunks_mut(PIXELS * BYTES_PER_PIXEL).zip(samples) {
            let pixels = factors.convert(vector(y), vector(u), vector(v));
            bgra.copy_from_slice(&pixels[..bgra.len()]);
        }
    }
    Ok(())
}

/// Pixels converted at once.
const PIXELS: usize = 8;

fn vector(samples: &[i16]) -> i16x8 {
    let mut lanes = [0; PIXELS];
    lanes.copy_from_slice(samples);
    i16x8::new(lanes)
}

/// Reads a row. With a step of 2, each sample is for two pixels.
fn load(plane: Plane<'_>, line: usize, sample_len: usize, step: usize, out: &mut [i16]) {
    let row = &plane.data[line * plane.stride..];
    if sample_len == 1 {
        spread(row.iter().map(|sample| i16::from(*sample)), step, out);
    } else {
        let samples = row.chunks_exact(2);
        spread(
            samples.map(|sample| i16::from_ne_bytes([sample[0], sample[1]])),
            step,
            out,
        );
    }
}

#[inline]
fn spread(mut samples: impl Iterator<Item = i16>, step: usize, out: &mut [i16]) {
    if step == 1 {
        out.iter_mut().zip(samples).for_each(|(out, sample)| *out = sample);
    } else {
        let mut pairs = out.chunks_exact_mut(2);
        for (pair, sample) in pairs.by_ref().zip(samples.by_ref()) {
            pair.copy_from_slice(&[sample; 2]);
        }
        pairs
            .into_remainder()
            .iter_mut()
            .zip(samples)
            .for_each(|(out, sample)| *out = sample);
    }
}

/// Factors of the samples, with a fixed point.
struct Factors {
    is_identity: bool,
    /// Number of bits after the point.
    shift: i32,
    /// Y of black.
    black: i16,
    /// Value of U and V without color.
    middle: i16,
    y: i16,
    red_v: i16,
    green_u: i16,
    green_v: i16,
    blue_u: i16,
}

impl Factors {
    /// The bit depth is from 8 to 12.
    fn new(format: YuvFormat) -> Self {
        // Parts of red and blue in Y.
        let (red, blue) = match format.matrix {
            Matrix::Identity => (0.0, 0.0), // Not used.
            Matrix::Bt709 => (0.2126, 0.0722),
            Matrix::Fcc => (0.30, 0.11),
            Matrix::Bt601 => (0.299, 0.114),
            Matrix::Smpte240 => (0.212, 0.087),
            Matrix::Bt2020 => (0.2627, 0.0593),
        };
        let green = 1.0 - red - blue;
        let extra_bits = format.bit_depth - 8;
        let highest = f64::from((1u32 << format.bit_depth) - 1);
        let unit = f64::from(1u32 << extra_bits);
        let (black, luma_range, chroma_range) = match format.range {
            Range::Studio => (16 << extra_bits, 219.0 * unit, 224.0 * unit),
            Range::Full => (0, highest, highest),
        };
        // With this, no factor is above 2.2 * 8192, and all the samples have the same precision.
        let shift = 13 + i32::from(extra_bits);
        #[allow(clippy::cast_possible_truncation)] // See above.
        let fixed = |factor: f64, range: f64| (factor * 255.0 / range * f64::from(1u32 << shift)).round() as i16;
        let (from_v, from_u) = (2.0 * (1.0 - red), 2.0 * (1.0 - blue));
        Self {
            is_identity: format.matrix == Matrix::Identity,
            shift,
            black,
            middle: 1 << (format.bit_depth - 1),
            y: fixed(1.0, luma_range),
            red_v: fixed(from_v, chroma_range),
            green_u: fixed(-from_u * blue / green, chroma_range),
            green_v: fixed(-from_v * red / green, chroma_range),
            blue_u: fixed(from_u, chroma_range),
        }
    }

    #[inline]
    fn convert(&self, y: i16x8, u: i16x8, v: i16x8) -> [u8; PIXELS * BYTES_PER_PIXEL] {
        let half = i32x8::splat(1 << (self.shift - 1));
        let scale = |samples: i16x8, factor: i16| samples.mul_widen(i16x8::splat(factor));
        let narrow = |sum: i32x8| {
            let sum: i32x8 = (sum + half) >> self.shift;
            let values = i16x8::from_i32x8_saturate(sum);
            u8x16::narrow_i16x8(values, values)
        };
        let black = i16x8::splat(self.black);
        let luma = scale(y - black, self.y);
        let (b, g, r) = if self.is_identity {
            (scale(u - black, self.y), luma, scale(v - black, self.y))
        } else {
            let middle = i16x8::splat(self.middle);
            let (u, v) = (u - middle, v - middle);
            (
                luma + scale(u, self.blue_u),
                luma + scale(u, self.green_u) + scale(v, self.green_v),
                luma + scale(v, self.red_v),
            )
        };
        let br = u8x16::unpack_low(narrow(b), narrow(r));
        let g = u8x16::unpack_low(narrow(g), u8x16::ZERO);
        let opaque: u8x16 = cast([[0u8, 0, 0, 0xFF]; 4]);
        cast([u8x16::unpack_low(br, g) | opaque, u8x16::unpack_high(br, g) | opaque])
    }
}
