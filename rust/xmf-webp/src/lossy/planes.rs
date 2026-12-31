//! Conversion of the pixels to the planes that VP8 encodes.
//!
//! The samples are the same ones as those of libwebp.

use wide::{i16x8, i32x4, i32x8, u8x16};
use xmf_vp8::{Image, ImagePlane};

use crate::error::EncodeError;
use crate::memory;
use crate::pixels::{Input, PIXEL_LEN};

/// Size of the areas whose transparent pixels are replaced together.
const AREA: usize = 8;

/// Number of fractional bits of the factors below.
const PRECISION: u32 = 16;

/// The light of each value of a component. This is `(value / 255) ^ 0.8`, from 0 to 4095.
#[rustfmt::skip]
const LIGHT: [u16; 256] = [
    0, 49, 85, 117, 147, 176, 204, 231, 257, 282, 307, 331, 355, 379, 402, 425,
    447, 469, 491, 513, 534, 556, 577, 598, 618, 639, 659, 679, 699, 719, 739, 759,
    778, 798, 817, 836, 855, 874, 893, 912, 930, 949, 967, 986, 1004, 1022, 1040, 1059,
    1077, 1094, 1112, 1130, 1148, 1165, 1183, 1200, 1218, 1235, 1252, 1270, 1287, 1304, 1321, 1338,
    1355, 1372, 1389, 1406, 1422, 1439, 1456, 1472, 1489, 1505, 1522, 1538, 1555, 1571, 1587, 1604,
    1620, 1636, 1652, 1668, 1684, 1700, 1716, 1732, 1748, 1764, 1780, 1796, 1812, 1827, 1843, 1859,
    1874, 1890, 1905, 1921, 1937, 1952, 1967, 1983, 1998, 2014, 2029, 2044, 2059, 2075, 2090, 2105,
    2120, 2135, 2151, 2166, 2181, 2196, 2211, 2226, 2241, 2256, 2270, 2285, 2300, 2315, 2330, 2345,
    2359, 2374, 2389, 2403, 2418, 2433, 2447, 2462, 2477, 2491, 2506, 2520, 2535, 2549, 2564, 2578,
    2592, 2607, 2621, 2636, 2650, 2664, 2679, 2693, 2707, 2721, 2736, 2750, 2764, 2778, 2792, 2806,
    2820, 2835, 2849, 2863, 2877, 2891, 2905, 2919, 2933, 2947, 2961, 2975, 2988, 3002, 3016, 3030,
    3044, 3058, 3072, 3085, 3099, 3113, 3127, 3140, 3154, 3168, 3182, 3195, 3209, 3222, 3236, 3250,
    3263, 3277, 3291, 3304, 3318, 3331, 3345, 3358, 3372, 3385, 3399, 3412, 3426, 3439, 3452, 3466,
    3479, 3493, 3506, 3519, 3533, 3546, 3559, 3573, 3586, 3599, 3612, 3626, 3639, 3652, 3665, 3678,
    3692, 3705, 3718, 3731, 3744, 3757, 3771, 3784, 3797, 3810, 3823, 3836, 3849, 3862, 3875, 3888,
    3901, 3914, 3927, 3940, 3953, 3966, 3979, 3992, 4005, 4018, 4031, 4044, 4056, 4069, 4082, 4095,
];

/// Logarithm of the distance between the entries of [`VALUES`].
const LIGHT_STEP_BITS: u32 = 7;

/// The value of a component for each 128th light: the inverse of [`LIGHT`].
#[rustfmt::skip]
const VALUES: [u32; 33] = [
    0, 3, 8, 13, 19, 25, 31, 38, 45, 52, 60, 67, 75, 83, 91, 99,
    107, 116, 124, 133, 142, 151, 160, 169, 178, 187, 197, 206, 216, 226, 235, 245,
    255,
];

/// Samples of a picture in YCbCr 4:2:0, with its transparency.
pub(super) struct Planes {
    width: usize,
    height: usize,
    luma: Vec<u8>,
    chroma: [Vec<u8>; 2],
    /// `None` if the picture is opaque.
    alpha: Option<Vec<u8>>,
}

