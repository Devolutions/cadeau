//! Film grain: section 7.18.3 of the specification. It only changes the frames that are shown.

use crate::header::{Colour, FilmGrain, GrainPlane};
use crate::picture::Plane;
use crate::sample::Sample;
use crate::tables::gaussian::GAUSSIAN;

/// Size of the noise of luma. The chroma planes have about half with subsampling.
const GRAIN_WIDTH: usize = 82;
const GRAIN_HEIGHT: usize = 73;
/// Luma rows and columns of a block of noise. It has 2 more, which overlap with the next one.
const BLOCK: usize = 32;
const OVERLAP: usize = 2;
/// `MC_IDENTITY`: the planes are not luma and chroma, but colours.
const IDENTITY_MATRIX: u8 = 0;

/// `RandomRegister`
struct Random(u16);

impl Random {
    fn next(&mut self, bits: u32) -> usize {
        let r = self.0;
        let bit = (r ^ r >> 1 ^ r >> 3 ^ r >> 12) & 1;
        self.0 = r >> 1 | bit << 15;
        usize::from(self.0 >> (16 - bits))
    }
}

/// Noise that the blocks take their part from.
struct Grain {
    values: Vec<i32>,
    width: usize,
    height: usize,
}

/// Adds noise to a frame that has its visible size.
pub fn add<S: Sample>(planes: &mut [Plane<S>; 3], grain: &FilmGrain, colour: &Colour) {
    let bit_depth = colour.bit_depth;
    let chroma_shifts = (usize::from(colour.subsampling_x), usize::from(colour.subsampling_y));
    let shifts = [(0, 0), chroma_shifts, chroma_shifts];
    let has_noise = |plane: usize| {
        let scales_from_luma = plane > 0 && grain.scales_chroma_from_luma;
        !grain.planes[plane].points.is_empty() || scales_from_luma
    };

    let luma_grain = Grain::new(grain, 0, (0, 0), has_noise(0), None, bit_depth);
    let (luma, chroma) = planes.split_at_mut(1);
    // The noise of chroma depends on the luma samples from before the noise.
    for (index, plane) in chroma.iter_mut().enumerate().take(colour.plane_count() - 1) {
        let index = index + 1;
        if has_noise(index) {
            let other = has_noise(0).then_some(&luma_grain);
            let noise = Grain::new(grain, index, shifts[index], true, other, bit_depth);
            add_plane(plane, Some(&luma[0]), grain, index, &noise, shifts[index], colour);
        }
    }
    if has_noise(0) {
        add_plane(&mut luma[0], None, grain, 0, &luma_grain, (0, 0), colour);
    }
}

impl Grain {
    /// Generate grain process, for a plane.
    fn new(
        params: &FilmGrain,
        plane: usize,
        (x_shift, y_shift): (usize, usize),
        has_noise: bool,
        luma: Option<&Self>,
        bit_depth: u8,
    ) -> Self {
        /// Rows and columns without filter, at the start and on the right.
        const BORDER: usize = 3;
        /// What changes the seed for each plane.
        const SEEDS: [u16; 3] = [0, 0xB524, 0x49D8];

        let width = if x_shift == 1 { 44 } else { GRAIN_WIDTH };
        let height = if y_shift == 1 { 38 } else { GRAIN_HEIGHT };
        let mut random = Random(params.seed ^ SEEDS[plane]);
        let shift = 12 - bit_depth + params.grain_shift;
        let mut values = vec![0; width * height];
        if has_noise {
            for value in &mut values {
                let noise = i32::from(GAUSSIAN[random.next(11)]);
                *value = (noise + (1 << shift >> 1)) >> shift;
            }
        }

        let lag = usize::from(params.lag);
        let coefficients = &params.planes[plane].coefficients;
        let shift = params.coefficient_shift;
        let half = 128 << (bit_depth - 8);
        for y in BORDER..if has_noise { height } else { 0 } {
            for x in BORDER..width - BORDER {
                let mut coefficients = coefficients.iter().map(|coefficient| i32::from(*coefficient));
                let mut sum = 0;
                for row in y - lag..=y {
                    let end = if row == y { x } else { x + lag + 1 };
                    let line = &values[row * width + x - lag..row * width + end];
                    sum += line
                        .iter()
                        .zip(&mut coefficients)
                        .map(|(value, tap)| value * tap)
                        .sum::<i32>();
                }
                if let (Some(luma), Some(coefficient)) = (luma, coefficients.next()) {
                    let (luma_x, luma_y) = (((x - BORDER) << x_shift) + BORDER, ((y - BORDER) << y_shift) + BORDER);
                    let rows = luma.values.chunks_exact(luma.width).skip(luma_y).take(1 + y_shift);
                    let total: i32 = rows.flat_map(|row| &row[luma_x..=luma_x + x_shift]).sum();
                    let bits = x_shift + y_shift;
                    sum += ((total + (1 << bits >> 1)) >> bits) * coefficient;
                }
                let value = &mut values[y * width + x];
                *value = (*value + ((sum + (1 << shift >> 1)) >> shift)).clamp(-half, half - 1);
            }
        }
        Self { values, width, height }
    }
}

/// Strength of the noise for each value of the samples: `ScalingLut`, with one more value at the end.
fn scaling_table(points: &[(u8, u8)]) -> [u8; 257] {
    let mut table = [0; 257];
    let (Some(first), Some(last)) = (points.first(), points.last()) else {
        return table;
    };
    table[..usize::from(first.0)].fill(first.1);
    for pair in points.windows(2) {
        let [(start_x, start_y), (end_x, end_y)] = [pair[0], pair[1]].map(|(x, y)| (i32::from(x), i32::from(y)));
        let width = end_x - start_x;
        let delta = (end_y - start_y) * ((65536 + (width >> 1)) / width.max(1));
        for x in 0..width {
            table[(start_x + x) as usize] = (start_y + ((x * delta + 32768) >> 16)) as u8;
        }
    }
    table[usize::from(last.0)..].fill(last.1);
    table
}

