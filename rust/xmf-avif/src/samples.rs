//! Converts pixels to the samples of the frames.

use crate::error::EncodeError;
use crate::memory;
use crate::pixels::{Input, PIXEL_LEN};

/// Size of the areas whose invisible pixels are replaced together. The transform of most blocks is not smaller.
const AREA: usize = 8;

/// Number of fractional bits of the factors below.
const PRECISION: u32 = 16;
/// Factors of blue, green and red of BT.601, for all the values from 0 to 255. The sum is 1 for Y, and 0 for U and V.
const Y: [i32; 3] = [7471, 38470, 19595];
const U: [i32; 3] = [32768, -21709, -11059];
const V: [i32; 3] = [-5329, -27439, 32768];

/// Samples of a picture in YCbCr 4:2:0, with its transparency.
pub(crate) struct Samples {
    pub(crate) luma: Vec<u8>,
    pub(crate) chroma: [Vec<u8>; 2],
    /// `None` if the picture is opaque.
    pub(crate) alpha: Option<Vec<u8>>,
}

impl Samples {
    pub(crate) fn new(input: &Input<'_>) -> Result<Self, EncodeError> {
        let (width, height) = (input.width(), input.height());
        let chroma_len = width.div_ceil(2) * height.div_ceil(2);
        let is_opaque = (0..height).all(|y| is_opaque(input.row(y)));
        let mut samples = Self {
            luma: memory::with_room(width * height)?,
            chroma: [memory::with_room(chroma_len)?, memory::with_room(chroma_len)?],
            alpha: None,
        };
        if is_opaque {
            for y in (0..height).step_by(2) {
                // The last row counts twice if the height is odd.
                samples.add_rows(input.row(y), (y + 1 < height).then(|| input.row(y + 1)));
            }
            return Ok(samples);
        }

        let mut alpha = memory::with_room(width * height)?;
        let row_len = width * PIXEL_LEN;
        let mut rows = memory::with_room(AREA * row_len)?;
        for first in (0..height).step_by(AREA) {
            rows.clear();
            for y in first..height.min(first + AREA) {
                rows.extend_from_slice(input.row(y));
                alpha.extend(input.row(y).chunks_exact(PIXEL_LEN).map(|pixel| pixel[3]));
            }
            replace_invisible(&mut rows, row_len);
            for pair in rows.chunks(2 * row_len) {
                let (upper, lower) = pair.split_at(row_len);
                samples.add_rows(upper, (!lower.is_empty()).then_some(lower));
            }
        }
        samples.alpha = Some(alpha);
        Ok(samples)
    }

    /// Adds two rows, or only the last one. There is room for them.
    fn add_rows(&mut self, upper: &[u8], lower: Option<&[u8]>) {
        for row in [Some(upper), lower].into_iter().flatten() {
            self.luma.extend(row.chunks_exact(PIXEL_LEN).map(luma));
        }
        let lower = lower.unwrap_or(upper);
        // The last column counts twice if the width is odd.
        let pairs = || upper.chunks(2 * PIXEL_LEN).zip(lower.chunks(2 * PIXEL_LEN));
        for (plane, factors) in self.chroma.iter_mut().zip([U, V]) {
            plane.extend(pairs().map(|(upper, lower)| {
                let last = upper.len() - PIXEL_LEN;
                chroma(
                    |i| {
                        [upper[i], upper[last + i], lower[i], lower[last + i]]
                            .map(i32::from)
                            .iter()
                            .sum()
                    },
                    factors,
                )
            }));
        }
    }
}

#[inline]
fn luma(pixel: &[u8]) -> u8 {
    let sum = Y[0] * i32::from(pixel[0]) + Y[1] * i32::from(pixel[1]) + Y[2] * i32::from(pixel[2]);
    // At most 255, because the sum of the factors is 1.
    ((sum + (1 << (PRECISION - 1))) >> PRECISION) as u8
}

/// Computes a sample of U or V, from the sum of each component of four pixels.
#[inline]
fn chroma(sum: impl Fn(usize) -> i32, factors: [i32; 3]) -> u8 {
    const SHIFT: u32 = PRECISION + 2;
    let sum = factors[0] * sum(0) + factors[1] * sum(1) + factors[2] * sum(2);
    // Between -127.5 and 127.5, then 128 is added. 255.5 is rounded to 256, which is too large.
    (((sum + (1 << (SHIFT - 1))) >> SHIFT) + 128).min(255) as u8
}

