//! Prediction from other frames: section 7.11.3.4 of the specification.

use std::ops::Range;

use wide::{i16x8, i32x4};

use super::{round2, MAX_BLOCK};
use crate::header::InterpFilter;
use crate::memory::{filled, OutOfMemory};
use crate::sample::Sample;
use crate::tables::filters::interpolation;
use crate::vector::{dot, interleave, pack};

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

impl<S: Sample> SourceBuffer<S> {
    pub fn new() -> Result<Self, OutOfMemory> {
        filled(S::default(), MAX_SOURCE * MAX_SOURCE).map(Self)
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

    /// What to remove from the values, so that they fit in 16 bits.
    const OFFSET: i32;

    /// Converts the result of the filters.
    fn new(value: i32, bit_depth: u8) -> Self;

    /// Writes the first `N` lanes, up to eight. [`Self::OFFSET`] is already removed.
    fn store<const N: usize>(values: i16x8, bit_depth: u8, out: &mut [Self]);

    /// Writes samples that no filter changes.
    fn copy(samples: &[S], out: &mut [Self]);
}

impl<S: Sample> Output<S> for S {
    const SHIFT: u32 = 10;
    const OFFSET: i32 = 0;

    #[inline(always)]
    fn new(value: i32, bit_depth: u8) -> Self {
        S::clip(value, bit_depth)
    }

    #[inline(always)]
    fn store<const N: usize>(values: i16x8, bit_depth: u8, out: &mut [Self]) {
        S::store_clipped::<N>(values, bit_depth, out);
    }

    #[inline(always)]
    fn copy(samples: &[S], out: &mut [Self]) {
        out.copy_from_slice(samples);
    }
}

/// A prediction to blend with another one: 16 times the samples, minus [`Sample::PAIR_OFFSET`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(transparent)]
pub struct Half(pub i16);

impl<S: Sample> Output<S> for Half {
    const SHIFT: u32 = 6;
    const OFFSET: i32 = S::PAIR_OFFSET;

    #[inline(always)]
    fn new(value: i32, _bit_depth: u8) -> Self {
        Self((value - S::PAIR_OFFSET) as i16)
    }

    #[inline(always)]
    fn store<const N: usize>(values: i16x8, _bit_depth: u8, out: &mut [Self]) {
        let lanes = values.to_array().map(Self);
        out[..N].copy_from_slice(&lanes[..N]);
    }

