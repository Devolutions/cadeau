//! Converts the samples of a frame to pixels, by blocks.

use bytemuck::{cast_slice, Pod};
use xmf_av1::{ChromaFormat, ColorRange, Frame, Plane};
use xmf_color::{yuv_to_bgra, Matrix, PlaneMut, Range, Size, YuvFormat, YuvImage};

use crate::container::ColorFormat;
use crate::error::{DecodeError, Result, WRONG_SIZE};
use crate::memory::grow;
use crate::pixels::PIXEL_LEN;
use crate::transform::Area;

/// Size of the largest blocks.
const BLOCK_WIDTH: usize = 128;
const BLOCK_HEIGHT: usize = 16;
const BLOCK_LEN: usize = BLOCK_WIDTH * BLOCK_HEIGHT;

/// Converts frames to pixels.
#[derive(Debug, Default)]
pub(crate) struct Converter {
    /// U and V, with a sample for each pixel.
    eight: [Vec<u8>; 2],
    ten: [Vec<u16>; 2],
    pixels: Vec<u8>,
}

/// How to convert a frame, which can have a format from the boxes too.
fn yuv_format(frame: &Frame, color_format: Option<ColorFormat>) -> Result<YuvFormat> {
    let own_format = ColorFormat {
        matrix: frame.matrix_coefficients().into(),
        is_full_range: frame.color_range() == ColorRange::Full,
    };
    let ColorFormat { matrix, is_full_range } = color_format.unwrap_or(own_format);
    let chroma = match frame.chroma_format() {
        ChromaFormat::Monochrome => xmf_color::ChromaFormat::Monochrome,
        ChromaFormat::I444 => xmf_color::ChromaFormat::I444,
        // The samples between those of the frame are computed first.
        ChromaFormat::I420 => xmf_color::ChromaFormat::I444,
    };
    let matrix = match matrix {
        // Without U and V, it changes nothing.
        _ if frame.chroma_format() == ChromaFormat::Monochrome => Matrix::Bt601,
        0 if frame.chroma_format() == ChromaFormat::I444 => Matrix::Identity,
        0 => return Err(DecodeError::Corrupt("the colors cannot be subsampled")),
        1 => Matrix::Bt709,
        4 => Matrix::Fcc,
        // When it is not known, libavif and the browsers also use the one of JPEG.
        2 | 5 | 6 => Matrix::Bt601,
        7 => Matrix::Smpte240,
        9 => Matrix::Bt2020,
        _ => return Err(DecodeError::Unsupported("the matrix of the colors")),
    };
    Ok(YuvFormat {
        bit_depth: frame.bit_depth(),
        chroma,
        matrix,
        range: if is_full_range { Range::Full } else { Range::Studio },
    })
}

impl Converter {
    /// Converts an area of a frame. `use_block` gets the area of each block, and its pixels without space between the rows.
    pub(crate) fn convert(
        &mut self,
        frame: &Frame,
        color_format: Option<ColorFormat>,
        [first_column, first_row, width, height]: Area,
        mut use_block: impl FnMut(Area, &mut [u8]),
    ) -> Result<()> {
        let format = yuv_format(frame, color_format)?;
        grow(&mut self.pixels, BLOCK_LEN * PIXEL_LEN, 0)?;
        for row in (0..height).step_by(BLOCK_HEIGHT) {
            for column in (0..width).step_by(BLOCK_WIDTH) {
                let area = [
                    first_column + column,
                    first_row + row,
                    (width - column).min(BLOCK_WIDTH),
                    (height - row).min(BLOCK_HEIGHT),
                ];
                let Self { eight, ten, pixels } = self;
                if frame.bit_depth() > 8 {
                    convert_block(frame, format, area, ten, pixels)?;
                } else {
                    convert_block(frame, format, area, eight, pixels)?;
                }
                use_block(area, &mut pixels[..area[2] * area[3] * PIXEL_LEN]);
            }
        }
        Ok(())
    }
}

/// Converts a block to pixels without space between the rows.
fn convert_block<S>(
    frame: &Frame,
    format: YuvFormat,
    area: Area,
    chroma: &mut [Vec<S>; 2],
    pixels: &mut [u8],
) -> Result<()>
where
    u16: From<S>,
    S: TryFrom<u16> + Pod,
{
    let [column, row, width, height] = area;
    let planes = frame.planes();
    let start = |plane: &Plane<'_>| row * plane.stride() + column * size_of::<S>();
    let mut parts = planes.map(|plane| xmf_color::Plane {
        // Empty without U and V. With 4:2:0, those planes are replaced.
        data: plane.data().get(start(&plane)..).unwrap_or_default(),
        stride: plane.stride(),
    });
    if frame.chroma_format() == ChromaFormat::I420 {
        for (out, plane) in chroma.iter_mut().zip(&planes[1..]) {
            grow(out, BLOCK_LEN, S::zeroed())?;
            upsample(cast_slice(plane.data()), plane, area, out);
        }
        for (part, samples) in parts[1..].iter_mut().zip(&*chroma) {
            *part = xmf_color::Plane {
                data: cast_slice(samples),
                stride: BLOCK_WIDTH * size_of::<S>(),
            };
        }
    }
    let mut out = PlaneMut {
        data: pixels,
        stride: width * PIXEL_LEN,
    };
    // The planes have the size of the frame, which has this area.
    yuv_to_bgra(&YuvImage { planes: parts, format }, &mut out, Size { width, height }).map_err(|_| WRONG_SIZE)
}