fn is_opaque(row: &[u8]) -> bool {
    // This does not stop at the first one, so that the compiler makes it fast.
    row.chunks_exact(PIXEL_LEN).fold(u8::MAX, |all, pixel| all & pixel[3]) == u8::MAX
}

/// Gives to the pixels that cannot be seen the mean color of the others around them, so that they take less space. Their own
/// colors, which are often black, would also change the colors of the edges.
fn replace_invisible(rows: &mut [u8], row_len: usize) {
    /// What an area without any visible pixel has, if there is none before it either.
    const GRAY: [u8; 3] = [128; 3];

    let mut color = GRAY;
    for start in (0..row_len).step_by(AREA * PIXEL_LEN) {
        let area = start..row_len.min(start + AREA * PIXEL_LEN);
        let mut sums = [0u32; 3];
        let (mut count, mut total) = (0u32, 0u32);
        for pixel in rows
            .chunks_exact(row_len)
            .flat_map(|row| row[area.clone()].chunks_exact(PIXEL_LEN))
        {
            total += 1;
            if pixel[3] > 0 {
                count += 1;
                for (sum, value) in sums.iter_mut().zip(pixel) {
                    *sum += u32::from(*value);
                }
            }
        }
        if count == total {
            continue;
        }
        if count > 0 {
            color = sums.map(|sum| ((sum + count / 2) / count) as u8);
        }
        for pixel in rows
            .chunks_exact_mut(row_len)
            .flat_map(|row| row[area.clone()].chunks_exact_mut(PIXEL_LEN))
            .filter(|pixel| pixel[3] == 0)
        {
            pixel[..3].copy_from_slice(&color);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The formulas of ITU-T H.273, with real numbers.
    fn exact([b, g, r]: [f64; 3]) -> [f64; 3] {
        let y = 0.299 * r + 0.587 * g + 0.114 * b;
        [y, (b - y) / 1.772 + 128.0, (r - y) / 1.402 + 128.0]
    }

    #[test]
    fn samples_are_the_nearest_ones() {
        assert_eq!(Y.iter().sum::<i32>(), 1 << PRECISION);
        for factors in [U, V] {
            assert_eq!(factors.iter().sum::<i32>(), 0);
        }
        let values = [0u8, 1, 31, 64, 100, 127, 128, 200, 254, 255];
        for b in values {
            for g in values {
                for r in values {
                    let pixels = [b, g, r, 255].repeat(4);
                    let samples = Samples::new(&Input::new(&pixels, 8, 2, 2).unwrap()).unwrap();
                    assert!(samples.alpha.is_none());
                    let found = [samples.luma[0], samples.chroma[0][0], samples.chroma[1][0]];
                    for (found, exact) in found.into_iter().zip(exact([b, g, r].map(f64::from))) {
                        assert!((f64::from(found) - exact).abs() < 0.505, "{found} for {exact}");
                    }
                }
            }
        }
    }

    #[test]
    fn edges_are_repeated() {
        let pixels: Vec<u8> = [[0, 0, 255, 255], [255, 0, 0, 255], [0, 255, 0, 255]].concat();
        let samples = Samples::new(&Input::new(&pixels, 12, 3, 1).unwrap()).unwrap();
        assert_eq!(samples.luma, [76, 29, 150]);
        let mean = exact([127.5, 0.0, 127.5]);
        let green = exact([0.0, 255.0, 0.0]);
        for (plane, i) in samples.chroma.iter().zip([1, 2]) {
            assert_eq!(plane, &[mean[i], green[i]].map(|value| value.round() as u8));
        }
    }

    #[test]
    fn invisible_pixels_do_not_change_the_others() {
        // Two areas. The first one has a red pixel, and black ones that are not visible.
        let mut pixels = vec![0; 16 * 9 * PIXEL_LEN];
        pixels[20..24].copy_from_slice(&[0, 0, 255, 1]);
        let samples = Samples::new(&Input::new(&pixels, 64, 16, 9).unwrap()).unwrap();
        let alpha = samples.alpha.expect("not opaque");
        assert_eq!((alpha.len(), alpha[5]), (16 * 9, 1));
        assert_eq!(alpha.iter().filter(|alpha| **alpha > 0).count(), 1);
        assert!(samples.luma[..128].iter().all(|luma| *luma == 76));
        assert!(samples.chroma[1][..32].iter().all(|v| *v == 255));
        // Nothing is visible in the last row.
        assert!(samples.luma[128..].iter().all(|luma| *luma == 128));
    }
}
