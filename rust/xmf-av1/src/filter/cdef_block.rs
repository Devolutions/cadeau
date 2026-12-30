//! The filter of CDEF for one block, and its direction: sections 7.15.2 and 7.15.3 of the specification.
//!
//! Blocks with 8-bit samples that have samples all around use vectors of bytes. The others use 16 bits.

use bytemuck::{cast, cast_slice, cast_slice_mut};
use wide::{i16x8, i32x4, u16x8, u8x16, CmpEq};

use crate::sample::Sample;
use crate::vector::{clamp, interleave, load, move_up};

/// Rows that the filter reads above and below a block, and samples on each side.
const MARGIN: usize = 2;

/// Value for samples outside of the frame. It is so far from the others that the filter ignores it: `size >> shift` in
/// [`Lines::add`] is larger than any strength.
const MISSING: i16 = 30000;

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

/// Weights in the directions at 45 degrees of the main one.
const SECONDARY_TAPS: [i16; 2] = [2, 1];

/// Strengths for a plane of a block.
#[derive(Debug, Clone, Copy)]
pub struct Strengths {
    pub primary: i16,
    pub secondary: i16,
    pub damping: u32,
    pub direction: usize,
    /// Weights of the samples in the main direction.
    pub taps: [i16; 2],
}

/// Which sides of a block are not an edge of the frame.
#[derive(Debug, Clone, Copy)]
pub struct Around {
    pub has_above: bool,
    pub has_below: bool,
    pub has_left: bool,
    pub has_right: bool,
}

/// A block to filter.
#[derive(Debug, Clone, Copy)]
pub struct Block<'a, S> {
    /// Samples from before the filter.
    pub samples: &'a [S],
    /// Position of the first sample of the block.
    pub start: usize,
    pub stride: usize,
    pub height: usize,
    pub strengths: Strengths,
    pub bit_depth: u8,
    pub around: Around,
}

#[inline(always)]
fn is_zero(values: u8x16) -> bool {
    cast::<_, [u64; 2]>(values) == [0; 2]
}

/// CDEF direction process. Returns the direction of a block of 8x8, and how clear it is.
pub fn find_direction<S: Sample>(samples: &[S], stride: usize, scale: u8) -> (usize, u32) {
    /// `Div_Table`: 840 divided by the number of samples in a line.
    const EIGHT: i32 = 105;
    const DIAGONAL: [[i32; 4]; 2] = [[840, 420, 280, 210], [168, 140, 120, 105]];
    const STEEP: [i32; 4] = [420, 210, 140, 105];

    let mut rows = [i16x8::ZERO; 8];
    for (row, samples) in rows.iter_mut().zip(samples.chunks(stride)) {
        *row = (S::load(samples) >> i32::from(scale)) - i16x8::splat(128);
    }

    // Nothing is clear when all samples are the same. This is often so on a screen.
    let changes = rows.iter().fold(i16x8::ZERO, |changes, row| changes | (*row ^ rows[0]));
    if is_zero(cast(changes)) && rows[0].to_array() == [rows[0].to_array()[0]; 8] {
        return (0, 0);
    }

    let square = |sums: i16x8| sums.dot(sums);
    let total = |values: i32x4| values.reduce_add();
    // Sums along the columns, and along lines that move by one column each two rows, to the left and to the right.
    let straight = |rows: &[i16x8; 8]| -> [i32; 3] {
        let pairs: [i16x8; 4] = std::array::from_fn(|index| rows[2 * index] + rows[2 * index + 1]);
        let columns = pairs[0] + pairs[1] + pairs[2] + pairs[3];
        let steep = |[a, b, c, d]: [i16x8; 4]| {
            let ([b, b_end], [c, c_end], [d, d_end]) = (move_up::<1>(b), move_up::<2>(c), move_up::<3>(d));
            let (sums, ends) = (a + b + c + d, b_end + c_end + d_end);
            // The lines that are complete are in the lanes 3 to 7. The others are 0 to 2, and 8 to 10 in `ends`.
            let middle = total(square(sums & i16x8::new([0, 0, 0, -1, -1, -1, -1, -1])));
            let (lanes, ends) = (sums.to_array(), ends.to_array());
            let short: i32 = (0..3)
                .map(|index| {
                    let (first, last) = (i32::from(lanes[index]), i32::from(ends[2 - index]));
                    (first * first + last * last) * STEEP[index]
                })
                .sum();
            middle * EIGHT + short
        };
        let [a, b, c, d] = pairs;
        [total(square(columns)) * EIGHT, steep([a, b, c, d]), steep([d, c, b, a])]
    };
    let diagonal = |rows: [i16x8; 8]| {
        let [a, b, c, d, e, f, g, h] = rows;
        let (b, c, d) = (move_up::<1>(b), move_up::<2>(c), move_up::<3>(d));
        let (e, f, g, h) = (move_up::<4>(e), move_up::<5>(f), move_up::<6>(g), move_up::<7>(h));
        let sums = a + b[0] + c[0] + d[0] + e[0] + f[0] + g[0] + h[0];
        let ends = b[1] + c[1] + d[1] + e[1] + f[1] + g[1] + h[1];
        // Lines with the same number of samples: 1 and 1, 2 and 2...
        let [a, b, c, d, e, f, g, _] = ends.to_array();
        let pairs = interleave(sums, i16x8::new([g, f, e, d, c, b, a, 0]));
        let [first, last] = pairs.map(square);
        total(first * i32x4::new(DIAGONAL[0]) + last * i32x4::new(DIAGONAL[1]))
    };

    let mut costs = [0; 8];
    [costs[6], costs[7], costs[5]] = straight(&rows);
    [costs[2], costs[1], costs[3]] = straight(&i16x8::transpose(rows));
    costs[0] = diagonal(rows);
    rows.reverse();
    costs[4] = diagonal(rows);

    let mut best = 0;
    for direction in 1..8 {
        if costs[direction] > costs[best] {
            best = direction;
        }
    }
    (best, ((costs[best] - costs[(best + 4) & 7]) >> 10) as u32)
}