impl Planes {
    pub(super) fn new(input: &Input<'_>) -> Result<Self, EncodeError> {
        let (width, height) = (input.width(), input.height());
        let chroma_len = width.div_ceil(2) * height.div_ceil(2);
        let mut planes = Self {
            width,
            height,
            luma: memory::with_room(width * height)?,
            chroma: [memory::with_room(chroma_len)?, memory::with_room(chroma_len)?],
            alpha: None,
        };
        for y in (0..height).step_by(2) {
            let upper = input.row(y);
            planes.luma.extend(upper.chunks_exact(PIXEL_LEN).map(|_| 0));
            let start = planes.luma.len() - width;
            luma_row(upper, &mut planes.luma[start..]);
            // The last row counts twice if the height is odd.
            let lower = if y + 1 < height { input.row(y + 1) } else { upper };
            if y + 1 < height {
                planes.luma.extend(lower.chunks_exact(PIXEL_LEN).map(|_| 0));
                luma_row(lower, &mut planes.luma[start + width..]);
            }
            chroma_row(upper, lower, &mut planes.chroma);
        }
        if (0..height).any(|y| !is_opaque(input.row(y))) {
            let mut alpha = memory::with_room(width * height)?;
            for y in 0..height {
                alpha.extend(input.row(y).chunks_exact(PIXEL_LEN).map(|pixel| pixel[3]));
            }
            planes.simplify_transparent_areas(&alpha);
            planes.alpha = Some(alpha);
        }
        Ok(planes)
    }

    pub(super) fn alpha(&self) -> Option<&[u8]> {
        self.alpha.as_deref()
    }

    pub(super) fn image(&self) -> Result<Image<'_>, EncodeError> {
        let plane = |data, stride| ImagePlane { data, stride };
        let [u, v] = &self.chroma;
        let chroma_width = self.width.div_ceil(2);
        let planes = [
            plane(&self.luma, self.width),
            plane(u, chroma_width),
            plane(v, chroma_width),
        ];
        Ok(Image::new(self.width as u32, self.height as u32, planes)?)
    }

    /// Changes the pixels that cannot be seen, so that they take less space.
    fn simplify_transparent_areas(&mut self, alpha: &[u8]) {
        let (width, height) = (self.width, self.height);
        for y in (0..height).step_by(AREA) {
            // Color of the first of the transparent areas that touch each other.
            let mut color = None;
            for x in (0..width).step_by(AREA) {
                let (area_width, area_height) = (AREA.min(width - x), AREA.min(height - y));
                let rows = (y..y + area_height).map(|y| y * width + x);
                let is_transparent = self.simplify_luma(alpha, rows.clone(), area_width);
                if area_width < AREA || area_height < AREA {
                    continue;
                }
                if !is_transparent {
                    color = None;
                    continue;
                }
                let chroma_width = width.div_ceil(2);
                let chroma_start = y / 2 * chroma_width + x / 2;
                let [u, v] = &mut self.chroma;
                let (luma, chroma) =
                    *color.get_or_insert((self.luma[y * width + x], [u[chroma_start], v[chroma_start]]));
                for start in rows {
                    self.luma[start..start + AREA].fill(luma);
                }
                for (plane, value) in [u, v].into_iter().zip(chroma) {
                    for row in plane[chroma_start..].chunks_mut(chroma_width).take(AREA / 2) {
                        row[..AREA / 2].fill(value);
                    }
                }
            }
        }
    }

    /// Gives to the transparent pixels of an area the mean luma of the other ones. Returns whether there are no others.
    ///
    /// `rows` has the positions of the rows of the area.
    fn simplify_luma(&mut self, alpha: &[u8], rows: impl Iterator<Item = usize> + Clone, width: usize) -> bool {
        let (mut sum, mut count, mut transparent_count) = (0, 0, 0);
        for start in rows.clone() {
            for (&luma, &alpha) in self.luma[start..start + width].iter().zip(&alpha[start..]) {
                if alpha == 0 {
                    transparent_count += 1;
                } else {
                    sum += u32::from(luma);
                    count += 1;
                }
            }
        }
        if count > 0 && transparent_count > 0 {
            let mean = (sum / count) as u8;
            for start in rows {
                for (luma, &alpha) in self.luma[start..start + width].iter_mut().zip(&alpha[start..]) {
                    if alpha == 0 {
                        *luma = mean;
                    }
                }
            }
        }
        count == 0
    }
}

