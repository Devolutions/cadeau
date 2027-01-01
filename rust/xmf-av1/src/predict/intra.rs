//! Prediction from the samples around a block: sections 7.11.2, 7.11.4 and 7.11.5 of the specification.

use wide::{i16x8, i32x4, CmpGt};

use super::{round2, round2_signed};
use crate::sample::Sample;
use crate::types::{FilterIntraMode, IntraMode};
use crate::vector::{difference, dot, interleave, pack};

/// The longest side of a transform.
const MAX_SIDE: usize = 64;
/// Values before the first sample of an edge. Upsampling needs two.
const MARGIN: usize = 16;
const EDGE: usize = MARGIN + 2 * MAX_SIDE + 16;

/// Samples along one side of a block. The one at index -1 is the corner.
#[derive(Debug, Clone)]
struct Edge<S>([S; EDGE]);

impl<S: Sample> Edge<S> {
    #[inline(always)]
    fn at(&self, index: isize) -> i32 {
        self.0[(index + MARGIN as isize) as usize].into()
    }

    #[inline(always)]
    fn set(&mut self, index: isize, value: S) {
        self.0[(index + MARGIN as isize) as usize] = value;
    }

    /// The samples from `start`, which can be negative.
    #[inline(always)]
    fn from(&self, start: isize) -> &[S] {
        &self.0[(start + MARGIN as isize) as usize..]
    }

    #[inline(always)]
    fn samples(&self, count: usize) -> &[S] {
        &self.0[MARGIN..MARGIN + count]
    }

    /// Intra edge filter process. `count` includes the corner.
    fn filter(&mut self, count: usize, strength: usize) {
        const KERNELS: [[i32; 3]; 3] = [[8, 4, 0], [6, 5, 0], [4, 4, 2]];
        let Some([middle, near, far]) = strength.checked_sub(1).map(|index| KERNELS[index]) else {
            return;
        };
        let source = self.clone();
        let last = count as isize - 2;
        for index in 0..count as isize - 1 {
            let at = |offset: isize| source.at((index + offset).clamp(-1, last));
            let sum = middle * at(0) + near * (at(-1) + at(1)) + far * (at(-2) + at(2));
            self.set(index, S::clip(round2(sum, 4), 16));
        }
    }

    /// Intra edge upsample process: puts new samples between the first `count` ones.
    fn upsample(&mut self, count: usize, bit_depth: u8) {
        let source = self.clone();
        let last = count as isize - 1;
        self.set(-2, S::clip(source.at(-1), 16));
        for index in 0..count as isize {
            let at = |index: isize| source.at(index.clamp(-1, last));
            let sum = 9 * (at(index - 1) + at(index)) - at(index - 2) - at(index + 1);
            self.set(2 * index - 1, S::clip(round2(sum, 4), bit_depth));
            self.set(2 * index, S::clip(source.at(index), 16));
        }
    }
}

/// Samples around a block.
#[derive(Debug, Clone)]
pub struct Edges<S> {
    above: Edge<S>,
    left: Edge<S>,
    has_above: bool,
    has_left: bool,
}

impl<S: Sample> Default for Edges<S> {
    fn default() -> Self {
        Self {
            above: Edge([S::default(); EDGE]),
            left: Edge([S::default(); EDGE]),
            has_above: false,
            has_left: false,
        }
    }
}

impl<S: Sample> Edges<S> {
    /// Reads the samples around the one at `position`, for a block with these sides.
    ///
    /// `above_count` and `left_count` say how many samples there are above and on the left, up to `width + height`. The
    /// last one is repeated.
    #[cfg(test)]
    pub fn new(
        samples: &[S],
        stride: usize,
        position: usize,
        size: (usize, usize),
        counts: (usize, usize),
        bit_depth: u8,
    ) -> Self {
        let mut edges = Self::default();
        edges.load(samples, stride, position, size, counts, bit_depth);
        edges
    }