impl Strengths {
    /// How much the differences are divided, for the two strengths.
    #[inline(always)]
    fn shifts(&self) -> (i32, i32) {
        let shift = |strength: i16| {
            let shift = self.damping.saturating_sub(strength.checked_ilog2().unwrap_or(0));
            shift as i32
        };
        (shift(self.primary), shift(self.secondary))
    }
}

impl<S: Sample> Block<'_, S> {
    /// CDEF filter process, for a block with `W` columns: 4 or 8.
    pub fn filter<const W: usize>(&self, near: &mut Near, out: &mut [S], stride: usize) {
        match (self.strengths.primary > 0, self.strengths.secondary > 0) {
            (true, true) => self.filter_with::<W, true, true>(near, out, stride),
            (true, false) => self.filter_with::<W, true, false>(near, out, stride),
            _ => self.filter_with::<W, false, true>(near, out, stride),
        }
    }

    #[inline(always)]
    fn filter_with<const W: usize, const HAS_PRIMARY: bool, const HAS_SECONDARY: bool>(
        &self,
        near: &mut Near,
        out: &mut [S],
        stride: usize,
    ) {
        let around = &self.around;
        if !(around.has_above && around.has_below && around.has_left && around.has_right) {
            self.filter_at_edge::<W, HAS_PRIMARY, HAS_SECONDARY>(out, stride);
        } else if S::HAS_WIDE_SUMS {
            if self.is_flat::<W>() {
                return;
            }
            let load = |position: usize| S::load(&self.samples[position..]);
            self.filter_words::<W, HAS_PRIMARY, HAS_SECONDARY>(load, self.start, self.stride, out, stride);
        } else {
            near.load(cast_slice(self.samples), self.start, self.stride, self.height);
            self.filter_bytes::<W, HAS_PRIMARY, HAS_SECONDARY>(near, cast_slice_mut(out), stride);
        }
    }

    /// Whether all samples that the filter reads are the same.
    #[inline(always)]
    fn is_flat<const W: usize>(&self) -> bool {
        let first = S::load(&self.samples[self.start..]).to_array()[0];
        let changes = |row: usize| {
            let samples = &self.samples[self.start + row * self.stride - MARGIN * (self.stride + 1)..];
            let changes = S::load(samples) ^ i16x8::splat(first);
            if W == 8 {
                changes | (S::load(&samples[2 * MARGIN..]) ^ i16x8::splat(first))
            } else {
                changes
            }
        };
        // Most of the other blocks have changes in the first rows.
        (0..self.height + 2 * MARGIN).step_by(4).all(|row| {
            is_zero(cast(
                changes(row) | changes(row + 1) | changes(row + 2) | changes(row + 3),
            ))
        })
    }

    /// The same for a block at an edge of the frame.
    #[inline(never)]
    fn filter_at_edge<const W: usize, const HAS_PRIMARY: bool, const HAS_SECONDARY: bool>(
        &self,
        out: &mut [S],
        stride: usize,
    ) {
        const STRIDE: usize = 24;
        const START: usize = MARGIN * STRIDE + 8;
        let mut samples = [MISSING; STRIDE * (8 + 2 * MARGIN)];
        let around = &self.around;
        let first_row = if around.has_above { 0 } else { MARGIN };
        let end_row = self.height + if around.has_below { 2 * MARGIN } else { MARGIN };
        let before = if around.has_left { MARGIN } else { 0 };
        let width = before + W + if around.has_right { MARGIN } else { 0 };
        for row in first_row..end_row {
            let start = self.start + row * self.stride - MARGIN * self.stride - before;
            let line = &mut samples[row * STRIDE + 8 - before..][..width];
            for (value, sample) in line.iter_mut().zip(&self.samples[start..start + width]) {
                *value = (*sample).into() as i16;
            }
        }
        let load = |position: usize| load(&samples[position..]);
        self.filter_words::<W, HAS_PRIMARY, HAS_SECONDARY>(load, START, STRIDE, out, stride);
    }

    /// Filters 8 samples at once, with 16 bits. `load` reads eight samples of a source that has its own `start` and
    /// `stride`.
    #[inline(always)]
    fn filter_words<const W: usize, const HAS_PRIMARY: bool, const HAS_SECONDARY: bool>(
        &self,
        load: impl Fn(usize) -> i16x8,
        start: usize,
        stride: usize,
        out: &mut [S],
        out_stride: usize,
    ) {
        let strengths = &self.strengths;
        let shifts = strengths.shifts();
        // One row of 8 samples, or two of 4.
        for row in (0..self.height).step_by(8 / W) {
            let lines = |(row_offset, column_offset): (isize, isize)| {
                let position = (start + row * stride) as isize + row_offset * stride as isize + column_offset;
                let position = position as usize;
                if W == 8 {
                    load(position)
                } else {
                    let [first, _]: [u64; 2] = cast(load(position));
                    let [last, _]: [u64; 2] = cast(load(position + stride));
                    cast([first, last])
                }
            };
            let samples = lines((0, 0));
            let mut found = Lines {
                samples,
                sums: i16x8::ZERO,
                least: samples,
                most: samples,
            };
            for distance in 0..2 {
                let others = |direction: usize| {
                    let (row, column) = DIRECTIONS[direction & 7][distance];
                    [lines((row, column)), lines((-row, -column))]
                };
                // With only one strength, the result is always between the samples.
                if HAS_PRIMARY {
                    let (strength, tap) = (strengths.primary, strengths.taps[distance]);
                    found.add::<HAS_SECONDARY>(others(strengths.direction), strength, shifts.0, tap);
                }
                if HAS_SECONDARY {
                    let (strength, tap) = (strengths.secondary, SECONDARY_TAPS[distance]);
                    for direction in [strengths.direction + 2, strengths.direction + 6] {
                        found.add::<HAS_PRIMARY>(others(direction), strength, shifts.1, tap);
                    }
                }
            }
            let sign = found.sums >> 15;
            let mut values = samples + ((found.sums + sign + i16x8::splat(8)) >> 4);
            if HAS_PRIMARY && HAS_SECONDARY {
                values = clamp(values, found.least, found.most);
            }
            let out = &mut out[row * out_stride..];
            if W == 8 {
                S::store::<8>(values, out);
            } else {
                S::store::<4>(values, out);
                let [_, last]: [u64; 2] = cast(values);
                S::store::<4>(cast([last, 0]), &mut out[out_stride..]);
            }
        }
    }

    /// Filters 16 samples at once: two rows of 8, or four rows of 4.
    #[inline(always)]
    fn filter_bytes<const W: usize, const HAS_PRIMARY: bool, const HAS_SECONDARY: bool>(
        &self,
        near: &Near,
        out: &mut [u8],
        out_stride: usize,
    ) {
        if near.is_flat::<W>(self.height) {
            // Nothing changes when all samples are the same, with those around. This is often so on a screen.
            return;
        }
        let strengths = &self.strengths;
        let shifts = strengths.shifts();
        let (primary, secondary) = (
            Constraint::new(strengths.primary, shifts.0),
            Constraint::new(strengths.secondary, shifts.1),
        );
        // The offsets of the samples at both distances, in each direction.
        let offsets = |direction: usize| {
            DIRECTIONS[direction & 7].map(|(row, column)| (row * Near::STRIDE as isize + column) as usize)
        };
        let main = offsets(strengths.direction);
        let sides = [offsets(strengths.direction + 2), offsets(strengths.direction + 6)];
        for row in (0..self.height).step_by(16 / W) {
            let start = Near::START + row * Near::STRIDE;
            let samples = near.lines::<W>(start);
            let (mut least, mut most) = (samples, samples);
            // The parts of two opposite samples.
            let mut pair = |constraint: &Constraint, offset: usize| {
                let others = [
                    near.lines::<W>(start.wrapping_add(offset)),
                    near.lines::<W>(start.wrapping_sub(offset)),
                ];
                if HAS_PRIMARY && HAS_SECONDARY {
                    least = least.min(others[0]).min(others[1]);
                    most = most.max(others[0]).max(others[1]);
                }
                constraint.part(samples, others[0]) + constraint.part(samples, others[1])
            };
            // The sums have a sign, and fit in 8 bits: a part is below 16 for the primary strength, and below 5 for the
            // other. The primary weights are 4 and 2, or 3 and 3, so this has them divided by 2 or by 3.
            let (mut main_sum, mut side_sum) = (u8x16::ZERO, u8x16::ZERO);
            if HAS_PRIMARY {
                main_sum = pair(&primary, main[0]);
                if strengths.taps[0] == 4 {
                    main_sum += main_sum;
                }
                main_sum += pair(&primary, main[1]);
            }
            if HAS_SECONDARY {
                let near_parts = pair(&secondary, sides[0][0]) + pair(&secondary, sides[1][0]);
                let far_parts = pair(&secondary, sides[0][1]) + pair(&secondary, sides[1][1]);
                side_sum = near_parts + near_parts + far_parts;
            }
            let weight = i16x8::splat(if strengths.taps[0] == 4 { 2 } else { 3 });
            let half = |main_sum: i16x8, side_sum: i16x8, samples: i16x8| {
                let sum = match (HAS_PRIMARY, HAS_SECONDARY) {
                    (true, true) => main_sum * weight + side_sum,
                    (true, false) => main_sum * weight,
                    _ => side_sum,
                };
                samples + ((sum + (sum >> 15) + i16x8::splat(8)) >> 4)
            };
            let mut values = u8x16::narrow_i16x8(
                half(
                    widen_first(main_sum),
                    widen_first(side_sum),
                    i16x8::from_u8x16_low(samples),
                ),
                half(
                    widen_last(main_sum),
                    widen_last(side_sum),
                    i16x8::from_u8x16_high(samples),
                ),
            );
            if HAS_PRIMARY && HAS_SECONDARY {
                values = values.max(least).min(most);
            }
            let values = values.to_array();
            for (values, out) in values
                .chunks_exact(W)
                .zip(out[row * out_stride..].chunks_mut(out_stride))
            {
                out[..W].copy_from_slice(values);
            }
        }
    }
}