    #[inline(always)]
    fn copy(samples: &[S], out: &mut [Self]) {
        for (out, sample) in out.iter_mut().zip(samples) {
            let sample: i32 = (*sample).into();
            *out = Self((sample << 4) as i16 - S::PAIR_OFFSET as i16);
        }
    }
}

#[inline(always)]
fn apply<T: Copy + Into<i32>>(taps: &[i8; TAPS], values: impl Iterator<Item = T>) -> i32 {
    taps.iter()
        .zip(values)
        .map(|(tap, value)| i32::from(*tap) * value.into())
        .sum()
}

/// Memory between the horizontal filter and the vertical one.
#[derive(Debug, Clone)]
pub struct FilterMemory {
    lines: Vec<i16x8>,
    /// Each line and the next one, interleaved.
    pairs: Vec<[i16x8; 2]>,
}

impl FilterMemory {
    pub fn new() -> Result<Self, OutOfMemory> {
        const LINES: usize = MAX_BLOCK + TAPS - 1;
        Ok(Self {
            lines: filled(i16x8::ZERO, LINES)?,
            pairs: filled([i16x8::ZERO; 2], LINES - 1)?,
        })
    }
}

/// Predicts a block from a frame that has the same size. `source` comes from [`ReferencePlane::block`].
///
/// When the position has no fraction, [`copy`] is faster.
pub fn predict<S: Sample, O: Output<S>>(
    source: Source<'_, S>,
    how: Interpolation,
    size: (usize, usize),
    bit_depth: u8,
    memory: &mut FilterMemory,
    out: &mut [O],
    out_stride: usize,
) {
    match size.0 {
        2 => predict_strips::<S, O, 2>(source, how, size, bit_depth, memory, out, out_stride),
        4 => predict_strips::<S, O, 4>(source, how, size, bit_depth, memory, out, out_stride),
        _ => predict_strips::<S, O, 8>(source, how, size, bit_depth, memory, out, out_stride),
    }
}

/// Predicts from a position without fraction. `source` has exactly the samples of the block.
pub fn copy<S: Sample, O: Output<S>>(
    source: Source<'_, S>,
    (width, height): (usize, usize),
    out: &mut [O],
    out_stride: usize,
) {
    #[inline(always)]
    fn copy<S: Sample, O: Output<S>, const W: usize>(
        source: Source<'_, S>,
        height: usize,
        out: &mut [O],
        out_stride: usize,
    ) {
        for (out, samples) in out.chunks_mut(out_stride).zip(source.rows()).take(height) {
            O::copy(&samples[..W], &mut out[..W]);
        }
    }
    match width {
        2 => copy::<S, O, 2>(source, height, out, out_stride),
        4 => copy::<S, O, 4>(source, height, out, out_stride),
        8 => copy::<S, O, 8>(source, height, out, out_stride),
        16 => copy::<S, O, 16>(source, height, out, out_stride),
        32 => copy::<S, O, 32>(source, height, out, out_stride),
        64 => copy::<S, O, 64>(source, height, out, out_stride),
        _ => copy::<S, O, MAX_BLOCK>(source, height, out, out_stride),
    }
}

/// Predicts strips of `W` columns, one after the other.
fn predict_strips<S: Sample, O: Output<S>, const W: usize>(
    source: Source<'_, S>,
    how: Interpolation,
    (width, height): (usize, usize),
    bit_depth: u8,
    FilterMemory { lines, pairs }: &mut FilterMemory,
    out: &mut [O],
    out_stride: usize,
) {
    /// Bits that the horizontal filter removes.
    const FIRST_SHIFT: u32 = 2;

    let horizontal = &interpolation(how.horizontal, width)[how.x];
    let vertical = &interpolation(how.vertical, height)[how.y];
    let row_count = height + TAPS - 1;
    for column in (0..width).step_by(W) {
        let rows = source.rows().map(|samples| &samples[column..]);
        let out = out.chunks_mut(out_stride).map(|out| &mut out[column..]);
        if how.y == 0 {
            // The vertical filter would only multiply by 64.
            let lines = &mut lines[..height];
            filter_rows(rows.skip(BEFORE), horizontal, FIRST_SHIFT, lines);
            let shift = (O::SHIFT - 6) as i32;
            let round = i16x8::splat(((1 << shift) >> 1) - O::OFFSET as i16);
            for (out, line) in out.zip(lines) {
                O::store::<W>((*line + round) >> shift, bit_depth, out);
            }
            continue;
        }
        let shift = if how.x == 0 {
            // The horizontal filter would only multiply by 64.
            for (line, samples) in lines[..row_count].iter_mut().zip(rows) {
                *line = S::load(&samples[BEFORE..]);
            }
            O::SHIFT + FIRST_SHIFT - 6
        } else {
            filter_rows(rows, horizontal, FIRST_SHIFT, &mut lines[..row_count]);
            O::SHIFT
        };
        let store = |values, out: &mut [O]| O::store::<W>(values, bit_depth, out);
        let out = out.take(height);
        let lines = &lines[..row_count];
        if how.x == 0 && !S::HAS_WIDE_SUMS {
            filter_columns(lines, vertical, (shift, O::OFFSET), out, store);
        } else {
            let pairs = &mut pairs[..row_count - 1];
            for (pair, lines) in pairs.iter_mut().zip(lines.windows(2)) {
                *pair = interleave(lines[0], lines[1]);
            }
            filter_pairs(pairs, vertical, (shift, O::OFFSET), out, store);
        }
    }
}

/// Number of taps in the middle that are used: 4, 6 or 8.
#[inline(always)]
fn tap_count(taps: &[i8; TAPS]) -> usize {
    match taps {
        [0, 0, .., 0, 0] => 4,
        [0, .., 0] => 6,
        _ => 8,
    }
}

/// Sum of the products with the `N` taps in the middle, rounded. The sum must have 16 bits.
#[inline(always)]
fn convolve<const N: usize>(values: impl Fn(usize) -> i16x8, taps: &[i8; TAPS], (shift, offset): (u32, i32)) -> i16x8 {
    let first = (TAPS - N) / 2;
    let mut sums = i16x8::splat((((1 << shift) >> 1) - (offset << shift)) as i16);
    for index in first..first + N {
        sums += values(index) * i16x8::splat(taps[index].into());
    }
    sums >> shift as i32
}

/// [`convolve`] for larger sums. `pairs` returns the values of a tap, interleaved with those of the next one.
#[inline(always)]
fn convolve_pairs<const N: usize>(
    pairs: impl Fn(usize) -> [i16x8; 2],
    taps: &[i8; TAPS],
    (shift, offset): (u32, i32),
) -> i16x8 {
    let first = (TAPS - N) / 2;
    let [mut low, mut high] = [i32x4::splat(((1 << shift) >> 1) - (offset << shift)); 2];
    for index in (first..first + N).step_by(2) {
        let products = dot(pairs(index), taps[index].into(), taps[index + 1].into());
        low += products[0];
        high += products[1];
    }
    pack([low >> shift as i32, high >> shift as i32])
}

/// The horizontal filter, for eight samples of each row.
#[inline(always)]
fn filter_rows<'a, S: Sample>(rows: impl Iterator<Item = &'a [S]>, taps: &[i8; TAPS], shift: u32, lines: &mut [i16x8]) {
    #[inline(always)]
    fn filter<'a, S: Sample, const N: usize>(
        rows: impl Iterator<Item = &'a [S]>,
        taps: &[i8; TAPS],
        shift: u32,
        lines: &mut [i16x8],
    ) {
        for (line, samples) in lines.iter_mut().zip(rows) {
            let values = |index: usize| S::load(&samples[index..]);
            *line = if S::HAS_WIDE_SUMS {
                convolve_pairs::<N>(|index| interleave(values(index), values(index + 1)), taps, (shift, 0))
            } else {
                convolve::<N>(values, taps, (shift, 0))
            };
        }
    }
    match tap_count(taps) {
        4 => filter::<S, 4>(rows, taps, shift, lines),
        6 => filter::<S, 6>(rows, taps, shift, lines),
        _ => filter::<S, 8>(rows, taps, shift, lines),
    }
}

