//! Conversion of VP8 pictures to BGRA.
//!
//! The chroma samples are interpolated, as libwebp does unless it is told otherwise.

use core::ops::Range;

use wide::{i16x8, u16x8, u8x16};
use xmf_vp8::PictureRows;

use crate::error::Result;
use crate::memory;
use crate::pixels::Output;
use crate::simd;

/// Number of pixels that are converted together.
const BLOCK: usize = 32;
/// Number of chroma samples needed for a block, which starts between two of them.
const BLOCK_CHROMA: usize = BLOCK / 2 + 1;

/// Converts the rows of a picture, from the top.
pub(crate) struct Converter<'a> {
    width: usize,
    height: usize,
    /// The transparency of the picture. Opaque if empty.
    alpha: &'a [u8],
    /// The last luma row, and its chroma, which wait for the next chroma row.
    last: [Vec<u8>; 3],
}

/// A row to convert.
struct Line<'a> {
    luma: &'a [u8],
    alpha: Option<&'a [u8]>,
    out: &'a mut [u8],
}

/// Chroma rows, U then V.
type Chroma<'a> = [&'a [u8]; 2];

impl<'a> Converter<'a> {
    pub(crate) fn new(width: usize, height: usize, alpha: &'a [u8]) -> Result<Self> {
        let chroma_width = width.div_ceil(2);
        Ok(Self {
            width,
            height,
            alpha,
            last: [
                memory::zeros(width)?,
                memory::zeros(chroma_width)?,
                memory::zeros(chroma_width)?,
            ],
        })
    }

    /// Converts the next rows. The last one is only converted with the next ones.
    pub(crate) fn convert(&mut self, rows: &PictureRows<'_>, output: &mut Output<'_>) {
        let first = rows.first as usize;
        let [luma, u, v] = &rows.planes;
        let end = first + luma.height() as usize;
        let mut luma_rows = (first..).zip(luma.rows());
        let mut chroma_rows = u.rows().zip(v.rows()).map(|(u, v)| [u, v]);
        let (Some((_, first_luma)), Some(mut chroma)) = (luma_rows.next(), chroma_rows.next()) else {
            return;
        };

        if first == 0 {
            // There are no chroma samples above.
            convert_lines(self.line(0, first_luma, output.row(0)), None, chroma, chroma);
        } else {
            let [last_luma, last_u, last_v] = &self.last;
            let [upper, lower] = output.two_rows(first - 1);
            convert_lines(
                self.line(first - 1, last_luma, upper),
                Some(self.line(first, first_luma, lower)),
                [last_u, last_v],
                chroma,
            );
        }
        while let Some((y, luma)) = luma_rows.next() {
            if let Some(((_, next_luma), next_chroma)) = luma_rows.next().zip(chroma_rows.next()) {
                let [upper, lower] = output.two_rows(y);
                convert_lines(
                    self.line(y, luma, upper),
                    Some(self.line(y + 1, next_luma, lower)),
                    chroma,
                    next_chroma,
                );
                chroma = next_chroma;
            } else if end == self.height {
                convert_lines(self.line(y, luma, output.row(y)), None, chroma, chroma);
            } else {
                for (last, row) in self.last.iter_mut().zip([luma, chroma[0], chroma[1]]) {
                    last.copy_from_slice(row);
                }
            }
        }
    }

    fn line<'b>(&'b self, y: usize, luma: &'b [u8], out: &'b mut [u8]) -> Line<'b> {
        Line {
            luma,
            alpha: self.alpha.get(y * self.width..(y + 1) * self.width),
            out,
        }
    }
}

/// Converts the row that is just below the center of the `above` chroma samples, and the next one, which is just above
/// the center of the `below` ones.
fn convert_lines(mut upper: Line<'_>, mut lower: Option<Line<'_>>, above: Chroma<'_>, below: Chroma<'_>) {
    let width = upper.luma.len();
    // The first pixel is on the left of the center of the first sample.
    let first = |near: Chroma<'_>, far: Chroma<'_>| {
        [0, 1].map(|p| ((3 * u16::from(near[p][0]) + u16::from(far[p][0]) + 2) >> 2) as u8)
    };
    convert_first_pixel(&mut upper, first(above, below));
    if let Some(lower) = &mut lower {
        convert_first_pixel(lower, first(below, above));
    }
    // The chroma samples of the block that starts at `1 + 2 * i` start at `i`.
    let blocks = (above[0].len() - 1) / (BLOCK / 2);
    let mut start = 1;
    for i in 0..blocks {
        let block = |row| -> &[u8; BLOCK_CHROMA] { chroma_block(row, i * (BLOCK / 2)) };
        let end = width.min(start + BLOCK);
        convert_blocks(
            &mut upper,
            lower.as_mut(),
            start..end,
            above.map(block),
            below.map(block),
        );
        start = end;
    }
    if start < width {
        let last = |rows: Chroma<'_>| {
            rows.map(|row| {
                let row = &row[blocks * (BLOCK / 2)..];
                let mut block = [row[row.len() - 1]; BLOCK_CHROMA];
                block[..row.len()].copy_from_slice(row);
                block
            })
        };
        let (last_above, last_below) = (last(above), last(below));
        convert_blocks(
            &mut upper,
            lower.as_mut(),
            start..width,
            [&last_above[0], &last_above[1]],
            [&last_below[0], &last_below[1]],
        );
    }
}