/// A block of bytes with those around, whose rows are at fixed places.
pub struct Near([u8; 256 + 8]);

impl Default for Near {
    fn default() -> Self {
        Self([0; 256 + 8])
    }
}

impl Near {
    const STRIDE: usize = 16;
    const START: usize = MARGIN * (Self::STRIDE + 1);

    #[inline(always)]
    fn load(&mut self, source: &[u8], start: usize, stride: usize, height: usize) {
        #[cold]
        #[inline(never)]
        fn copy_end(line: &mut [u8], source: &[u8]) {
            line[..source.len()].copy_from_slice(source);
        }

        let source = &source[start - MARGIN * (stride + 1)..];
        let lines = self.0.chunks_exact_mut(Self::STRIDE);
        for (line, source) in lines.zip(source.chunks(stride)).take(height + 2 * MARGIN) {
            match source.first_chunk::<{ Self::STRIDE }>() {
                Some(source) => line.copy_from_slice(source),
                // The end of the last row.
                None => copy_end(line, source),
            }
        }
    }

    /// Whether the samples of a block with `W` columns, and those around, are the same.
    #[inline(always)]
    fn is_flat<const W: usize>(&self, height: usize) -> bool {
        let first = u8x16::splat(self.0[0]);
        let mut mask = [0; Self::STRIDE];
        mask[..W + 2 * MARGIN].fill(u8::MAX);
        let line = |row: usize| u8x16::new(first_bytes(&self.0[row * Self::STRIDE..])) ^ first;
        // Most of the other blocks have changes in the first rows.
        (0..height + 2 * MARGIN).step_by(4).all(|row| {
            let changes = line(row) | line(row + 1) | line(row + 2) | line(row + 3);
            is_zero(changes & u8x16::new(mask))
        })
    }

