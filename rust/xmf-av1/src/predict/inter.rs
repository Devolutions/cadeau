//! Prediction from other frames: section 7.11.3.4 of the specification.

use std::ops::Range;

use super::{round2, MAX_BLOCK};
use crate::header::InterpFilter;
use crate::sample::Sample;
use crate::tables::filters::interpolation;

/// Samples that a filter needs before and after a position.
const BEFORE: usize = 3;
const AFTER: usize = 4;
const TAPS: usize = BEFORE + 1 + AFTER;

/// Fraction bits of the positions in a frame of another size.
const SCALED_BITS: u32 = 10;
/// The longest side of the samples that a block comes from: twice the one of the block, with the filter.
const MAX_SOURCE: usize = 2 * MAX_BLOCK + TAPS + 1;

/// A plane of a frame that is used for the prediction.
#[derive(Debug, Clone, Copy)]
pub struct ReferencePlane<'a, S> {
    pub samples: &'a [S],
    pub stride: usize,
    pub width: usize,
    pub height: usize,
}

/// Samples of another frame, with those around that the filters need.
#[derive(Debug, Clone, Copy)]
pub struct Source<'a, S> {
    samples: &'a [S],
    stride: usize,
}

impl<'a, S> Source<'a, S> {
    /// The rows, which can have more samples than asked.
    #[inline(always)]
    pub fn rows(&self) -> std::slice::Chunks<'a, S> {
        self.samples.chunks(self.stride)
    }
}

/// Memory for blocks that are not entirely inside of the reference.
#[derive(Debug, Clone)]
pub struct SourceBuffer<S>(Vec<S>);

impl<S: Sample> Default for SourceBuffer<S> {
    fn default() -> Self {
        Self(vec![S::default(); MAX_SOURCE * MAX_SOURCE])
    }
}

impl<'a, S: Sample> ReferencePlane<'a, S> {
    /// Returns the samples from `x` and `y`, for a block with this size, and those around for the filters.
    ///
    /// The edges of the plane are repeated outside of it.
    pub fn block(
        &self,
        x: i32,
        y: i32,
        (width, height): (usize, usize),
        buffer: &'a mut SourceBuffer<S>,
    ) -> Source<'a, S> {
        self.region(
            x - BEFORE as i32,
            y - BEFORE as i32,
            (width + TAPS - 1, height + TAPS - 1),
            buffer,
        )
    }

    /// Returns the samples from `x` and `y` for exactly this size.
    pub fn region(
        &self,
        x: i32,
        y: i32,
        (width, height): (usize, usize),
        buffer: &'a mut SourceBuffer<S>,
    ) -> Source<'a, S> {
        let is_inside = |start: i32, count: usize, end: usize| start >= 0 && start as usize + count <= end;
        if is_inside(x, width, self.width) && is_inside(y, height, self.height) {
            return Source {
                samples: &self.samples[y as usize * self.stride + x as usize..],
                stride: self.stride,
            };
        }

        // Columns of the block that are inside, and those before.
        let last_x = self.width as i32 - 1;
        let before = (-x).clamp(0, width as i32) as usize;
        let inside: Range<usize> = x.clamp(0, last_x + 1) as usize..(x + width as i32).clamp(0, last_x + 1) as usize;
        for (row, out) in (y..).zip(buffer.0.chunks_exact_mut(MAX_SOURCE).take(height)) {
            let row = row.clamp(0, self.height as i32 - 1) as usize;
            let line = &self.samples[row * self.stride..][..self.width];
            let out = &mut out[..width];
            let after = before + inside.len();
            out[..before].fill(line[0]);
            out[before..after].copy_from_slice(&line[inside.clone()]);
            out[after..].fill(line[self.width - 1]);
        }
        Source {
            samples: &buffer.0,
            stride: MAX_SOURCE,
        }
    }
}

/// Fraction of the position in 1/16 of a sample, and filters.
#[derive(Debug, Clone, Copy)]
pub struct Interpolation {
    pub x: usize,
    pub y: usize,
    pub horizontal: InterpFilter,
    pub vertical: InterpFilter,
}