    /// The same as [`Self::new`], in the memory of the edges of another block.
    pub fn load(
        &mut self,
        samples: &[S],
        stride: usize,
        position: usize,
        (width, height): (usize, usize),
        (above_count, left_count): (usize, usize),
        bit_depth: u8,
    ) {
        let (has_above, has_left) = (above_count > 0, left_count > 0);
        let length = width + height;
        let middle = 1 << (bit_depth - 1);

        let line = &mut self.above.0[MARGIN..MARGIN + length];
        if has_above {
            let count = above_count.min(length);
            copy_samples(&mut line[..count], &samples[position - stride..][..count]);
            let last = line[count - 1];
            fill_samples(&mut line[count..], last);
        } else if has_left {
            line.fill(samples[position - 1]);
        } else {
            line.fill(S::clip(middle - 1, bit_depth));
        }

        let line = &mut self.left.0[MARGIN..MARGIN + length];
        if has_left {
            let count = left_count.min(length);
            let column = samples[position - 1..].iter().step_by(stride);
            for (out, sample) in line[..count].iter_mut().zip(column) {
                *out = *sample;
            }
            let last = line[count - 1];
            fill_samples(&mut line[count..], last);
        } else if has_above {
            line.fill(samples[position - stride]);
        } else {
            line.fill(S::clip(middle + 1, bit_depth));
        }

        let corner = match (has_above, has_left) {
            (true, true) => samples[position - stride - 1],
            (true, false) => samples[position - stride],
            (false, true) => samples[position - 1],
            (false, false) => S::clip(middle, bit_depth),
        };
        self.above.set(-1, corner);
        self.left.set(-1, corner);
        (self.has_above, self.has_left) = (has_above, has_left);
    }
}

/// Copies short lines, without a call for most lengths.
#[inline(always)]
fn copy_samples<S: Sample>(out: &mut [S], samples: &[S]) {
    match out.len() {
        4 => out[..4].copy_from_slice(&samples[..4]),
        8 => out[..8].copy_from_slice(&samples[..8]),
        16 => out[..16].copy_from_slice(&samples[..16]),
        32 => out[..32].copy_from_slice(&samples[..32]),
        _ => out.copy_from_slice(samples),
    }
}

/// Fills short lines, without a call for most lengths.
#[inline(always)]
fn fill_samples<S: Sample>(out: &mut [S], value: S) {
    match out.len() {
        0 => {}
        4 => out[..4].fill(value),
        8 => out[..8].fill(value),
        16 => out[..16].fill(value),
        32 => out[..32].fill(value),
        _ => out.fill(value),
    }
}

/// How the edges are filtered before a directional prediction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EdgeFilter {
    /// Whether a block next to this one has a smooth mode.
    pub is_smooth: bool,
    /// Columns and rows of the block that are inside of the frame.
    pub visible: (usize, usize),
}

/// A block of samples to fill.
#[derive(Debug)]
pub struct Target<'a, S> {
    pub samples: &'a mut [S],
    pub stride: usize,
    pub width: usize,
    pub height: usize,
    pub bit_depth: u8,
}

impl<S: Sample> Target<'_, S> {
    #[inline(always)]
    fn rows(&mut self) -> impl Iterator<Item = &mut [S]> {
        let width = self.width;
        let rows = self.samples.chunks_mut(self.stride).take(self.height);
        rows.map(move |row| &mut row[..width])
    }

    fn fill(&mut self, value: S) {
        self.rows().for_each(|row| fill_samples(row, value));
    }
}

/// Predicts a block, for all modes except the directional ones. Chroma from luma starts from `Dc`.
pub fn predict<S: Sample>(mode: IntraMode, edges: &Edges<S>, out: &mut Target<'_, S>) {
    match mode {
        IntraMode::Smooth => smooth(edges, out),
        IntraMode::SmoothVertical => smooth_vertical(edges, out),
        IntraMode::SmoothHorizontal => smooth_horizontal(edges, out),
        IntraMode::Paeth => paeth(edges, out),
        _ => dc(edges, out),
    }
}

fn dc<S: Sample>(edges: &Edges<S>, out: &mut Target<'_, S>) {
    let sum = |samples: &[S]| -> i32 { samples.iter().map(|sample| -> i32 { (*sample).into() }).sum() };
    let (width, height) = (out.width as i32, out.height as i32);
    let above = || sum(edges.above.samples(out.width));
    let left = || sum(edges.left.samples(out.height));
    let average = match (edges.has_above, edges.has_left) {
        (true, true) => (above() + left() + (width + height) / 2) / (width + height),
        (true, false) => (above() + width / 2) / width,
        (false, true) => (left() + height / 2) / height,
        (false, false) => 1 << (out.bit_depth - 1),
    };
    out.fill(S::clip(average, out.bit_depth));
}