fn is_opaque(row: &[u8]) -> bool {
    // Without an exit in the middle, compilers use vectors.
    row.chunks(64 * PIXEL_LEN)
        .all(|pixels| pixels.chunks_exact(PIXEL_LEN).fold(255, |all, pixel| all & pixel[3]) == 255)
}

fn luma_row(pixels: &[u8], luma: &mut [u8]) {
    let mut chunks = pixels.chunks_exact(16 * PIXEL_LEN);
    let mut luma_chunks = luma.chunks_exact_mut(16);
    for (pixels, luma) in (&mut chunks).zip(&mut luma_chunks) {
        let mut bytes = [0; 64];
        bytes.copy_from_slice(pixels);
        let [a, b, c, d]: [i16x8; 4] = bytemuck::cast(bytes);
        let low = i16x8::from_i32x8_saturate(bytemuck::cast([luma_of_4(a), luma_of_4(b)]));
        let high = i16x8::from_i32x8_saturate(bytemuck::cast::<_, i32x8>([luma_of_4(c), luma_of_4(d)]));
        luma.copy_from_slice(&u8x16::narrow_i16x8(low, high).to_array());
    }
    let pixels = chunks.remainder().chunks_exact(PIXEL_LEN);
    for (pixel, luma) in pixels.zip(luma_chunks.into_remainder()) {
        let [b, g, r] = [pixel[0], pixel[1], pixel[2]].map(u32::from);
        *luma = ((16839 * r + 33059 * g + 6420 * b + (16 << PRECISION) + (1 << (PRECISION - 1))) >> PRECISION) as u8;
    }
}

/// Luma of four pixels.
#[inline(always)]
fn luma_of_4(pixels: i16x8) -> i32x4 {
    const ROUNDING: i32 = (16 << PRECISION) + (1 << (PRECISION - 1));
    // The factor of green does not fit in 16 bits, so it is in two parts.
    const BLUE_RED: i32 = 16839 << 16 | 6420;
    const GREEN: i32 = 16384 << 16 | (33059 - 16384);

    let factors = |pair: i32| -> i16x8 { bytemuck::cast(i32x4::splat(pair)) };
    let pixels: i32x4 = bytemuck::cast(pixels);
    let blue_red: i16x8 = bytemuck::cast(pixels & i32x4::splat(0x00ff_00ff));
    let green = pixels & i32x4::splat(0xff00);
    let green: i16x8 = bytemuck::cast((green >> 8) | (green << 8));
    let sum = blue_red.dot(factors(BLUE_RED)) + green.dot(factors(GREEN)) + i32x4::splat(ROUNDING);
    sum >> PRECISION as i32
}

/// Adds a row of chroma, from two rows of pixels.
fn chroma_row(upper: &[u8], lower: &[u8], [u, v]: &mut [Vec<u8>; 2]) {
    let pixel = |bytes: &[u8]| u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    // The last pixels with the same color often have the same color as the next ones.
    let mut last = None;
    let areas = upper.chunks(2 * PIXEL_LEN).zip(lower.chunks(2 * PIXEL_LEN));
    u.extend(areas.clone().map(|_| 0));
    v.extend(areas.clone().map(|_| 0));
    let start = u.len() - areas.len();
    for (((upper, lower), u), v) in areas.zip(&mut u[start..]).zip(&mut v[start..]) {
        // The last column counts twice if the width is odd.
        let right = upper.len() - PIXEL_LEN;
        let area = [
            pixel(upper),
            pixel(&upper[right..]),
            pixel(lower),
            pixel(&lower[right..]),
        ];
        [*u, *v] = match last {
            Some((last_area, chroma)) if last_area == area => chroma,
            _ => {
                let chroma = chroma_of(area);
                last = Some((area, chroma));
                chroma
            }
        };
    }
}