fn convert_first_pixel(line: &mut Line<'_>, [u, v]: [u8; 2]) {
    let [blue, green, red] = pixel_color(line.luma[0], u, v);
    let alpha = line.alpha.map_or(255, |alpha| alpha[0]);
    line.out[..4].copy_from_slice(&[blue, green, red, alpha]);
}

/// Computes blue, green and red, as [`to_rgb`] does for several pixels.
fn pixel_color(y: u8, u: u8, v: u8) -> [u8; 3] {
    let times = |sample: u8, factor: i32| (i32::from(sample) * factor) >> 8;
    let clip = |value: i32| (value >> 6).clamp(0, 255) as u8;
    let y = times(y, 19077);
    [
        clip(y + times(u, 33050) - 17685),
        clip(y - times(u, 6419) - times(v, 13320) + 8708),
        clip(y + times(v, 26149) - 14234),
    ]
}

#[inline(always)]
fn chroma_block(row: &[u8], start: usize) -> &[u8; BLOCK_CHROMA] {
    row[start..start + BLOCK_CHROMA]
        .try_into()
        .expect("the length is right")
}

/// Converts a block of one or two rows.
#[inline(always)]
fn convert_blocks(
    upper: &mut Line<'_>,
    lower: Option<&mut Line<'_>>,
    range: Range<usize>,
    above: [&[u8; BLOCK_CHROMA]; 2],
    below: [&[u8; BLOCK_CHROMA]; 2],
) {
    let (upper_u, lower_u) = interpolate(above[0], below[0]);
    let (upper_v, lower_v) = interpolate(above[1], below[1]);
    convert_block(upper, range.clone(), upper_u, upper_v);
    if let Some(lower) = lower {
        convert_block(lower, range, lower_u, lower_v);
    }
}

type Samples = [u8x16; 2];

/// Computes the samples of a block, for the row that is nearer to `above`, then for the one that is nearer to `below`.
///
/// With `a` and `b` two samples of the nearest row, and `c` and `d` those of the other one, the first sample between
/// them is `(9 * a + 3 * b + 3 * c + d + 8) / 16`.
#[inline(always)]
fn interpolate(above: &[u8; BLOCK_CHROMA], below: &[u8; BLOCK_CHROMA]) -> (Samples, Samples) {
    let load = |row: &[u8; BLOCK_CHROMA], start: usize| {
        let mut samples = [0; 16];
        samples.copy_from_slice(&row[start..start + 16]);
        u8x16::new(samples)
    };
    let (a, b, c, d) = (load(above, 0), load(above, 1), load(below, 0), load(below, 1));
    let one = u8x16::splat(1);

    // The bits that are lost by the means are taken into account, so that the results are exact.
    let (s, t) = (simd::average(a, d), simd::average(b, c));
    let (ad, bc, st) = (a ^ d, b ^ c, s ^ t);
    // (a + b + c + d) / 4
    let mean = simd::average(s, t) - ((ad | bc | st) & one);
    let diagonal =
        |differences: u8x16, near: u8x16| simd::average(mean, near) - (((differences & st) | (mean ^ near)) & one);
    // (a + 3 * b + 3 * c + d) / 8, and (3 * a + b + c + 3 * d) / 8.
    let (m_bc, m_ad) = (diagonal(bc, t), diagonal(ad, s));

    let row = |left, right, m_left, m_right| {
        let (left, right) = (simd::average(left, m_left), simd::average(right, m_right));
        [u8x16::unpack_low(left, right), u8x16::unpack_high(left, right)]
    };
    (row(a, b, m_bc, m_ad), row(c, d, m_ad, m_bc))
}

/// Converts at most [`BLOCK`] pixels of a line.
#[inline(always)]
fn convert_block(line: &mut Line<'_>, range: Range<usize>, u: Samples, v: Samples) {
    let Range { start, end } = range;
    let len = end - start;
    if len == BLOCK {
        let alpha = line.alpha.map(|alpha| &alpha[start..end]);
        convert_pixels(&line.luma[start..end], alpha, u, v, &mut line.out[start * 4..end * 4]);
        return;
    }
    let pad = |row: &[u8]| {
        let mut block = [0; BLOCK];
        block[..len].copy_from_slice(&row[start..end]);
        block
    };
    let alpha = line.alpha.map(pad);
    let mut out = [0; BLOCK * 4];
    convert_pixels(&pad(line.luma), alpha.as_ref().map(|alpha| &alpha[..]), u, v, &mut out);
    line.out[start * 4..end * 4].copy_from_slice(&out[..len * 4]);
}