/// `Sm_Weights`, for sides from 4 to 64. The ones of a side start at `side - 4`.
#[rustfmt::skip]
const SMOOTH_WEIGHTS: [u8; 124] = [
    255, 149, 85, 64,
    255, 197, 146, 105, 73, 50, 37, 32,
    255, 225, 196, 170, 145, 123, 102, 84, 68, 54, 43, 33, 26, 20, 17, 16,
    255, 240, 225, 210, 196, 182, 169, 157, 145, 133, 122, 111, 101, 92, 83, 74, 66, 59, 52, 45, 39, 34, 29, 25, 21,
    17, 14, 12, 10, 9, 8, 8,
    255, 248, 240, 233, 225, 218, 210, 203, 196, 189, 182, 176, 169, 163, 156, 150, 144, 138, 133, 127, 121, 116, 111,
    106, 101, 96, 91, 86, 82, 77, 73, 69, 65, 61, 57, 54, 50, 47, 44, 41, 38, 35, 32, 29, 27, 25, 22, 20, 18, 16, 15,
    13, 12, 10, 9, 8, 7, 6, 6, 5, 5, 4, 4, 4,
];

fn smooth_weights(side: usize) -> &'static [u8] {
    &SMOOTH_WEIGHTS[side - 4..][..side]
}

/// How a row of a smooth block is made: `above * by_above + column * by_column + rest`, with the weights of the columns.
struct SmoothRow {
    by_above: i32,
    by_column: i32,
    rest: i32,
}

fn smooth<S: Sample>(edges: &Edges<S>, out: &mut Target<'_, S>) {
    let right = edges.above.at(out.width as isize - 1);
    let bottom = edges.left.at(out.height as isize - 1);
    smooth_rows::<S, 9>(edges, out, |weight, left| SmoothRow {
        by_above: weight,
        by_column: left - right,
        rest: (256 - weight) * bottom + 256 * right,
    });
}

fn smooth_vertical<S: Sample>(edges: &Edges<S>, out: &mut Target<'_, S>) {
    let bottom = edges.left.at(out.height as isize - 1);
    smooth_rows::<S, 8>(edges, out, |weight, _| SmoothRow {
        by_above: weight,
        by_column: 0,
        rest: (256 - weight) * bottom,
    });
}

fn smooth_horizontal<S: Sample>(edges: &Edges<S>, out: &mut Target<'_, S>) {
    let right = edges.above.at(out.width as isize - 1);
    smooth_rows::<S, 8>(edges, out, |_, left| SmoothRow {
        by_above: 0,
        by_column: left - right,
        rest: 256 * right,
    });
}

/// `row` takes the weight of a row, and the sample at its left.
#[inline(always)]
fn smooth_rows<S: Sample, const SHIFT: i32>(
    edges: &Edges<S>,
    out: &mut Target<'_, S>,
    row: impl Fn(i32, i32) -> SmoothRow,
) {
    let (width, height) = (out.width, out.height);
    let weights = smooth_weights(height).iter().zip(edges.left.samples(height));
    for column in (0..width).step_by(8) {
        let columns: i16x8 = u8::load(&smooth_weights(width)[column..]);
        let pairs = interleave(S::load(edges.above.from(column as isize)), columns);
        let rows = out.samples[column..].chunks_mut(out.stride);
        for (out, (weight, left)) in rows.zip(weights.clone()) {
            let SmoothRow {
                by_above,
                by_column,
                rest,
            } = row((*weight).into(), (*left).into());
            let rest = i32x4::splat(rest + (1 << (SHIFT - 1)));
            let values = pack(dot(pairs, by_above, by_column).map(|sums| (sums + rest) >> SHIFT));
            store_columns(values, width, out);
        }
    }
}

/// Writes eight samples, or only four for a narrow block.
#[inline(always)]
fn store_columns<S: Sample>(values: i16x8, width: usize, out: &mut [S]) {
    if width < 8 {
        S::store::<4>(values, out);
    } else {
        S::store::<8>(values, out);
    }
}

fn paeth<S: Sample>(edges: &Edges<S>, out: &mut Target<'_, S>) {
    let (width, height) = (out.width, out.height);
    let splat = |value: i32| i16x8::splat(value as i16);
    let corner = edges.above.at(-1);
    let corners = splat(corner);
    for column in (0..width).step_by(8) {
        let above = S::load(edges.above.from(column as isize));
        // The distances from `above + left - corner`.
        let from_left = difference(above, corners);
        let rows = out.samples[column..].chunks_mut(out.stride);
        for (out, left) in rows.zip(edges.left.samples(height)) {
            let left: i32 = (*left).into();
            let from_above = splat((left - corner).abs());
            let from_corner = (above + splat(left - 2 * corner)).abs();
            let not_left = from_left.cmp_gt(from_above) | from_left.cmp_gt(from_corner);
            let is_corner = from_above.cmp_gt(from_corner);
            let others = is_corner.blend(corners, above);
            store_columns(not_left.blend(others, splat(left)), width, out);
        }
    }
}

