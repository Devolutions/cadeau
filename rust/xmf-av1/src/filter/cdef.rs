//! The directional filter that removes ringing ("CDEF"): section 7.15 of the specification.
//!
//! It works in place. The frame is cut in bands of 64 rows of luma samples, which are independent since the rows
//! around them are copied first.

use super::grids::{BlockGrids, NO_CDEF};
use crate::block::FrameInfo;
use crate::header::CdefParams;
use crate::picture::Plane;
use crate::sample::Sample;
use crate::threads::run_jobs;

/// Rows of luma samples in a band.
const BAND: usize = 64;
/// Rows that the filter reads above and below a block, and samples on each side.
const MARGIN: usize = 2;
/// Samples that are kept on each side of the rows.
const PADDING: usize = 8;
/// Value for samples outside of the frame. The filter ignores it.
const MISSING: i16 = i16::MIN;

/// `Cdef_Directions`: row and column of two samples in each direction.
const DIRECTIONS: [[(isize, isize); 2]; 8] = [
    [(-1, 1), (-2, 2)],
    [(0, 1), (-1, 2)],
    [(0, 1), (0, 2)],
    [(0, 1), (1, 2)],
    [(1, 1), (2, 2)],
    [(1, 0), (2, 1)],
    [(1, 0), (2, 0)],
    [(1, 0), (2, -1)],
];

/// Some rows of a plane.
struct Band<'a, S> {
    samples: &'a mut [S],
    stride: usize,
    width: usize,
    rows: usize,
    /// Rows before and after the band, when there are some.
    above: Option<&'a [S]>,
    below: Option<&'a [S]>,
}

/// Rows of a plane from before the filter, with the ones around.
#[derive(Default)]
struct Source {
    samples: Vec<i16>,
    stride: usize,
}

/// Strengths for a plane of a block.
#[derive(Debug, Clone, Copy)]
struct Strengths {
    primary: i16,
    secondary: i16,
    damping: u32,
    direction: usize,
    /// Weights of the samples in the main direction.
    taps: [i16; 2],
}

pub fn filter<S: Sample>(
    frame: &FrameInfo<'_>,
    params: &CdefParams,
    planes: &mut [Plane<S>],
    grids: &BlockGrids,
    threads: usize,
) {
    if params
        .luma
        .iter()
        .chain(&params.chroma)
        .all(|strengths| *strengths == (0, 0))
    {
        return;
    }
    let colour = &frame.sequence.colour;
    let shifts = [0, 1, 2].map(|plane| colour.shifts(plane));
    let rows = frame.rows * 4;
    let band_count = rows.div_ceil(BAND);

    // The rows around the ends of the bands.
    let edges: Vec<Vec<S>> = planes
        .iter()
        .zip(shifts)
        .map(|(plane, (_, y))| {
            let ends = (1..band_count).map(|band| (band * BAND) >> y);
            let ranges = ends.map(|end| (end - MARGIN) * plane.stride..(end + MARGIN) * plane.stride);
            ranges.flat_map(|range| plane.samples[range].iter().copied()).collect()
        })
        .collect();

    let mut bands: Vec<Vec<Band<'_, S>>> = (0..band_count).map(|_| Vec::with_capacity(3)).collect();
    for ((plane, edges), (x, y)) in planes.iter_mut().zip(&edges).zip(shifts) {
        let stride = plane.stride;
        let edge_len = MARGIN * stride;
        let samples = &mut plane.samples[..(rows >> y) * stride];
        for (index, (samples, band)) in samples.chunks_mut((BAND >> y) * stride).zip(&mut bands).enumerate() {
            let edge = |index: usize| edges.get(index * edge_len..(index + 1) * edge_len);
            band.push(Band {
                rows: samples.len() / stride,
                samples,
                stride,
                width: (frame.columns * 4) >> x,
                above: index.checked_sub(1).and_then(|before| edge(2 * before)),
                below: edge(2 * index + 1),
            });
        }
    }
    let bands = bands.into_iter().enumerate().collect();
    run_jobs(threads, bands, |(index, mut band)| {
        filter_band(params, colour.bit_depth, index, &mut band, &shifts, grids);
    });
}