/// Chroma of an area of four pixels.
fn chroma_of(area: [u32; 4]) -> [u8; 2] {
    let alphas = area.map(|pixel| pixel >> 24);
    let alpha: u32 = alphas.iter().sum();
    let mean = |shift: u32| {
        let lights = area.map(|pixel| u32::from(LIGHT[(pixel >> shift & 0xff) as usize]));
        let light = if alpha == 4 * 255 || alpha == 0 {
            lights.iter().sum()
        } else {
            // The visible pixels count more.
            let sum: u32 = lights.iter().zip(alphas).map(|(light, alpha)| light * alpha).sum();
            (sum * ((1 << 19) / alpha)) >> 17
        };
        value_of(light)
    };
    let [b, g, r] = [mean(0), mean(8), mean(16)];
    // The components are four times as large as those of a pixel.
    let chroma = |sum: i32| {
        const SHIFT: u32 = PRECISION + 2;
        ((sum + (128 << SHIFT) + (1 << (SHIFT - 1))) >> SHIFT).clamp(0, 255) as u8
    };
    [
        chroma(-9719 * r - 19081 * g + 28800 * b),
        chroma(28800 * r - 24116 * g - 4684 * b),
    ]
}

/// Returns four times the value of a component whose light is a fourth of `light`.
fn value_of(light: u32) -> i32 {
    // The light has two more fractional bits than in the table.
    let step = 4 << LIGHT_STEP_BITS;
    let (index, rest) = ((light / step) as usize, light % step);
    let value = VALUES[index + 1] * rest + VALUES[index] * (step - rest);
    ((value + (1 << (LIGHT_STEP_BITS - 1))) >> LIGHT_STEP_BITS) as i32
}

#[cfg(test)]
mod tests {
    use md5::Digest as _;

    use super::*;

    #[test]
    fn tables_have_the_right_values() {
        for (value, light) in (0..).zip(LIGHT) {
            assert_eq!(light, ((f64::from(value) / 255.0).powf(0.8) * 4095.0 + 0.5) as u16);
        }
        for (i, value) in (0..).zip(VALUES) {
            let light = f64::from(i << LIGHT_STEP_BITS) / 4095.0;
            assert_eq!(value, (light.powf(1.0 / 0.8) * 255.0 + 0.5) as u32);
        }
    }

    #[test]
    fn samples_are_those_of_libwebp() {
        let (width, height) = (77, 45);
        let mut state = 7u32;
        let mut pixels = Vec::new();
        for y in 0..height {
            for x in 0..width {
                // Plain areas, noise, and areas with a different transparency.
                if x % 11 > 7 || y % 9 > 6 {
                    state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                }
                let alpha = match (x / 20, y / 20) {
                    (0, _) => 255,
                    (1, 0) => 0,
                    (1, _) => state >> 31,
                    _ => state >> 24,
                };
                pixels.extend((state >> 8 & 0x00ff_ffff | alpha << 24).to_le_bytes());
            }
        }
        let hashes = [&pixels, &opaque(&pixels)].map(|pixels| {
            let input = Input::new(pixels, width as usize * PIXEL_LEN, width, height).expect("the picture is valid");
            let planes = Planes::new(&input).expect("there is enough memory");
            let samples = [&planes.luma[..], &planes.chroma[0], &planes.chroma[1]].concat();
            format!("{:x}", md5::Md5::digest(samples))
        });
        assert_eq!(
            hashes,
            ["e7f95e17800a8adf1a01a4793b25b9b1", "b9babb233a4ae0a5da6bddd1895b71cf"]
        );
    }

    fn opaque(pixels: &[u8]) -> Vec<u8> {
        let pixels = pixels.chunks_exact(PIXEL_LEN);
        pixels.flat_map(|pixel| [pixel[0], pixel[1], pixel[2], 255]).collect()
    }

    #[test]
    fn both_ways_to_compute_luma_agree() {
        // The rows that are shorter than 16 pixels do not use vectors.
        let mut state = 1u32;
        let pixels: Vec<u8> = (0..4096 * PIXEL_LEN)
            .map(|i| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                if i < 64 {
                    255
                } else {
                    (state >> 24) as u8
                }
            })
            .collect();
        let (mut luma, mut expected) = (vec![0; 4096], vec![0; 4096]);
        luma_row(&pixels, &mut luma);
        for (pixels, luma) in pixels.chunks(15 * PIXEL_LEN).zip(expected.chunks_mut(15)) {
            luma_row(pixels, luma);
        }
        assert_eq!(luma, expected);
        assert_eq!(luma[0], 235);
    }
}