/// Predicts from one direction. `angle` is `pAngle`, in degrees: 90 is from above, and 180 from the left.
///
/// `filter` is `None` when the sequence does not have the filter of the edges.
pub fn predict_direction<S: Sample>(
    angle: i32,
    filter: Option<EdgeFilter>,
    edges: &mut Edges<S>,
    out: &mut Target<'_, S>,
) {
    if angle == 90 {
        let above = edges.above.samples(out.width);
        out.rows().for_each(|row| copy_samples(row, above));
        return;
    }
    if angle == 180 {
        let left = edges.left.samples(out.height);
        out.rows().zip(left).for_each(|(row, left)| fill_samples(row, *left));
        return;
    }

    let (width, height, bit_depth) = (out.width, out.height, out.bit_depth);
    let mut above_shift = 0;
    let mut left_shift = 0;
    if let Some(EdgeFilter { is_smooth, visible }) = filter {
        if (91..180).contains(&angle) && width + height >= 24 {
            let sum = 5 * (edges.left.at(0) + edges.above.at(0)) + 6 * edges.above.at(-1);
            let corner = S::clip(round2(sum, 4), bit_depth);
            edges.above.set(-1, corner);
            edges.left.set(-1, corner);
        }
        let above_extra = if angle < 90 { height } else { 0 };
        let left_extra = if angle > 180 { width } else { 0 };
        let sides = width + height;
        if edges.has_above {
            let strength = filter_strength(sides, is_smooth, (angle - 90).abs());
            edges.above.filter(visible.0.min(width) + above_extra + 1, strength);
        }
        if edges.has_left {
            let strength = filter_strength(sides, is_smooth, (angle - 180).abs());
            edges.left.filter(visible.1.min(height) + left_extra + 1, strength);
        }
        let is_upsampled = |delta: i32| delta < 40 && sides <= if is_smooth { 8 } else { 16 };
        if is_upsampled((angle - 90).abs()) {
            edges.above.upsample(width + above_extra, bit_depth);
            above_shift = 1;
        }
        if is_upsampled((angle - 180).abs()) {
            edges.left.upsample(height + left_extra, bit_depth);
            left_shift = 1;
        }
    }

    if angle < 90 {
        from_above(&edges.above, step(angle), above_shift, out);
    } else if angle > 180 {
        from_left(&edges.left, step(270 - angle), left_shift, out);
    } else {
        let steps = (step(180 - angle), step(angle - 90));
        from_both(edges, steps, (above_shift, left_shift), out);
    }
}

/// `Dr_Intra_Derivative`: `64 / tan(angle)`, for the angles that exist: the ones that are 3 degrees or less from 45,
/// 67 and so on.
fn step(angle: i32) -> i32 {
    match angle {
        3 => 1023,
        6 => 547,
        9 => 372,
        14 => 273,
        17 => 215,
        20 => 178,
        23 => 151,
        26 => 132,
        29 => 116,
        32 => 102,
        36 => 90,
        39 => 80,
        42 => 71,
        45 => 64,
        48 => 57,
        51 => 51,
        54 => 45,
        58 => 40,
        61 => 35,
        64 => 31,
        67 => 27,
        70 => 23,
        73 => 19,
        76 => 15,
        81 => 11,
        84 => 7,
        _ => 3,
    }
}

/// Intra edge filter strength selection process. `sides` is the sum of the width and of the height.
fn filter_strength(sides: usize, is_smooth: bool, delta: i32) -> usize {
    // The angles from which each strength applies.
    let limits: [i32; 3] = match (is_smooth, sides) {
        (false, ..=8) => [56, 999, 999],
        (false, ..=16) => [40, 999, 999],
        (false, ..=24) => [8, 16, 32],
        (false, ..=32) => [0, 4, 32],
        (true, ..=8) => [40, 64, 999],
        (true, ..=16) => [20, 48, 999],
        (true, ..=24) => [4, 4, 4],
        _ => [0; 3],
    };
    limits.iter().filter(|limit| delta >= **limit).count()
}