    /// Two rows of 8 samples, or four rows of 4. The position is always in the array, but the compiler does not know it.
    #[inline(always)]
    fn lines<const W: usize>(&self, position: usize) -> u8x16 {
        let row = |row: usize| (position + row * Self::STRIDE) & 255;
        if W == 8 {
            let row = |index: usize| -> [u8; 8] { first_bytes(&self.0[row(index)..]) };
            cast([row(0), row(1)])
        } else {
            let row = |index: usize| -> [u8; 4] { first_bytes(&self.0[row(index)..]) };
            cast([row(0), row(1), row(2), row(3)])
        }
    }
}

/// `constrain()` in the specification, for bytes.
#[derive(Debug, Clone, Copy)]
struct Constraint {
    strength: u8x16,
    shift: i32,
    /// Bits of a byte that are left after the shift.
    mask: u8x16,
}

impl Constraint {
    #[inline(always)]
    fn new(strength: i16, shift: i32) -> Self {
        Self {
            strength: u8x16::splat(strength as u8),
            shift,
            mask: u8x16::splat(255 >> shift.min(7)),
        }
    }

    /// The part of other samples. It has a sign.
    #[inline(always)]
    fn part(&self, samples: u8x16, others: u8x16) -> u8x16 {
        // One of them is 0.
        let (above, below) = (others.saturating_sub(samples), samples.saturating_sub(others));
        let divided: u8x16 = cast(cast::<_, u16x8>(above | below) >> self.shift);
        let limit = self.strength.saturating_sub(divided & self.mask);
        above.min(limit) - below.min(limit)
    }
}

