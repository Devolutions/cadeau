//! Film grain: section 7.18.3 of the specification. It only changes the frames that are shown.

use crate::header::{Colour, FilmGrain, GrainPlane};
use crate::memory::{filled, OutOfMemory};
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
    values: Vec<i16>,
    width: usize,
    height: usize,
}

/// Adds noise to a frame that has its visible size.
pub fn add<S: Sample>(planes: &mut [Plane<S>; 3], grain: &FilmGrain, colour: &Colour) -> Result<(), OutOfMemory> {
    let bit_depth = colour.bit_depth;
    let chroma_shifts = (usize::from(colour.subsampling_x), usize::from(colour.subsampling_y));
    let shifts = [(0, 0), chroma_shifts, chroma_shifts];
    let has_noise = |plane: usize| {
        let scales_from_luma = plane > 0 && grain.scales_chroma_from_luma;
        !grain.planes[plane].points.is_empty() || scales_from_luma
    };

    let luma_grain = Grain::new(grain, 0, (0, 0), has_noise(0), None, bit_depth)?;
    let (luma, chroma) = planes.split_at_mut(1);
    // The noise of chroma depends on the luma samples from before the noise.
    for (index, plane) in chroma.iter_mut().enumerate().take(colour.plane_count() - 1) {
        let index = index + 1;
        if has_noise(index) {
            let other = has_noise(0).then_some(&luma_grain);
            let noise = Grain::new(grain, index, shifts[index], true, other, bit_depth)?;
            add_plane(plane, Some(&luma[0]), grain, index, &noise, shifts[index], colour)?;
        }
    }
    if has_noise(0) {
        add_plane(&mut luma[0], None, grain, 0, &luma_grain, (0, 0), colour)?;
    }
    Ok(())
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
    ) -> Result<Self, OutOfMemory> {
        /// Rows and columns without filter, at the start and on the right.
        const BORDER: usize = 3;
        /// What changes the seed for each plane.
        const SEEDS: [u16; 3] = [0, 0xB524, 0x49D8];

        let width = if x_shift == 1 { 44 } else { GRAIN_WIDTH };
        let height = if y_shift == 1 { 38 } else { GRAIN_HEIGHT };
        let mut random = Random(params.seed ^ SEEDS[plane]);
        let shift = 12 - bit_depth + params.grain_shift;
        let mut values = filled(0i16, width * height)?;
        if !has_noise {
            return Ok(Self { values, width, height });
        }
        for value in &mut values {
            let noise = i32::from(GAUSSIAN[random.next(11)]);
            *value = ((noise + (1 << shift >> 1)) >> shift) as i16;
        }

        let lag = usize::from(params.lag);
        // The taps for the rows above, then those for the samples before in the same row, then the one for luma.
        let coefficients = &params.planes[plane].coefficients;
        let (above_taps, taps) = coefficients.split_at(lag * (2 * lag + 1));
        let (before_taps, luma_tap) = taps.split_at(lag);
        let shift = params.coefficient_shift;
        let half = 128 << (bit_depth - 8);
        let mut sums = vec![0i32; width - 2 * BORDER];
        for y in BORDER..height {
            // What does not depend on this row is done for all of it at once.
            sums.fill(1 << shift >> 1);
            let (above, row) = values.split_at_mut(y * width);
            for (index, tap) in above_taps.iter().enumerate() {
                let (row, column) = (y - lag + index / (2 * lag + 1), BORDER - lag + index % (2 * lag + 1));
                for (sum, value) in sums.iter_mut().zip(&above[row * width + column..]) {
                    *sum += i32::from(*value) * i32::from(*tap);
                }
            }
            if let (Some(luma), Some(tap)) = (luma, luma_tap.first()) {
                let first_row = ((y - BORDER) << y_shift) + BORDER;
                let rows = [first_row, first_row + y_shift].map(|row| &luma.values[row * luma.width + BORDER..]);
                for (x, sum) in sums.iter_mut().enumerate() {
                    // Without subsampling, this is the same value four or two times.
                    let x = x << x_shift;
                    let total: i32 = rows
                        .iter()
                        .map(|row| i32::from(row[x]) + i32::from(row[x + x_shift]))
                        .sum();
                    *sum += ((total + 2) >> 2) * i32::from(*tap);
                }
            }
            for (x, sum) in (BORDER..).zip(&sums) {
                let before = row[x - lag..x].iter().zip(before_taps);
                let sum = before.fold(*sum, |sum, (value, tap)| sum + i32::from(*value) * i32::from(*tap));
                row[x] = (i32::from(row[x]) + (sum >> shift)).clamp(-half, half - 1) as i16;
            }
        }
        Ok(Self { values, width, height })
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

/// The same for all values of the samples, with those between two points when there are more than 8 bits.
fn strength_table(points: &[(u8, u8)], bit_depth: u8) -> Vec<u8> {
    let table = scaling_table(points);
    let shift = bit_depth - 8;
    let strength = |value: i32| {
        let index = (value >> shift) as usize;
        let start = i32::from(table[index]);
        // The value after the last one is not used.
        if shift == 0 || index == 255 {
            return start as u8;
        }
        let rest = value - ((index as i32) << shift);
        (start + (((i32::from(table[index + 1]) - start) * rest + (1 << shift >> 1)) >> shift)) as u8
    };
    (0..256 << shift).map(strength).collect()
}

/// Mixes the noise of two blocks that overlap, at a distance of the start of the second one.
fn mix(old: &[i16], new: &mut [i16], distance: usize, is_subsampled: bool, half: i32) {
    let (old_weight, new_weight) = match (is_subsampled, distance) {
        (true, _) => (23, 22),
        (false, 0) => (27, 17),
        (false, _) => (17, 27),
    };
    for (new, old) in new.iter_mut().zip(old) {
        let sum = i32::from(*old) * old_weight + i32::from(*new) * new_weight;
        *new = ((sum + 16) >> 5).clamp(-half, half - 1) as i16;
    }
}

/// How a plane of chroma finds the strength of its noise.
struct ChromaBase<'a> {
    params: &'a GrainPlane,
    is_scaled_by_luma: bool,
    x_shift: usize,
    bit_depth: u8,
}