/// Interpolates between two samples. `fraction` is in 1/32.
#[inline(always)]
fn interpolate<S: Sample>(first: S, second: S, fraction: i32) -> S {
    S::clip(round2(first.into() * (32 - fraction) + second.into() * fraction, 5), 16)
}

/// [`interpolate`] for eight samples.
#[inline(always)]
fn interpolate_eight<S: Sample>(samples: &[S], fraction: i32) -> i16x8 {
    // The sums are positive, and need 15 bits at most.
    let first = S::load(samples) * i16x8::splat(32 - fraction as i16);
    let second = S::load(&samples[1..]) * i16x8::splat(fraction as i16);
    (first + second + i16x8::splat(16)) >> 5
}

/// Interpolates between each sample and the next one, or between each pair when the edge is upsampled.
#[inline(always)]
fn interpolate_line<S: Sample>(samples: &[S], shift: u32, fraction: i32, out: &mut [S]) {
    if shift > 0 {
        for (out, pair) in out.iter_mut().zip(samples.chunks_exact(2)) {
            *out = interpolate(pair[0], pair[1], fraction);
        }
        return;
    }
    let count = out.len();
    let mut groups = out.chunks_exact_mut(8);
    for (out, start) in (&mut groups).zip((0..).step_by(8)) {
        S::store::<8>(interpolate_eight(&samples[start..], fraction), out);
    }
    let rest = groups.into_remainder();
    for (out, pair) in rest.iter_mut().zip(samples[count & !7..].windows(2)) {
        *out = interpolate(pair[0], pair[1], fraction);
    }
}

fn from_above<S: Sample>(above: &Edge<S>, step: i32, shift: u32, out: &mut Target<'_, S>) {
    let last = (out.width + out.height - 1) << shift;
    let last_sample = above.from(last as isize)[0];
    let mut position = step;
    for row in out.rows() {
        let base = (position >> (6 - shift)) as usize;
        let fraction = ((position << shift) >> 1) & 31;
        position += step;
        let count = (last.saturating_sub(base)).div_ceil(1 << shift).min(row.len());
        let (inside, outside) = row.split_at_mut(count);
        interpolate_line(above.from(base.min(last) as isize), shift, fraction, inside);
        outside.fill(last_sample);
    }
}

fn from_left<S: Sample>(left: &Edge<S>, step: i32, shift: u32, out: &mut Target<'_, S>) {
    let (width, height) = (out.width, out.height);
    // Start in the edge, and fraction, for a column.
    let start = |column: usize| {
        let position = step * (column as i32 + 1);
        ((position >> (6 - shift)) as isize, ((position << shift) >> 1) & 31)
    };
    if shift > 0 {
        for column in 0..width {
            let (base, fraction) = start(column);
            let samples = left.from(base);
            for row in 0..height {
                out.samples[row * out.stride + column] = interpolate(samples[2 * row], samples[2 * row + 1], fraction);
            }
        }
        return;
    }
    for column in (0..width).step_by(8) {
        for row in (0..height).step_by(8) {
            let mut lines = [i16x8::ZERO; 8];
            for (line, column) in lines.iter_mut().zip(column..width) {
                let (base, fraction) = start(column);
                *line = interpolate_eight(left.from(base + row as isize), fraction);
            }
            let rows = out.samples[row * out.stride + column..].chunks_mut(out.stride);
            for (line, out) in i16x8::transpose(lines).into_iter().zip(rows).take(height - row) {
                store_columns(line, width, out);
            }
        }
    }
}

fn from_both<S: Sample>(
    edges: &Edges<S>,
    (above_step, left_step): (i32, i32),
    (above_shift, left_shift): (u32, u32),
    out: &mut Target<'_, S>,
) {
    for (row, out) in (0i32..).zip(out.rows()) {
        let position = -(row + 1) * above_step;
        let base = position >> (6 - above_shift);
        // The first columns come from the left: those before the corner of the edge above.
        let count = (-base as usize).div_ceil(1 << above_shift) - 1;
        let (from_left, from_above) = out.split_at_mut(count.min(out.len()));
        for (column, out) in (0i32..).zip(from_left) {
            let position = 64 * row - (column + 1) * left_step;
            let samples = edges.left.from((position >> (6 - left_shift)) as isize);
            *out = interpolate(samples[0], samples[1], ((position << left_shift) >> 1) & 31);
        }
        if !from_above.is_empty() {
            let samples = edges.above.from((base + ((count as i32) << above_shift)) as isize);
            let fraction = ((position << above_shift) >> 1) & 31;
            interpolate_line(samples, above_shift, fraction, from_above);
        }
    }
}