/// Converts the pixels of a block.
#[inline(always)]
fn convert_pixels(luma: &[u8], alpha: Option<&[u8]>, u: Samples, v: Samples, out: &mut [u8]) {
    let load = |row: &[u8], i: usize| {
        let mut samples = [0; 16];
        samples.copy_from_slice(&row[i * 16..][..16]);
        u8x16::new(samples)
    };
    for (i, out) in out.chunks_exact_mut(64).enumerate() {
        let y = load(luma, i);
        let alpha = alpha.map_or_else(|| u8x16::splat(255), |alpha| load(alpha, i));
        let low = to_rgb([y, u[i], v[i]].map(|samples| u8x16::unpack_low(u8x16::ZERO, samples)));
        let high = to_rgb([y, u[i], v[i]].map(|samples| u8x16::unpack_high(u8x16::ZERO, samples)));
        let [red, green, blue] = [0, 1, 2].map(|i| u8x16::narrow_i16x8(low[i], high[i]));
        let blue_green = [u8x16::unpack_low(blue, green), u8x16::unpack_high(blue, green)];
        let red_alpha = [u8x16::unpack_low(red, alpha), u8x16::unpack_high(red, alpha)];
        for (i, out) in out.chunks_exact_mut(32).enumerate() {
            let (low, high) = simd::unpack_u16(blue_green[i], red_alpha[i]);
            out[..16].copy_from_slice(low.as_array_ref());
            out[16..].copy_from_slice(high.as_array_ref());
        }
    }
}

/// Computes red, green and blue from Y, U and V, which are in the high half of 16 bits. The results can be out of the
/// range of a byte.
#[inline(always)]
fn to_rgb(samples: [u8x16; 3]) -> [i16x8; 3] {
    let [y, u, v] = samples.map(bytemuck::cast::<u8x16, u16x8>);
    let times = |samples: u16x8, factor: u16| samples.mul_keep_high(u16x8::splat(factor));
    let signed = |values: u16x8| bytemuck::cast::<u16x8, i16x8>(values);
    // 14 bits are after the point in the factors.
    let y = times(y, 19077);
    let red = y - u16x8::splat(14234) + times(v, 26149);
    let green = y + u16x8::splat(8708) - (times(u, 6419) + times(v, 13320));
    // This one does not fit in a signed number.
    let blue = y.saturating_add(times(u, 33050)).saturating_sub(u16x8::splat(17685));
    [signed(red) >> 6, signed(green) >> 6, signed(simd::shift_right_6(blue))]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_are_interpolated_exactly() {
        let mut seed = 1u32;
        let mut random = || {
            seed = seed.wrapping_mul(0x915f_77f5).wrapping_add(1);
            (seed >> 24) as u8
        };
        for _ in 0..2000 {
            let (above, below): ([u8; BLOCK_CHROMA], [u8; BLOCK_CHROMA]) =
                (core::array::from_fn(|_| random()), core::array::from_fn(|_| random()));
            let (upper, lower) = interpolate(&above, &below);
            for x in 0..BLOCK {
                let (near, far) = (x.div_ceil(2), x / 2);
                let (near, far) = if x % 2 == 0 { (near, far + 1) } else { (near, far) };
                let sample = |row: &[u8; BLOCK_CHROMA], i: usize| u32::from(row[i]);
                let expected = |a: &[u8; BLOCK_CHROMA], b: &[u8; BLOCK_CHROMA]| {
                    (9 * sample(a, near) + 3 * sample(a, far) + 3 * sample(b, near) + sample(b, far) + 8) / 16
                };
                assert_eq!(u32::from(upper[x / 16].to_array()[x % 16]), expected(&above, &below));
                assert_eq!(u32::from(lower[x / 16].to_array()[x % 16]), expected(&below, &above));
            }
        }
    }

    #[test]
    fn colors_are_those_of_libwebp() {
        for y in (0..=255).step_by(5) {
            for u in (0..=255).step_by(5) {
                for v in (0..=255).step_by(5) {
                    let mut out = [0; BLOCK * 4];
                    let [u_samples, v_samples] = [u, v].map(|sample| [u8x16::splat(sample); 2]);
                    convert_pixels(&[y; BLOCK], None, u_samples, v_samples, &mut out);
                    let [blue, green, red] = pixel_color(y, u, v);
                    let expected = [blue, green, red, 255];
                    assert!(out.chunks_exact(4).all(|pixel| pixel == expected), "{y} {u} {v}");
                }
            }
        }
    }
}