impl ChromaBase<'_> {
    /// Writes the values that give the strengths, for a line of a plane. `bases` can be longer than it.
    fn fill<S: Sample>(&self, line: &[S], luma: &[S], bases: &mut [u16]) {
        if self.x_shift == 1 {
            // The last column can be alone.
            let last = luma.last().map_or(0, |last| (*last).into() as u16);
            for (base, pair) in bases.iter_mut().zip(luma.chunks(2)) {
                let next = pair.get(1).map_or(last, |next| (*next).into() as u16);
                *base = (pair[0].into() as u16 + next + 1) >> 1;
            }
        } else {
            for (base, sample) in bases.iter_mut().zip(luma) {
                *base = (*sample).into() as u16;
            }
        }
        if self.is_scaled_by_luma {
            return;
        }
        let params = self.params;
        let luma_multiplier = i32::from(params.luma_multiplier) - 128;
        let multiplier = i32::from(params.multiplier) - 128;
        let offset = (i32::from(params.offset) - 256) << (self.bit_depth - 8);
        let most = (1 << self.bit_depth) - 1;
        for (base, sample) in bases.iter_mut().zip(line) {
            let sum = i32::from(*base) * luma_multiplier + (*sample).into() * multiplier;
            *base = ((sum >> 6) + offset).clamp(0, most) as u16;
        }
    }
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
) -> Result<(), OutOfMemory> {
    let bit_depth = colour.bit_depth;
    let depth_shift = bit_depth - 8;
    let half = 128 << depth_shift;
    let params: &GrainPlane = &grain.planes[plane_index];
    let base = ChromaBase {
        params,
        is_scaled_by_luma: plane_index > 0 && grain.scales_chroma_from_luma,
        x_shift,
        bit_depth,
    };
    let points = if base.is_scaled_by_luma {
        &grain.planes[0].points
    } else {
        &params.points
    };
    let strengths = strength_table(points, bit_depth);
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
    let mut stripe = filled(0i16, width * stripe_height)?;
    let mut previous = filled(0i16, width * stripe_height)?;
    let mut bases = filled(0u16, width)?;
    let mut scales = filled(0i16, width)?;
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
            let mixed = if grain.has_overlap && start > 0 {
                overlap_x.min(count)
            } else {
                0
            };
            for (row, line) in stripe.chunks_exact_mut(width).enumerate() {
                let line = &mut line[start..start + count];
                debug_assert!(offset_y + row < noise.height);
                let values = &noise.values[(offset_y + row) * noise.width + offset_x..][..count];
                let old = [line[0], line[mixed.max(1) - 1]];
                line.copy_from_slice(values);
                for (distance, old) in old.iter().enumerate().take(mixed) {
                    mix(&[*old], &mut line[distance..=distance], distance, x_shift == 1, half);
                }
            }
        }

        for (row, line) in lines.chunks_mut(plane.stride).enumerate().take(height - first_row) {
            let line = &mut line[..width];
            let noise = &mut stripe[row * width..][..width];
            if grain.has_overlap && number > 0 && row < overlap_y {
                let old = &previous[(row + block_height) * width..][..width];
                mix(old, noise, row, y_shift == 1, half);
            }
            if let Some(luma) = luma {
                base.fill(line, luma.row((first_row + row) << y_shift), &mut bases);
            } else {
                for (base, sample) in bases.iter_mut().zip(&*line) {
                    *base = (*sample).into() as u16;
                }
            }
            for (scale, base) in scales.iter_mut().zip(&bases) {
                *scale = i16::from(strengths[usize::from(*base)]);
            }
            let round = 1 << grain.scaling_shift >> 1;
            for ((sample, scale), noise) in line.iter_mut().zip(&scales).zip(&*noise) {
                let noise = (i32::from(*scale) * i32::from(*noise) + round) >> grain.scaling_shift;
                *sample = S::clip(((*sample).into() + noise).clamp(least, most), bit_depth);
            }
        }
    }
    Ok(())
}