/// Recursive intra prediction process: each block of 4x2 comes from the samples around it.
pub fn predict_filter<S: Sample>(mode: FilterIntraMode, edges: &Edges<S>, out: &mut Target<'_, S>) {
    /// `Intra_Filter_Taps`, for each of the 8 samples: the corner, four samples above, and two on the left.
    #[rustfmt::skip]
    const TAPS: [[[i8; 7]; 8]; 5] = [
        [
            [-6, 10, 0, 0, 0, 12, 0], [-5, 2, 10, 0, 0, 9, 0], [-3, 1, 1, 10, 0, 7, 0], [-3, 1, 1, 2, 10, 5, 0],
            [-4, 6, 0, 0, 0, 2, 12], [-3, 2, 6, 0, 0, 2, 9], [-3, 2, 2, 6, 0, 2, 7], [-3, 1, 2, 2, 6, 3, 5],
        ],
        [
            [-10, 16, 0, 0, 0, 10, 0], [-6, 0, 16, 0, 0, 6, 0], [-4, 0, 0, 16, 0, 4, 0], [-2, 0, 0, 0, 16, 2, 0],
            [-10, 16, 0, 0, 0, 0, 10], [-6, 0, 16, 0, 0, 0, 6], [-4, 0, 0, 16, 0, 0, 4], [-2, 0, 0, 0, 16, 0, 2],
        ],
        [
            [-8, 8, 0, 0, 0, 16, 0], [-8, 0, 8, 0, 0, 16, 0], [-8, 0, 0, 8, 0, 16, 0], [-8, 0, 0, 0, 8, 16, 0],
            [-4, 4, 0, 0, 0, 0, 16], [-4, 0, 4, 0, 0, 0, 16], [-4, 0, 0, 4, 0, 0, 16], [-4, 0, 0, 0, 4, 0, 16],
        ],
        [
            [-2, 8, 0, 0, 0, 10, 0], [-1, 3, 8, 0, 0, 6, 0], [-1, 2, 3, 8, 0, 4, 0], [0, 1, 2, 3, 8, 2, 0],
            [-1, 4, 0, 0, 0, 3, 10], [-1, 3, 4, 0, 0, 4, 6], [-1, 2, 3, 4, 0, 4, 4], [-1, 2, 2, 3, 4, 3, 3],
        ],
        [
            [-12, 14, 0, 0, 0, 14, 0], [-10, 0, 14, 0, 0, 12, 0], [-9, 0, 0, 14, 0, 11, 0], [-8, 0, 0, 0, 14, 10, 0],
            [-10, 12, 0, 0, 0, 0, 14], [-9, 1, 12, 0, 0, 0, 12], [-8, 0, 0, 12, 0, 1, 11], [-7, 0, 0, 1, 12, 1, 9],
        ],
    ];
    /// The same, with the taps of a sample around for all outputs.
    const COLUMNS: [[[i16; 8]; 7]; 5] = {
        let mut columns = [[[0; 8]; 7]; 5];
        let mut index = 0;
        while index < 5 * 8 * 7 {
            let (mode, out, around) = (index / 56, index / 7 % 8, index % 7);
            columns[mode][around][out] = TAPS[mode][out][around] as i16;
            index += 1;
        }
        columns
    };
    let taps = COLUMNS[mode.index()].map(i16x8::new);
    let bit_depth = out.bit_depth;
    for y in (0..out.height).step_by(2) {
        // On the left of the block: the corner, then a sample for each row.
        let mut left = [-1, 0, 1].map(|row| edges.left.at(y as isize + row) as i16);
        for x in (0..out.width).step_by(4) {
            let above: [i16; 4] = if y == 0 {
                std::array::from_fn(|i| edges.above.at((x + i) as isize) as i16)
            } else {
                let samples = &out.samples[(y - 1) * out.stride + x..][..4];
                std::array::from_fn(|i| samples[i].into() as i16)
            };
            let around = [left[0], above[0], above[1], above[2], above[3], left[1], left[2]];
            // The taps of a sample have a sum of 16, so 16 bits are enough.
            let mut sums = i16x8::splat(8);
            for (sample, taps) in around.into_iter().zip(taps) {
                sums += i16x8::splat(sample) * taps;
            }
            let mut samples = [S::default(); 8];
            S::store_clipped::<8>(sums >> 4, bit_depth, &mut samples);
            let (first, second) = samples.split_at(4);
            out.samples[y * out.stride + x..][..4].copy_from_slice(first);
            out.samples[(y + 1) * out.stride + x..][..4].copy_from_slice(second);
            left = [above[3], first[3].into() as i16, second[3].into() as i16];
        }
    }
}