/// Where a prediction goes: samples, or values with more precision when two predictions are blended.
pub trait Output<S>: Copy {
    /// Bits to remove after the vertical filter, whose taps are halved.
    const SHIFT: u32;

    /// Converts the result of the filters.
    fn new(value: i32, bit_depth: u8) -> Self;
}

impl<S: Sample> Output<S> for S {
    const SHIFT: u32 = 10;

    #[inline(always)]
    fn new(value: i32, bit_depth: u8) -> Self {
        S::clip(value, bit_depth)
    }
}

/// A prediction to blend with another one: 16 times the samples, minus [`Sample::PAIR_OFFSET`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(transparent)]
pub struct Half(pub i16);

impl<S: Sample> Output<S> for Half {
    const SHIFT: u32 = 6;

    #[inline(always)]
    fn new(value: i32, _bit_depth: u8) -> Self {
        Self((value - S::PAIR_OFFSET) as i16)
    }
}

#[inline(always)]
fn apply<T: Copy + Into<i32>>(taps: &[i8; TAPS], values: impl Iterator<Item = T>) -> i32 {
    taps.iter()
        .zip(values)
        .map(|(tap, value)| i32::from(*tap) * value.into())
        .sum()
}

/// Predicts a block from a frame that has the same size. `source` comes from [`ReferencePlane::block`].
pub fn predict<S: Sample, O: Output<S>>(
    source: Source<'_, S>,
    how: Interpolation,
    (width, height): (usize, usize),
    bit_depth: u8,
    out: &mut [O],
    out_stride: usize,
) {
    let horizontal = &interpolation(how.horizontal, width)[how.x];
    let vertical = &interpolation(how.vertical, height)[how.y];
    let mut lines = [[0i16; MAX_BLOCK]; MAX_BLOCK + TAPS - 1];
    let lines = &mut lines[..height + TAPS - 1];
    for (line, samples) in lines.iter_mut().zip(source.rows()) {
        for (value, samples) in line[..width].iter_mut().zip(samples.windows(TAPS)) {
            *value = round2(apply(horizontal, samples.iter().copied()), 2) as i16;
        }
    }
    for (out, lines) in out.chunks_mut(out_stride).zip(lines.windows(TAPS)) {
        for (column, out) in out[..width].iter_mut().enumerate() {
            let sum = apply(vertical, lines.iter().map(|line| line[column]));
            *out = O::new(round2(sum, O::SHIFT), bit_depth);
        }
    }
}

/// Position in a reference of another size, in 1/1024 of a sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScaledPosition {
    pub x: i32,
    pub y: i32,
    pub step_x: i32,
    pub step_y: i32,
}