fn filter_band<S: Sample>(
    params: &CdefParams,
    bit_depth: u8,
    band_index: usize,
    planes: &mut [Band<'_, S>],
    shifts: &[(u32, u32); 3],
    grids: &BlockGrids,
) {
    let scale = bit_depth - 8;
    let first_row = band_index * (BAND / 8);
    let row_count = planes[0].rows / 8;
    let indices = grids.cdef.row(band_index);
    let mut sources = [Source::default(), Source::default(), Source::default()];
    let mut has_previous = false;
    for row in 0..row_count {
        let is_coded = grids.is_coded.row(first_row + row);
        let is_filtered = |column: usize| is_coded[column] && indices[column / 8] != NO_CDEF;
        if !(0..is_coded.len()).any(is_filtered) {
            has_previous = false;
            continue;
        }
        for ((source, plane), (_, y)) in sources.iter_mut().zip(&*planes).zip(shifts) {
            source.load(plane, (row * 8) >> y, 8 >> y, has_previous);
        }
        has_previous = true;

        for column in (0..is_coded.len()).filter(|column| is_filtered(*column)) {
            let index = usize::from(indices[column / 8]);
            let (direction, variance) = find_direction(sources[0].block(0, column * 8), sources[0].stride, scale);
            for (plane_index, plane) in planes.iter_mut().enumerate() {
                let (x, y) = shifts[plane_index];
                let (primary, secondary) = if plane_index == 0 {
                    params.luma[index]
                } else {
                    params.chroma[index]
                };
                let (mut primary, secondary) = (i32::from(primary) << scale, i32::from(secondary) << scale);
                // Only 4:2:0 and 4:4:4 are supported, which keep the directions.
                let direction = if primary == 0 { 0 } else { direction };
                if plane_index == 0 {
                    primary = match variance {
                        0 => 0,
                        _ => {
                            let strength = (variance >> 6).checked_ilog2().unwrap_or(0).min(12) as i32;
                            (primary * (4 + strength) + 8) >> 4
                        }
                    };
                }
                if (primary, secondary) == (0, 0) {
                    continue;
                }
                let strengths = Strengths {
                    primary: primary as i16,
                    secondary: secondary as i16,
                    damping: u32::from(params.damping + scale) - u32::from(plane_index > 0),
                    direction,
                    taps: if primary >> scale & 1 == 0 { [4, 2] } else { [3, 3] },
                };
                let source = &sources[plane_index];
                let out = &mut plane.samples[((row * 8) >> y) * plane.stride + ((column * 8) >> x)..];
                let height = 8 >> y;
                if x == 0 {
                    filter_block::<S, 8>(source, column * 8, height, &strengths, bit_depth, out, plane.stride);
                } else {
                    filter_block::<S, 4>(source, column * 4, height, &strengths, bit_depth, out, plane.stride);
                }
            }
        }
    }
}

impl Source {
    /// Copies some rows of a band and those around. `has_previous` tells if this has the rows just before.
    fn load<S: Sample>(&mut self, band: &Band<'_, S>, row: usize, height: usize, has_previous: bool) {
        let width = band.width;
        self.stride = width + 2 * PADDING;
        self.samples.resize(self.stride * (height + 2 * MARGIN), MISSING);
        if has_previous {
            self.samples
                .copy_within(height * self.stride..(height + MARGIN) * self.stride, 0);
        }
        let first = if has_previous { MARGIN } else { 0 };
        for (index, line) in self.samples.chunks_exact_mut(self.stride).enumerate().skip(first) {
            let line = &mut line[PADDING..PADDING + width];
            let row = (row + index).checked_sub(MARGIN);
            let source = match row {
                None => band.above.map(|above| &above[index * band.stride..]),
                Some(row) if row >= band.rows => band.below.map(|below| &below[(row - band.rows) * band.stride..]),
                Some(row) => Some(&band.samples[row * band.stride..]),
            };
            match source {
                Some(source) => {
                    for (value, sample) in line.iter_mut().zip(&source[..width]) {
                        *value = (*sample).into() as i16;
                    }
                }
                None => line.fill(MISSING),
            }
        }
    }

    /// Returns the samples from a position, without the rows above.
    #[inline(always)]
    fn block(&self, row: usize, x: usize) -> &[i16] {
        &self.samples[self.offset(row as isize, x as isize)..]
    }

    #[inline(always)]
    fn offset(&self, row: isize, x: isize) -> usize {
        ((row + MARGIN as isize) * self.stride as isize + x + PADDING as isize) as usize
    }
}

/// CDEF direction process. Returns the direction of a block of 8x8, and how clear it is.
fn find_direction(samples: &[i16], stride: usize, scale: u8) -> (usize, u32) {
    /// `Div_Table`: 840 divided by the number of samples in a line.
    const WEIGHTS: [i32; 9] = [0, 840, 420, 280, 210, 168, 140, 120, 105];

    let mut partial = [[0i32; 15]; 8];
    for (i, line) in samples.chunks(stride).take(8).enumerate() {
        for (j, sample) in line[..8].iter().enumerate() {
            let x = i32::from(*sample >> scale) - 128;
            partial[0][i + j] += x;
            partial[1][i + j / 2] += x;
            partial[2][i] += x;
            partial[3][3 + i - j / 2] += x;
            partial[4][7 + i - j] += x;
            partial[5][3 - i / 2 + j] += x;
            partial[6][j] += x;
            partial[7][i / 2 + j] += x;
        }
    }
    let square = |value: i32| value * value;
    let mut costs = [0i32; 8];
    for direction in [2, 6] {
        costs[direction] = partial[direction][..8].iter().map(|sum| square(*sum)).sum::<i32>() * WEIGHTS[8];
    }
    for direction in [0, 4] {
        let partial = &partial[direction];
        let ends = (0..7).map(|i| (square(partial[i]) + square(partial[14 - i])) * WEIGHTS[i + 1]);
        costs[direction] = ends.sum::<i32>() + square(partial[7]) * WEIGHTS[8];
    }
    for direction in [1, 3, 5, 7] {
        let partial = &partial[direction];
        let middle = partial[3..8].iter().map(|sum| square(*sum)).sum::<i32>() * WEIGHTS[8];
        let ends = (0..3).map(|j| (square(partial[j]) + square(partial[10 - j])) * WEIGHTS[2 * j + 2]);
        costs[direction] = middle + ends.sum::<i32>();
    }
    let mut best = 0;
    for direction in 1..8 {
        if costs[direction] > costs[best] {
            best = direction;
        }
    }
    (best, ((costs[best] - costs[(best + 4) & 7]) >> 10) as u32)
}

/// CDEF filter process, for a block with `W` columns.
fn filter_block<S: Sample, const W: usize>(
    source: &Source,
    x: usize,
    height: usize,
    strengths: &Strengths,
    bit_depth: u8,
    out: &mut [S],
    stride: usize,
) {
    /// Weights in the directions at 45 degrees of the main one.
    const SECONDARY_TAPS: [i16; 2] = [2, 1];

    let shift = |strength: i16| strengths.damping.saturating_sub(strength.checked_ilog2().unwrap_or(0));
    let shifts = (shift(strengths.primary), shift(strengths.secondary));
    for (row, out) in out.chunks_mut(stride).take(height).enumerate() {
        let line = |(row_offset, column_offset): (isize, isize)| -> &[i16; W] {
            let start = source.offset(row as isize + row_offset, x as isize + column_offset);
            source.samples[start..].first_chunk().unwrap_or(&[MISSING; W])
        };
        let samples = line((0, 0));
        let mut sums = [0i16; W];
        let (mut least, mut most) = (*samples, *samples);
        let mut add = |(row, column): (isize, isize), strength: i16, shift: u32, tap: i16| {
            for others in [line((row, column)), line((-row, -column))] {
                for index in 0..W {
                    let other = others[index];
                    let difference = other.wrapping_sub(samples[index]);
                    let size = difference.unsigned_abs();
                    let limit = (strength as u16).saturating_sub(size >> shift);
                    let part = size.min(limit) as i16;
                    sums[index] += tap * if difference < 0 { -part } else { part };
                    // Missing samples are the lowest value, or the highest one without sign.
                    most[index] = most[index].max(other);
                    least[index] = (least[index] as u16).min(other as u16) as i16;
                }
            }
        };
        for distance in 0..2 {
            // A direction without strength still limits the result.
            let direction = strengths.direction;
            add(
                DIRECTIONS[direction][distance],
                strengths.primary,
                shifts.0,
                strengths.taps[distance],
            );
            for direction in [(direction + 2) & 7, (direction + 6) & 7] {
                add(
                    DIRECTIONS[direction][distance],
                    strengths.secondary,
                    shifts.1,
                    SECONDARY_TAPS[distance],
                );
            }
        }
        for (index, out) in out[..W].iter_mut().enumerate() {
            let sum = sums[index];
            let value = samples[index] + ((8 + sum - i16::from(sum < 0)) >> 4);
            *out = S::clip(value.clamp(least[index], most[index]).into(), bit_depth);
        }
    }
}