#[inline(always)]
fn first_bytes<const N: usize>(bytes: &[u8]) -> [u8; N] {
    bytes.first_chunk().copied().unwrap_or([0; N])
}

/// The first eight values, whose bytes have a sign.
#[inline(always)]
fn widen_first(values: u8x16) -> i16x8 {
    cast::<_, i16x8>(u8x16::unpack_low(u8x16::ZERO, values)) >> 8
}

/// The last eight values.
#[inline(always)]
fn widen_last(values: u8x16) -> i16x8 {
    cast::<_, i16x8>(u8x16::unpack_high(u8x16::ZERO, values)) >> 8
}

/// Eight samples of a block, and what the filter finds for them.
struct Lines {
    samples: i16x8,
    sums: i16x8,
    least: i16x8,
    most: i16x8,
}

impl Lines {
    /// Adds the part of other samples: `constrain()` in the specification.
    #[inline(always)]
    fn add<const HAS_LIMITS: bool>(&mut self, others: [i16x8; 2], strength: i16, shift: i32, tap: i16) {
        let mut parts = i16x8::ZERO;
        for other in others {
            let difference = other - self.samples;
            let size = difference.max(i16x8::ZERO - difference);
            let limit = (i16x8::splat(strength) - (size >> shift)).max(i16x8::ZERO);
            let sign = difference >> 15;
            parts += (size.min(limit) ^ sign) - sign;
            if HAS_LIMITS {
                // A missing sample is above all others.
                self.least = self.least.min(other);
                let is_missing: i16x8 = other.cmp_eq(i16x8::splat(MISSING));
                self.most = self.most.max(other & (is_missing ^ i16x8::splat(-1)));
            }
        }
        self.sums += parts * i16x8::splat(tap);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Direction process, as in the specification.
    fn slow_direction(samples: &[u16]) -> (usize, u32) {
        const WEIGHTS: [i32; 9] = [0, 840, 420, 280, 210, 168, 140, 120, 105];
        let mut costs = [0; 8];
        for (direction, cost) in costs.iter_mut().enumerate() {
            let mut lines = [(0i32, 0usize); 15];
            for (i, j) in (0..8).flat_map(|i| (0..8).map(move |j| (i, j))) {
                let line = match direction {
                    0 => i + j,
                    1 => i + j / 2,
                    2 => i,
                    3 => 3 + i - j / 2,
                    4 => 7 + i - j,
                    5 => 3 - i / 2 + j,
                    6 => j,
                    _ => i / 2 + j,
                };
                lines[line].0 += i32::from(samples[8 * i + j]) - 128;
                lines[line].1 += 1;
            }
            *cost = lines.iter().map(|(sum, count)| sum * sum * WEIGHTS[*count]).sum();
        }
        let best = (0..8).rev().max_by_key(|direction| costs[*direction]).unwrap();
        (best, ((costs[best] - costs[(best + 4) & 7]) >> 10) as u32)
    }

    #[test]
    fn directions_are_those_of_the_specification() {
        let mut state = 1u32;
        for case in 0..500 {
            let samples: Vec<u16> = (0..64)
                .map(|index| {
                    state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                    let noise = (state >> 16) as u16 & 255;
                    let (row, column) = (index / 8, index % 8);
                    match case % 4 {
                        0 => noise,
                        1 => ((row * (case % 7) + column * (case % 5)) * 9 % 256) as u16,
                        2 => 255 * u16::from(noise > 127),
                        _ => (noise >> 4) + 100,
                    }
                })
                .collect();
            assert_eq!(find_direction(&samples, 8, 0), slow_direction(&samples), "{case}");
        }
    }

    /// Bytes give the same as words, for all strengths.
    #[test]
    fn filters_of_bytes_and_words_are_the_same() {
        const STRIDE: usize = 40;
        const START: usize = 2 * STRIDE + 16;
        let bytes: Vec<u8> = (0..STRIDE * 12)
            .map(|i| (i * i / 7 % 251 + i % 5 * (i / 40)) as u8)
            .collect();
        let words: Vec<u16> = bytes.iter().map(|sample| u16::from(*sample)).collect();
        let is_inside = Around {
            has_above: true,
            has_below: true,
            has_left: true,
            has_right: true,
        };
        for index in 0..16 * 4 * 8 * 4 {
            let (primary, secondary) = ((index % 16) as i16, [0, 1, 2, 4][index / 16 % 4]);
            if (primary, secondary) == (0, 0) {
                continue;
            }
            let strengths = Strengths {
                primary,
                secondary,
                damping: 3 + index as u32 / 512,
                direction: index / 64 % 8,
                taps: if primary % 2 == 0 { [4, 2] } else { [3, 3] },
            };
            let mut near = Near::default();
            let mut from_bytes = [0u8; 64];
            let mut from_words = [0u16; 64];
            let (stride, height, start, bit_depth, around) = (STRIDE, 8, START, 8, is_inside);
            let bytes = Block {
                samples: &bytes,
                start,
                stride,
                height,
                strengths,
                bit_depth,
                around,
            };
            let words = Block {
                samples: &words,
                start,
                stride,
                height,
                strengths,
                bit_depth,
                around,
            };
            bytes.filter::<8>(&mut near, &mut from_bytes, 8);
            words.filter::<8>(&mut near, &mut from_words, 8);
            assert_eq!(from_bytes.map(u16::from), from_words, "{strengths:?}");
            (from_bytes, from_words) = ([0; 64], [0; 64]);
            Block { height: 4, ..bytes }.filter::<4>(&mut near, &mut from_bytes, 8);
            Block { height: 4, ..words }.filter::<4>(&mut near, &mut from_words, 8);
            assert_eq!(from_bytes.map(u16::from), from_words, "{strengths:?}");
        }
    }
}