/// Predicts a block from a frame that can have another size.
pub fn predict_scaled<S: Sample, O: Output<S>>(
    reference: &ReferencePlane<'_, S>,
    position: ScaledPosition,
    filters: (InterpFilter, InterpFilter),
    (width, height): (usize, usize),
    bit_depth: u8,
    buffer: &mut SourceBuffer<S>,
    out: &mut [O],
    out_stride: usize,
) {
    let one = (1 << SCALED_BITS) - 1;
    // Position from the first sample, and index of the filter.
    let split = |start: i32, step: i32, index: usize| {
        let position = ((start & one) + step * index as i32) as usize;
        (position >> SCALED_BITS, position >> 6 & 15)
    };
    let length = |start: i32, step: i32, count: usize| split(start, step, count - 1).0 + 1;
    let source_width = length(position.x, position.step_x, width);
    let source_height = length(position.y, position.step_y, height);
    let (x, y) = (position.x >> SCALED_BITS, position.y >> SCALED_BITS);
    let source = reference.block(x, y, (source_width, source_height), buffer);

    let horizontal = interpolation(filters.0, width);
    let vertical = interpolation(filters.1, height);
    let mut lines = [[0i16; MAX_BLOCK]; MAX_SOURCE];
    for (line, samples) in lines.iter_mut().zip(source.rows()).take(source_height + TAPS - 1) {
        for (column, value) in line[..width].iter_mut().enumerate() {
            let (first, fraction) = split(position.x, position.step_x, column);
            let samples = &samples[first..first + TAPS];
            *value = round2(apply(&horizontal[fraction], samples.iter().copied()), 2) as i16;
        }
    }
    for (row, out) in out.chunks_mut(out_stride).take(height).enumerate() {
        let (first, fraction) = split(position.y, position.step_y, row);
        let lines = &lines[first..first + TAPS];
        for (column, out) in out[..width].iter_mut().enumerate() {
            let sum = apply(&vertical[fraction], lines.iter().map(|line| line[column]));
            *out = O::new(round2(sum, O::SHIFT), bit_depth);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIDE: usize = 48;

    fn samples() -> Vec<u16> {
        (0..SIDE * SIDE).map(|i| (i * i * 31 % 1021) as u16).collect()
    }

    fn how(x: usize, y: usize) -> Interpolation {
        Interpolation {
            x,
            y,
            horizontal: InterpFilter::Sharp,
            vertical: InterpFilter::Regular,
        }
    }

    #[test]
    fn whole_positions_copy_the_samples_and_repeat_the_edges() {
        let samples = samples();
        let plane = ReferencePlane {
            samples: &samples,
            stride: SIDE,
            width: SIDE,
            height: SIDE,
        };
        let mut buffer = SourceBuffer::default();
        for (x, y) in [(4, 5), (-6, 3), (40, 44), (-300, 20), (12, 500), (60, -60)] {
            let source = plane.block(x, y, (16, 8), &mut buffer);
            let mut out = [0u16; 16 * 8];
            predict(source, how(0, 0), (16, 8), 10, &mut out, 16);
            let mut halves = [Half(0); 16 * 8];
            predict::<u16, _>(source, how(0, 0), (16, 8), 10, &mut halves, 16);
            for (index, (out, half)) in out.into_iter().zip(halves).enumerate() {
                let limit = |position: i32| position.clamp(0, SIDE as i32 - 1) as usize;
                let (row, column) = (limit(y + index as i32 / 16), limit(x + index as i32 % 16));
                assert_eq!(out, samples[row * SIDE + column]);
                assert_eq!(i32::from(half.0) + 8192, 16 * i32::from(out));
            }
        }
    }

    #[test]
    fn scaled_prediction_is_the_same_when_the_size_does_not_change() {
        let samples = samples();
        let plane = ReferencePlane {
            samples: &samples,
            stride: SIDE,
            width: SIDE,
            height: SIDE,
        };
        let mut buffer = SourceBuffer::default();
        for (x, y) in (0..16).map(|i| (i, 15 - i)) {
            for size in [(4, 8), (16, 4), (32, 32)] {
                let mut out = vec![0u16; size.0 * size.1];
                let source = plane.block(-2, 30, size, &mut buffer);
                predict(source, how(x, y), size, 10, &mut out, size.0);
                let position = ScaledPosition {
                    x: -2 * 1024 + 64 * x as i32 + 32,
                    y: 30 * 1024 + 64 * y as i32 + 32,
                    step_x: 1024,
                    step_y: 1024,
                };
                let filters = (InterpFilter::Sharp, InterpFilter::Regular);
                let mut scaled = vec![0u16; size.0 * size.1];
                predict_scaled(&plane, position, filters, size, 10, &mut buffer, &mut scaled, size.0);
                assert_eq!(out, scaled);
            }
        }
    }

    /// The offset of [`Half`] is only right if no value can overflow.
    #[test]
    fn halves_fit_in_16_bits() {
        for filter in InterpFilter::ALL {
            for (horizontal, vertical) in interpolation(filter, 8)
                .iter()
                .flat_map(|a| interpolation(filter, 8).iter().map(move |b| (a, b)))
            {
                let sum =
                    |taps: &[i8; 8], sign: i32| -> i32 { taps.iter().map(|tap| (i32::from(*tap) * sign).max(0)).sum() };
                let [plus, minus] = [1, -1].map(|sign| sum(horizontal, sign) * 1023 / 4);
                assert!(plus < 32768);
                let high = (sum(vertical, 1) * plus + sum(vertical, -1) * minus) / 64;
                let low = (sum(vertical, 1) * minus + sum(vertical, -1) * plus) / 64;
                assert!(high - 8192 < 32767 && low + 8192 < 32767, "{high} {low}");
            }
        }
    }
}