/// Computes a sample of U or V for each pixel. Each one of the frame is in the middle of four pixels, and the nearest ones
/// have weights of 9, 3, 3 and 1.
fn upsample<S>(samples: &[S], plane: &Plane<'_>, [column, row, width, height]: Area, out: &mut [S])
where
    u16: From<S>,
    S: TryFrom<u16> + Copy,
{
    /// From the sample before the first one, to the one after the last one.
    const SUMS_LEN: usize = BLOCK_WIDTH / 2 + 3;

    let stride = plane.stride() / size_of::<S>();
    let (plane_width, plane_height) = (plane.width() as usize, plane.height() as usize);
    let line = |row: usize| &samples[row * stride..][..plane_width];
    for (row, out) in (row..row + height).zip(out.chunks_exact_mut(BLOCK_WIDTH)) {
        let other = if row % 2 == 0 {
            (row / 2).saturating_sub(1)
        } else {
            (row / 2 + 1).min(plane_height - 1)
        };
        let (near, other) = (line(row / 2), line(other));
        let mut sums = [0u16; SUMS_LEN];
        let first = (column / 2).saturating_sub(1);
        let last = ((column + width - 1) / 2 + 1).min(plane_width - 1);
        // At the edges of the frame, the last sample is repeated.
        let start = first + 1 - column / 2;
        let count = last + 1 - first;
        let pairs = near[first..=last].iter().zip(&other[first..=last]);
        for (sum, (near, other)) in sums[start..].iter_mut().zip(pairs) {
            *sum = 3 * u16::from(*near) + u16::from(*other);
        }
        if start == 1 {
            sums[0] = sums[1];
        }
        sums[start + count] = sums[start + count - 1];

        // Pairs of pixels, from an even column.
        let mut values = [0u16; 2 * (SUMS_LEN - 2)];
        for (pair, sums) in values.chunks_exact_mut(2).zip(sums.windows(3)) {
            pair[0] = (3 * sums[1] + sums[0] + 8) >> 4;
            pair[1] = (3 * sums[1] + sums[2] + 8) >> 4;
        }
        for (out, value) in out[..width].iter_mut().zip(&values[column % 2..]) {
            // It is between the samples.
            if let Ok(value) = S::try_from(*value) {
                *out = value;
            }
        }
    }
}

/// Copies the first plane of a frame to a part of a picture, with all the values from 0 to 255.
pub(crate) fn copy_alpha(frame: &Frame, width: usize, height: usize, out: &mut [u8], stride: usize) {
    let highest = (1i32 << frame.bit_depth()) - 1;
    let unit = 1i32 << (frame.bit_depth() - 8);
    let (least, range) = match frame.color_range() {
        ColorRange::Full => (0, highest),
        ColorRange::Studio => (16 * unit, 219 * unit),
    };
    let opacity = |sample: i32| {
        let value = ((sample - least) * 255 + range / 2).div_euclid(range);
        u8::try_from(value.max(0)).unwrap_or(u8::MAX)
    };
    let [plane, _, _] = frame.planes();
    for (samples, out) in plane.rows().take(height).zip(out.chunks_mut(stride)) {
        let out = &mut out[..width];
        if frame.bit_depth() > 8 {
            let samples: &[u16] = cast_slice(samples);
            for (out, sample) in out.iter_mut().zip(samples) {
                *out = opacity(i32::from(*sample));
            }
        } else if least == 0 {
            out.copy_from_slice(&samples[..width]);
        } else {
            for (out, sample) in out.iter_mut().zip(samples) {
                *out = opacity(i32::from(*sample));
            }
        }
    }
}

/// Gives pixels their opacity. If they were multiplied by it, this divides them.
pub(crate) fn set_alpha(pixels: &mut [u8], alpha: &[u8], is_premultiplied: bool) {
    for (pixel, alpha) in pixels.chunks_exact_mut(PIXEL_LEN).zip(alpha) {
        pixel[3] = *alpha;
        if is_premultiplied && *alpha < u8::MAX {
            let opacity = u16::from(*alpha);
            for color in &mut pixel[..3] {
                let value = (u16::from(*color) * 255 + opacity / 2).checked_div(opacity);
                *color = u8::try_from(value.unwrap_or(0)).unwrap_or(u8::MAX);
            }
        }
    }
}