/// The vertical filter. It gives each row of eight values to `store`, with its output.
#[inline(always)]
fn filter_columns<'a, O: 'a>(
    lines: &[i16x8],
    taps: &[i8; TAPS],
    scale: (u32, i32),
    out: impl Iterator<Item = &'a mut [O]>,
    store: impl Fn(i16x8, &mut [O]),
) {
    let rows = out.zip(lines.windows(TAPS));
    match tap_count(taps) {
        4 => rows.for_each(|(out, lines)| store(convolve::<4>(|index| lines[index], taps, scale), out)),
        6 => rows.for_each(|(out, lines)| store(convolve::<6>(|index| lines[index], taps, scale), out)),
        _ => rows.for_each(|(out, lines)| store(convolve::<8>(|index| lines[index], taps, scale), out)),
    }
}

/// [`filter_columns`] for larger sums. `pairs` has each line and the next one.
#[inline(always)]
fn filter_pairs<'a, O: 'a>(
    pairs: &[[i16x8; 2]],
    taps: &[i8; TAPS],
    scale: (u32, i32),
    out: impl Iterator<Item = &'a mut [O]>,
    store: impl Fn(i16x8, &mut [O]),
) {
    let rows = out.zip(pairs.windows(TAPS - 1));
    match tap_count(taps) {
        4 => rows.for_each(|(out, pairs)| store(convolve_pairs::<4>(|index| pairs[index], taps, scale), out)),
        6 => rows.for_each(|(out, pairs)| store(convolve_pairs::<6>(|index| pairs[index], taps, scale), out)),
        _ => rows.for_each(|(out, pairs)| store(convolve_pairs::<8>(|index| pairs[index], taps, scale), out)),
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
        let mut buffer = SourceBuffer::new().unwrap();
        let mut memory = FilterMemory::new().unwrap();
        for (x, y) in [(4, 5), (-6, 3), (40, 44), (-300, 20), (12, 500), (60, -60)] {
            let source = plane.block(x, y, (16, 8), &mut buffer);
            let mut out = [0u16; 16 * 8];
            predict(source, how(0, 0), (16, 8), 10, &mut memory, &mut out, 16);
            let mut halves = [Half(0); 16 * 8];
            predict::<u16, _>(source, how(0, 0), (16, 8), 10, &mut memory, &mut halves, 16);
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
        let mut buffer = SourceBuffer::new().unwrap();
        let mut memory = FilterMemory::new().unwrap();
        for (x, y) in (0..16).map(|i| (i, 15 - i)) {
            for size in [(4, 8), (16, 4), (32, 32)] {
                let mut out = vec![0u16; size.0 * size.1];
                let source = plane.block(-2, 30, size, &mut buffer);
                predict(source, how(x, y), size, 10, &mut memory, &mut out, size.0);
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

    /// All the shortcuts of [`predict`] give the values of the specification.
    #[test]
    fn predictions_have_the_values_of_the_specification() {
        fn check<S: Sample>(plane: &ReferencePlane<'_, S>, bit_depth: u8) {
            let mut buffer = SourceBuffer::new().unwrap();
            let mut memory = FilterMemory::new().unwrap();
            for filter in InterpFilter::ALL {
                for (width, height) in [(2, 2), (4, 8), (8, 4), (16, 16), (32, 8)] {
                    for (x, y) in (0..16).flat_map(|x| (0..16).map(move |y| (x, y))) {
                        let how = Interpolation {
                            x,
                            y,
                            horizontal: filter,
                            vertical: filter,
                        };
                        let source = plane.block(5, 6, (width, height), &mut buffer);
                        let mut out = vec![S::default(); width * height];
                        predict(source, how, (width, height), bit_depth, &mut memory, &mut out, width);
                        let mut halves = vec![Half(0); width * height];
                        predict::<S, _>(source, how, (width, height), bit_depth, &mut memory, &mut halves, width);

                        let horizontal = &interpolation(filter, width)[x];
                        let vertical = &interpolation(filter, height)[y];
                        for index in 0..width * height {
                            let (row, column) = (3 + index / width, 2 + index % width);
                            let line = |tap: usize| {
                                let samples = &plane.samples[(row + tap) * plane.stride + column..];
                                round2(apply(horizontal, samples[..TAPS].iter().copied()), 2)
                            };
                            let sum = apply(vertical, (0..TAPS).map(line));
                            assert!(out[index] == S::clip(round2(sum, 10), bit_depth), "{how:?} {index}");
                            assert_eq!(
                                i32::from(halves[index].0),
                                round2(sum, 6) - S::PAIR_OFFSET,
                                "{how:?} {index}"
                            );
                        }
                    }
                }
            }
        }

        let words: Vec<u16> = samples()
            .iter()
            .map(|sample| if sample % 5 == 0 { 1023 } else { sample % 1024 })
            .collect();
        check(
            &ReferencePlane {
                samples: &words,
                stride: SIDE,
                width: SIDE,
                height: SIDE,
            },
            10,
        );
        let bytes: Vec<u8> = samples()
            .iter()
            .map(|sample| if sample % 5 == 0 { 255 } else { *sample as u8 })
            .collect();
        check(
            &ReferencePlane {
                samples: &bytes,
                stride: SIDE,
                width: SIDE,
                height: SIDE,
            },
            8,
        );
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