/// Fills a block with the colours of a palette.
///
/// `indices` has the colour of each sample, with `indices_stride` between the rows.
pub fn predict_palette<S: Sample>(colours: &[S; 8], indices: &[u8], indices_stride: usize, out: &mut Target<'_, S>) {
    for (row, indices) in out.rows().zip(indices.chunks(indices_stride)) {
        for (out, index) in row.iter_mut().zip(indices) {
            *out = colours[usize::from(index & 7)];
        }
    }
}

/// Differences between the luma samples and their average, for each chroma sample of a block.
#[derive(Debug, Clone)]
pub struct LumaDetail([i16; 32 * 32]);

impl LumaDetail {
    /// `luma` starts at the first sample of the block. `width` and `height` are those of the chroma block, and `visible`
    /// has the columns and the rows of luma that exist. The last ones are repeated.
    pub fn new<S: Sample>(
        luma: &[S],
        stride: usize,
        (width, height): (usize, usize),
        visible: (usize, usize),
        is_subsampled: bool,
    ) -> Self {
        let shift = usize::from(is_subsampled);
        let (visible_width, visible_height) = (visible.0 >> shift, visible.1 >> shift);
        let mut values = [0; 32 * 32];
        let mut sum = 0;
        for (y, line) in values.chunks_exact_mut(32).take(height).enumerate() {
            let row = &luma[(y.min(visible_height - 1) << shift) * stride..];
            for (x, value) in line[..width].iter_mut().enumerate() {
                let x = x.min(visible_width - 1) << shift;
                let at = |position: usize| -> i32 { row[position].into() };
                let detail = if is_subsampled {
                    2 * (at(x) + at(x + 1) + at(x + stride) + at(x + stride + 1))
                } else {
                    8 * at(x)
                };
                *value = detail as i16;
                sum += detail;
            }
        }
        let average = round2(sum, (width * height).ilog2()) as i16;
        for line in values.chunks_exact_mut(32).take(height) {
            line[..width].iter_mut().for_each(|value| *value -= average);
        }
        Self(values)
    }