/// Mixes the noise of two blocks that overlap, at a distance of the start of the second one.
fn mix(old: i32, new: i32, distance: usize, is_subsampled: bool, half: i32) -> i32 {
    let (old_weight, new_weight) = match (is_subsampled, distance) {
        (true, _) => (23, 22),
        (false, 0) => (27, 17),
        (false, _) => (17, 27),
    };
    ((old * old_weight + new * new_weight + 16) >> 5).clamp(-half, half - 1)
}

/// Add noise synthesis process, for a plane.
fn add_plane<S: Sample>(
    plane: &mut Plane<S>,
    luma: Option<&Plane<S>>,
    grain: &FilmGrain,
    plane_index: usize,
    noise: &Grain,
    (x_shift, y_shift): (usize, usize),
    colour: &Colour,
) {
    let bit_depth = colour.bit_depth;
    let depth_shift = bit_depth - 8;
    let half = 128 << depth_shift;
    let params: &GrainPlane = &grain.planes[plane_index];
    let is_scaled_by_luma = plane_index > 0 && grain.scales_chroma_from_luma;
    let table = scaling_table(if is_scaled_by_luma {
        &grain.planes[0].points
    } else {
        &params.points
    });
    let strength = |value: i32| {
        let index = (value >> depth_shift) as usize;
        let start = i32::from(table[index]);
        if depth_shift == 0 || index == 255 {
            return start;
        }
        let rest = value - ((index as i32) << depth_shift);
        start + (((i32::from(table[index + 1]) - start) * rest + (1 << depth_shift >> 1)) >> depth_shift)
    };
    let (least, most) = if grain.clips_to_studio_range {
        let most = if plane_index == 0 || colour.matrix == IDENTITY_MATRIX {
            235
        } else {
            240
        };
        (16 << depth_shift, most << depth_shift)
    } else {
        (0, (256 << depth_shift) - 1)
    };

    let (block_width, block_height) = (BLOCK >> x_shift, BLOCK >> y_shift);
    let (overlap_x, overlap_y) = (OVERLAP >> x_shift, OVERLAP >> y_shift);
    let (width, height) = (plane.width, plane.height);
    // Noise of a row of blocks, with the rows that overlap with the next blocks.
    let stripe_height = block_height + overlap_y;
    let mut stripe = vec![0i32; width * stripe_height];
    let mut previous = stripe.clone();
    for (number, lines) in plane.samples.chunks_mut(plane.stride * block_height).enumerate() {
        let first_row = number * block_height;
        if first_row >= height {
            break;
        }
        std::mem::swap(&mut stripe, &mut previous);
        let seed = ((number * 37 + 178) & 255) << 8 | ((number * 173 + 105) & 255);
        let mut random = Random(grain.seed ^ seed as u16);
        for start in (0..width).step_by(block_width) {
            let offsets = random.next(8);
            let offset = |value: usize, shift: usize| if shift == 1 { 6 + value } else { 9 + 2 * value };
            let (offset_x, offset_y) = (offset(offsets >> 4, x_shift), offset(offsets & 15, y_shift));
            let count = (block_width + overlap_x).min(width - start);
            for (row, line) in stripe.chunks_exact_mut(width).enumerate() {
                let line = &mut line[start..start + count];
                debug_assert!(offset_y + row < noise.height);
                let values = &noise.values[(offset_y + row) * noise.width + offset_x..][..count];
                let mixed = if grain.has_overlap && start > 0 {
                    overlap_x.min(count)
                } else {
                    0
                };
                for (distance, (old, new)) in line.iter_mut().zip(values).enumerate() {
                    *old = if distance < mixed {
                        mix(*old, *new, distance, x_shift == 1, half)
                    } else {
                        *new
                    };
                }
            }
        }

        for (row, line) in lines.chunks_mut(plane.stride).enumerate().take(height - first_row) {
            let is_mixed = grain.has_overlap && number > 0 && row < overlap_y;
            let luma = luma.map(|luma| luma.row((first_row + row) << y_shift));
            for (column, sample) in line[..width].iter_mut().enumerate() {
                let mut noise = stripe[row * width + column];
                if is_mixed {
                    let old = previous[(row + block_height) * width + column];
                    noise = mix(old, noise, row, y_shift == 1, half);
                }
                let original = (*sample).into();
                let base = match luma {
                    None => original,
                    Some(luma) => {
                        let first: i32 = luma[column << x_shift].into();
                        let average = if x_shift == 1 {
                            let next: i32 = luma[((column << 1) + 1).min(luma.len() - 1)].into();
                            (first + next + 1) >> 1
                        } else {
                            first
                        };
                        if is_scaled_by_luma {
                            average
                        } else {
                            let sum = average * (i32::from(params.luma_multiplier) - 128)
                                + original * (i32::from(params.multiplier) - 128);
                            let offset = (i32::from(params.offset) - 256) << depth_shift;
                            S::clip((sum >> 6) + offset, bit_depth).into()
                        }
                    }
                };
                let noise = (strength(base) * noise + (1 << grain.scaling_shift >> 1)) >> grain.scaling_shift;
                *sample = S::clip((original + noise).clamp(least, most), bit_depth);
            }
        }
    }
}