    /// Adds the detail of luma to a block. `alpha` is the scale, in 1/8.
    pub fn add<S: Sample>(&self, alpha: i32, out: &mut Target<'_, S>) {
        let bit_depth = out.bit_depth;
        for (row, detail) in out.rows().zip(self.0.chunks_exact(32)) {
            for (out, detail) in row.iter_mut().zip(detail) {
                let detail = round2_signed(alpha * i32::from(*detail), 6);
                *out = S::clip((*out).into() + detail, bit_depth);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STRIDE: usize = 160;

    /// Predicts a block of 16x16 with 32 samples above and on the left, in a frame with this gradient.
    fn predicted(by_column: i32, by_row: i32, run: impl Fn(&mut Edges<u16>, &mut Target<'_, u16>)) -> Vec<Vec<i32>> {
        let sample = |position: usize| {
            let (row, column) = ((position / STRIDE) as i32, (position % STRIDE) as i32);
            (400 + by_column * column + by_row * row) as u16
        };
        let mut samples: Vec<u16> = (0..STRIDE * 80).map(sample).collect();
        let position = 40 * STRIDE + 40;
        let mut edges = Edges::new(&samples, STRIDE, position, (16, 16), (32, 32), 10);
        let mut target = Target {
            samples: &mut samples[position..],
            stride: STRIDE,
            width: 16,
            height: 16,
            bit_depth: 10,
        };
        run(&mut edges, &mut target);
        let rows = samples[position..].chunks(STRIDE).take(16);
        rows.map(|row| row[..16].iter().map(|sample| i32::from(*sample)).collect())
            .collect()
    }

    /// A direction must continue a gradient that does not change along it.
    #[test]
    fn directions_continue_a_gradient() {
        let filter = EdgeFilter {
            is_smooth: false,
            visible: (64, 64),
        };
        for filter in [None, Some(filter)] {
            for (angle, by_column, by_row) in [(45, 3, 3), (135, 3, -3), (225, 3, 3), (90, 3, 0), (180, 0, 3)] {
                let out = predicted(by_column, by_row, |edges, out| {
                    predict_direction(angle, filter, edges, out)
                });
                for (row, column) in (0..15).flat_map(|row| (0..15).map(move |column| (row, column))) {
                    let expected = 400 + by_column * (40 + column) + by_row * (40 + row);
                    let actual = out[row as usize][column as usize];
                    assert!(
                        (actual - expected).abs() <= 2,
                        "{angle} {row} {column}: {actual} {expected}"
                    );
                }
            }
        }
    }

    #[test]
    fn flat_edges_give_a_flat_block() {
        let modes = [
            IntraMode::Dc,
            IntraMode::Smooth,
            IntraMode::SmoothVertical,
            IntraMode::Paeth,
        ];
        for mode in modes {
            let out = predicted(0, 0, |edges, out| predict(mode, edges, out));
            assert!(out.iter().flatten().all(|sample| *sample == 400), "{mode:?}");
        }
        for &mode in FilterIntraMode::ALL {
            let out = predicted(0, 0, |edges, out| predict_filter(mode, edges, out));
            assert!(out.iter().flatten().all(|sample| *sample == 400), "{mode:?}");
        }
    }

    #[test]
    fn missing_edges_give_the_middle_value() {
        let samples = [7u8; 64 * 64];
        let edges = Edges::new(&samples, 64, 0, (8, 8), (0, 0), 8);
        assert_eq!(
            (edges.above.at(-1), edges.above.at(0), edges.left.at(0)),
            (128, 127, 129)
        );
    }

    /// The formulas of the specification, for a sample.
    fn smooth_or_paeth<S: Sample>(
        mode: IntraMode,
        edges: &Edges<S>,
        size: (usize, usize),
        place: (usize, usize),
    ) -> i32 {
        let ((width, height), (x, y)) = (size, place);
        let (above, left) = (edges.above.at(x as isize), edges.left.at(y as isize));
        let (right, bottom) = (edges.above.at(width as isize - 1), edges.left.at(height as isize - 1));
        let (by_x, by_y) = (
            i32::from(smooth_weights(width)[x]),
            i32::from(smooth_weights(height)[y]),
        );
        let vertical = by_y * above + (256 - by_y) * bottom;
        let horizontal = by_x * left + (256 - by_x) * right;
        match mode {
            IntraMode::Smooth => round2(vertical + horizontal, 9),
            IntraMode::SmoothVertical => round2(vertical, 8),
            IntraMode::SmoothHorizontal => round2(horizontal, 8),
            _ => {
                let corner = edges.above.at(-1);
                let base = above + left - corner;
                // The first one of the closest.
                [left, above, corner]
                    .into_iter()
                    .min_by_key(|sample| (base - sample).abs())
                    .unwrap()
            }
        }
    }

    #[test]
    fn smooth_and_paeth_blocks_have_the_values_of_the_specification() {
        fn check<S: Sample>(bit_depth: u8) {
            let most = (1 << bit_depth) - 1;
            let mut number = 0x1234_5678u32;
            // Random samples, and only the smallest and the largest ones.
            for is_extreme in [false, true] {
                let samples: Vec<S> = (0..STRIDE * 80)
                    .map(|_| {
                        number = number.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                        let value = (number >> 12) as i32 & most;
                        S::clip(if is_extreme { value % 2 * most } else { value }, bit_depth)
                    })
                    .collect();
                let position = STRIDE + 8;
                for (width, height) in (2..7).flat_map(|x| (2..7).map(move |y| (1 << x, 1 << y))) {
                    let edges = Edges::new(&samples, STRIDE, position, (width, height), (width, height), bit_depth);
                    for mode in [
                        IntraMode::Smooth,
                        IntraMode::SmoothVertical,
                        IntraMode::SmoothHorizontal,
                        IntraMode::Paeth,
                    ] {
                        let mut out = samples.clone();
                        let mut target = Target {
                            samples: &mut out[position..],
                            stride: STRIDE,
                            width,
                            height,
                            bit_depth,
                        };
                        predict(mode, &edges, &mut target);
                        for (index, (out, sample)) in out.iter().zip(&samples).enumerate().skip(position) {
                            let (x, y) = ((index - position) % STRIDE, (index - position) / STRIDE);
                            let expected = if x < width && y < height {
                                smooth_or_paeth(mode, &edges, (width, height), (x, y))
                            } else {
                                (*sample).into()
                            };
                            assert_eq!((*out).into(), expected, "{mode:?} {width}x{height} {x} {y}");
                        }
                    }
                }
            }
        }
        check::<u8>(8);
        check::<u16>(10);
    }
}
