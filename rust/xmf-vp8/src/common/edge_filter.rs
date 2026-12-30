//! Filters for the edges between blocks, on 16 positions along an edge at once.

use bytemuck::cast;
use wide::{i16x16, i16x8, i8x16, u16x8, u8x16};

use crate::common::frame::PlaneBuffer;
use crate::common::rows::{load_row, read_row, write_row};

/// The four samples on each side of an edge, from the farthest one before it to the farthest one after it.
///
/// Each vector has the samples at one distance, for 16 positions along the edge.
type Samples = [u8x16; 8];

/// Limits that decide which samples are filtered. All lanes of each vector are the same.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Limits {
    /// Limit of the step across an edge between macroblocks.
    mb_edge: u8x16,
    /// Limit of the step across an edge inside a macroblock.
    block_edge: u8x16,
    /// Limit of the steps on each side of the edge.
    interior: u8x16,
    /// Above this step on one side of the edge, only the closest samples change.
    high_variance: u8x16,
}

impl Limits {
    pub(crate) fn new(level: u8, sharpness: u8, is_key_frame: bool) -> Self {
        let mut interior = level >> (u8::from(sharpness > 0) + u8::from(sharpness > 4));
        if sharpness > 0 {
            interior = interior.min(9 - sharpness);
        }
        let interior = interior.max(1);
        let high_variance = match (level, is_key_frame) {
            (40.., true) | (20..=39, false) => 2,
            (40.., false) => 3,
            (15.., _) => 1,
            _ => 0,
        };
        Self {
            mb_edge: u8x16::splat(2 * (level + 2) + interior),
            block_edge: u8x16::splat(2 * level + interior),
            interior: u8x16::splat(interior),
            high_variance: u8x16::splat(high_variance),
        }
    }
}

/// How to filter an edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EdgeFilter {
    /// Edge between macroblocks, with the normal filter.
    Macroblock,
    /// Edge inside a macroblock, with the normal filter.
    Block,
    /// Edge between macroblocks, with the simple filter.
    SimpleMacroblock,
    /// Edge inside a macroblock, with the simple filter.
    SimpleBlock,
}

impl EdgeFilter {
    /// Returns whether some samples changed.
    ///
    /// Always inline, so that the samples stay in registers.
    #[allow(clippy::inline_always)] // Much faster.
    #[inline(always)]
    fn apply(self, samples: &mut Samples, limits: &Limits) -> bool {
        match self {
            Self::Macroblock => filter_mb_edge(samples, limits),
            Self::Block => filter_block_edge(samples, limits),
            Self::SimpleMacroblock => filter_simple(samples, limits.mb_edge),
            Self::SimpleBlock => filter_simple(samples, limits.block_edge),
        }
    }

    /// Filters 16 rows of a plane, across the vertical edge on the left of `position`.
    #[inline]
    pub(crate) fn filter_vertical(self, plane: &mut PlaneBuffer, position: usize, limits: &Limits) {
        let stride = plane.stride;
        let start = position - 4;
        let rows = core::array::from_fn(|i| read_two_rows(&plane.data, start + 2 * i * stride, stride));
        let mut samples = rows_to_samples(rows);
        if are_flat(&samples) {
            return;
        }
        if self.apply(&mut samples, limits) {
            for (i, rows) in samples_to_rows(samples).into_iter().enumerate() {
                write_two_rows(&mut plane.data, start + 2 * i * stride, stride, rows);
            }
        }
    }

    /// Filters the vertical edges of a luma macroblock: with `self` inside it, and with `left_edge` on its left.
    ///
    /// This is faster than one edge after the other, which would read samples just after a part of them was written.
    pub(crate) fn filter_macroblock_vertical(
        self,
        left_edge: Option<Self>,
        plane: &mut PlaneBuffer,
        position: usize,
        limits: &Limits,
    ) {
        /// Number of columns on the left of the macroblock.
        const LEFT: usize = 4;

        let stride = plane.stride;
        let rows = core::array::from_fn(|y| load_row::<16>(&plane.data, position + y * stride));
        let mut columns = [u8x16::ZERO; LEFT + 16];
        columns[LEFT..].copy_from_slice(&transpose(rows));
        let mut has_changed = false;
        if let Some(left_edge) = left_edge {
            columns[..LEFT].copy_from_slice(&read_4_columns(|y| (&plane.data, position - LEFT + y * stride)));
            has_changed = left_edge.apply_unless_flat(&mut columns, 0, limits);
        }
        for first in [4, 8, 12] {
            has_changed |= self.apply_unless_flat(&mut columns, first, limits);
        }
        if !has_changed {
            return;
        }

        let [l0, l1, l2, l3, inside @ ..] = columns;
        for (y, row) in transpose(inside).iter().enumerate() {
            write_row(&mut plane.data, position + y * stride, row.as_array_ref());
        }
        if left_edge.is_some() {
            for (y, row) in columns_to_rows([l0, l1, l2, l3]).iter().enumerate() {
                write_row(&mut plane.data, position - LEFT + y * stride, row);
            }
        }
    }

    /// Filters the edge in the middle of 8 columns. Returns whether some samples changed.
    #[allow(clippy::inline_always)] // See `apply`.
    #[inline(always)]
    fn apply_unless_flat(self, columns: &mut [u8x16], first: usize, limits: &Limits) -> bool {
        let columns = &mut columns[first..first + 8];
        let mut samples: Samples = core::array::from_fn(|i| columns[i]);
        if are_flat(&samples) || !self.apply(&mut samples, limits) {
            return false;
        }
        columns.copy_from_slice(&samples);
        true
    }

    /// Same as [`filter_macroblock_vertical`](Self::filter_macroblock_vertical) for the chroma planes, which are alike.
    pub(crate) fn filter_macroblock_vertical_chroma(
        self,
        left_edge: Option<Self>,
        planes: &mut [PlaneBuffer; 2],
        position: usize,
        limits: &Limits,
    ) {
        const LEFT: usize = 4;

        let stride = planes[0].stride;
        let start = |i: usize| position + 2 * (i % 4) * stride;
        let rows = core::array::from_fn(|i| read_two_rows(&planes[i / 4].data, start(i), stride));
        let mut columns = [u8x16::ZERO; LEFT + 8];
        columns[LEFT..].copy_from_slice(&rows_to_samples(rows));
        let mut has_changed = false;
        if let Some(left_edge) = left_edge {
            let left = read_4_columns(|y| (&planes[y / 8].data, position - LEFT + y % 8 * stride));
            columns[..LEFT].copy_from_slice(&left);
            has_changed = left_edge.apply_unless_flat(&mut columns, 0, limits);
        }
        has_changed |= self.apply_unless_flat(&mut columns, LEFT, limits);
        if !has_changed {
            return;
        }

        let [l0, l1, l2, l3, inside @ ..] = columns;
        for (i, rows) in samples_to_rows(inside).into_iter().enumerate() {
            write_two_rows(&mut planes[i / 4].data, start(i), stride, rows);
        }
        if left_edge.is_some() {
            for (y, row) in columns_to_rows([l0, l1, l2, l3]).iter().enumerate() {
                write_row(&mut planes[y / 8].data, position - LEFT + y % 8 * stride, row);
            }
        }
    }

    /// Same as [`filter_vertical`](Self::filter_vertical) for 8 rows of the two chroma planes, which are alike.
    #[inline]
    pub(crate) fn filter_vertical_chroma(self, planes: &mut [PlaneBuffer; 2], position: usize, limits: &Limits) {
        let stride = planes[0].stride;
        let start = position - 4;
        let rows = core::array::from_fn(|i| read_two_rows(&planes[i / 4].data, start + 2 * (i % 4) * stride, stride));
        let mut samples = rows_to_samples(rows);
        if are_flat(&samples) {
            return;
        }
        if self.apply(&mut samples, limits) {
            for (i, rows) in samples_to_rows(samples).into_iter().enumerate() {
                write_two_rows(&mut planes[i / 4].data, start + 2 * (i % 4) * stride, stride, rows);
            }
        }
    }

    /// Filters 16 columns of a plane, across the horizontal edge above `position`.
    #[inline]
    pub(crate) fn filter_horizontal(self, plane: &mut PlaneBuffer, position: usize, limits: &Limits) {
        let stride = plane.stride;
        let start = position - 4 * stride;
        let mut samples: Samples = core::array::from_fn(|i| load_row::<16>(&plane.data, start + i * stride));
        if are_flat(&samples) {
            return;
        }
        if self.apply(&mut samples, limits) {
            // The farthest samples never change.
            for i in 1..7 {
                write_row(&mut plane.data, start + i * stride, samples[i].as_array_ref());
            }
        }
    }

    /// Same as [`filter_horizontal`](Self::filter_horizontal) for 8 columns of the two chroma planes, which are alike.
    #[inline]
    pub(crate) fn filter_horizontal_chroma(self, planes: &mut [PlaneBuffer; 2], position: usize, limits: &Limits) {
        let stride = planes[0].stride;
        let start = position - 4 * stride;
        let mut samples: Samples = core::array::from_fn(|i| {
            let row = |plane: &PlaneBuffer| u64::from_ne_bytes(read_row(&plane.data, start + i * stride));
            cast([row(&planes[0]), row(&planes[1])])
        });
        if are_flat(&samples) {
            return;
        }
        if self.apply(&mut samples, limits) {
            for i in 1..7 {
                let [first, second]: [[u8; 8]; 2] = cast(samples[i]);
                write_row(&mut planes[0].data, start + i * stride, &first);
                write_row(&mut planes[1].data, start + i * stride, &second);
            }
        }
    }
}

/// Below this level, [`EdgeFilter::Macroblock`] does not change the edge on the left of `position`. The sharpness is zero.
#[inline]
pub(crate) fn min_level_of_vertical_edge(plane: &PlaneBuffer, position: usize) -> u8 {
    let (start, stride) = (position - 4, plane.stride);
    let rows = core::array::from_fn(|i| read_two_rows(&plane.data, start + 2 * i * stride, stride));
    min_level(&rows_to_samples(rows))
}

/// Same as [`min_level_of_vertical_edge`] for the edge above `position`.
#[inline]
pub(crate) fn min_level_of_horizontal_edge(plane: &PlaneBuffer, position: usize) -> u8 {
    let (start, stride) = (position - 4 * plane.stride, plane.stride);
    min_level(&core::array::from_fn(|i| {
        load_row::<16>(&plane.data, start + i * stride)
    }))
}

/// See [`min_level_of_vertical_edge`]. This can be less than the first level that changes samples.
#[inline]
fn min_level(&[p3, p2, p1, p0, q0, q1, q2, q3]: &Samples) -> u8 {
    // The largest value of the filter that rounding changes to zero for all samples, whatever the variance.
    const NEGLIGIBLE: i8 = 2;

    let largest_step = [(p3, p2), (p2, p1), (p1, p0), (q0, q1), (q1, q2), (q2, q3)]
        .into_iter()
        .fold(u8x16::ZERO, |largest, (a, b)| largest.max(abs_diff(a, b)));
    // See `is_edge_flat`. This is at most 3 times the level, plus 4.
    let step = abs_diff(p0, q0);
    let step = step
        .saturating_add(step)
        .saturating_add(shift_right(abs_diff(p1, q1), 1))
        .saturating_sub(u8x16::splat(4));
    let third = shift_right(step, 2) + shift_right(step, 4) + shift_right(step, 6);

    let [p1, p0, q0, q1] = [p1, p0, q0, q1].map(to_signed);
    let value = add_step(p1.saturating_sub(q1), p0, q0);
    let is_unchanged = is_at_most(
        cast(value + i8x16::splat(NEGLIGIBLE)),
        u8x16::splat(2 * NEGLIGIBLE as u8),
    );
    let levels = largest_step.max(third) | is_unchanged;
    levels.to_array().into_iter().fold(u8::MAX, u8::min)
}

/// Whether the two samples on each side of the edge are the same, at each position. If so, no filter changes them.
///
/// This is common on screens, and faster than the filters.
#[inline]
fn are_flat(&[_, _, p1, p0, q0, q1, _, _]: &Samples) -> bool {
    let [low, high]: [u64; 2] = cast((p1 ^ p0) | (p0 ^ q0) | (q0 ^ q1));
    low | high == 0
}

/// Reads 8 samples of two rows.
#[inline]
fn read_two_rows(data: &[u8], position: usize, stride: usize) -> u8x16 {
    // As integers, which the compiler puts in a vector without going through the memory.
    cast([position, position + stride].map(|position| u64::from_ne_bytes(read_row(data, position))))
}

#[inline]
fn write_two_rows(data: &mut [u8], position: usize, stride: usize, rows: u8x16) {
    let [first, second]: [[u8; 8]; 2] = cast(rows);
    write_row(data, position, &first);
    write_row(data, position + stride, &second);
}

/// Transposes 16 rows of 8 samples.
#[inline]
fn rows_to_samples(rows: [u8x16; 8]) -> Samples {
    // Each round moves the index of the row by one bit to the end of the position of the samples.
    interleave(interleave(interleave(interleave(rows))))
}

/// Inverse of [`rows_to_samples`].
#[inline]
fn samples_to_rows(samples: Samples) -> [u8x16; 8] {
    interleave(interleave(interleave(samples)))
}

/// Transposes 16 rows of 16 samples.
#[inline]
fn transpose(rows: [u8x16; 16]) -> [u8x16; 16] {
    let half = |merge: fn(u8x16, u8x16) -> u8x16| {
        interleave(interleave(interleave(core::array::from_fn(|i| {
            merge(rows[i], rows[i + 8])
        }))))
    };
    let ([c0, c1, c2, c3, c4, c5, c6, c7], [c8, c9, c10, c11, c12, c13, c14, c15]) =
        (half(u8x16::unpack_low), half(u8x16::unpack_high));
    [c0, c1, c2, c3, c4, c5, c6, c7, c8, c9, c10, c11, c12, c13, c14, c15]
}

/// Reads 4 samples of 16 rows, and transposes them. `row` returns where each row starts.
#[inline]
fn read_4_columns<'a>(row: impl Fn(usize) -> (&'a [u8], usize)) -> [u8x16; 4] {
    // As integers, see `read_two_rows`.
    let rows = core::array::from_fn(|i| {
        cast([0, 1, 2, 3].map(|y| {
            let (data, position) = row(4 * i + y);
            u32::from_ne_bytes(read_row(data, position))
        }))
    });
    interleave_4(interleave_4(interleave_4(interleave_4(rows))))
}

/// Transposes 4 columns back to 16 rows.
#[inline]
fn columns_to_rows(columns: [u8x16; 4]) -> [[u8; 4]; 16] {
    cast(interleave_4(interleave_4(columns)))
}

/// Same as [`interleave`] for 4 vectors: two rounds change 4 columns to 16 rows, and four rounds do the inverse.
#[inline]
fn interleave_4(v: [u8x16; 4]) -> [u8x16; 4] {
    let (low, high) = (u8x16::unpack_low, u8x16::unpack_high);
    [low(v[0], v[2]), high(v[0], v[2]), low(v[1], v[3]), high(v[1], v[3])]
}

/// Alternates the 64 samples of the first half with those of the second half.
#[inline]
fn interleave(v: Samples) -> Samples {
    let (low, high) = (u8x16::unpack_low, u8x16::unpack_high);
    [
        low(v[0], v[4]),
        high(v[0], v[4]),
        low(v[1], v[5]),
        high(v[1], v[5]),
        low(v[2], v[6]),
        high(v[2], v[6]),
        low(v[3], v[7]),
        high(v[3], v[7]),
    ]
}

/// Changes samples to signed values around zero.
#[inline]
fn to_signed(samples: u8x16) -> i8x16 {
    cast(samples ^ u8x16::splat(0x80))
}

#[inline]
fn to_samples(values: i8x16) -> u8x16 {
    cast::<i8x16, u8x16>(values) ^ u8x16::splat(0x80)
}

#[inline]
fn abs_diff(a: u8x16, b: u8x16) -> u8x16 {
    a.saturating_sub(b) | b.saturating_sub(a)
}

/// Shifts to the right, without the bits of the neighbors.
#[inline]
fn shift_right(values: u8x16, bits: u32) -> u8x16 {
    cast::<u16x8, u8x16>(cast::<u8x16, u16x8>(values) >> bits) & u8x16::splat(0xff >> bits)
}

/// Shifts to the right, with copies of the sign.
#[inline]
fn shift_right_signed(values: i8x16, bits: u32) -> i8x16 {
    cast::<u8x16, i8x16>(shift_right(to_samples(values), bits)) - i8x16::splat((0x80u8 >> bits) as i8)
}

/// All bits set where `values` is at most `limit`, and no bits elsewhere.
#[inline]
fn is_at_most(values: u8x16, limit: u8x16) -> u8x16 {
    values.saturating_sub(limit).cmp_eq(u8x16::ZERO)
}

/// Where the step across the edge is small enough to be an artifact.
#[inline]
fn is_edge_flat(&[_, _, p1, p0, q0, q1, _, _]: &Samples, limit: u8x16) -> u8x16 {
    let step = abs_diff(p0, q0);
    // Saturation is above all limits.
    let step = step
        .saturating_add(step)
        .saturating_add(shift_right(abs_diff(p1, q1), 1));
    is_at_most(step, limit)
}

/// Where to filter with the normal filter, and where the variance is high.
#[inline]
fn masks(samples: &Samples, edge_limit: u8x16, limits: &Limits) -> (i8x16, i8x16) {
    let &[p3, p2, p1, p0, q0, q1, q2, q3] = samples;
    let inner = abs_diff(p1, p0).max(abs_diff(q1, q0));
    let outer = abs_diff(p3, p2)
        .max(abs_diff(p2, p1))
        .max(abs_diff(q2, q1))
        .max(abs_diff(q3, q2));
    let mask = is_at_most(inner.max(outer), limits.interior) & is_edge_flat(samples, edge_limit);
    let is_low = is_at_most(inner, limits.high_variance);
    (cast(mask), cast(is_low ^ u8x16::splat(0xff)))
}

/// Adds three times the step from `p0` to `q0`.
#[inline]
fn add_step(base: i8x16, p0: i8x16, q0: i8x16) -> i8x16 {
    let step = q0.saturating_sub(p0);
    base.saturating_add(step).saturating_add(step).saturating_add(step)
}

/// Changes the closest samples. Returns what is subtracted from the one after the edge.
#[inline]
fn filter_closest(samples: &mut Samples, p0: i8x16, q0: i8x16, value: i8x16) -> i8x16 {
    let step = shift_right_signed(value.saturating_add(i8x16::splat(4)), 3);
    samples[4] = to_samples(q0.saturating_sub(step));
    let other_step = shift_right_signed(value.saturating_add(i8x16::splat(3)), 3);
    samples[3] = to_samples(p0.saturating_add(other_step));
    step
}

/// Whether no lane is set. The lanes must be 0 or 255.
#[inline]
fn is_empty(mask: u8x16) -> bool {
    #[cfg(any(target_feature = "sse2", target_feature = "simd128", target_feature = "neon"))]
    let is_empty = mask.none();
    // Without vector instructions, `wide` 0.7.33 ignores the last lane of each half.
    #[cfg(not(any(target_feature = "sse2", target_feature = "simd128", target_feature = "neon")))]
    let is_empty = cast::<u8x16, u128>(mask) == 0;
    is_empty
}

fn filter_simple(samples: &mut Samples, limit: u8x16) -> bool {
    let mask = is_edge_flat(samples, limit);
    if is_empty(mask) {
        return false;
    }
    let [p1, p0, q0, q1] = [2, 3, 4, 5].map(|i| to_signed(samples[i]));
    let value = add_step(p1.saturating_sub(q1), p0, q0) & cast::<u8x16, i8x16>(mask);
    filter_closest(samples, p0, q0, value);
    true
}

#[allow(clippy::inline_always)] // See `EdgeFilter::apply`.
#[inline(always)]
fn filter_block_edge(samples: &mut Samples, limits: &Limits) -> bool {
    let (mask, is_high) = masks(samples, limits.block_edge, limits);
    if is_empty(cast(mask)) {
        return false;
    }
    let [p1, p0, q0, q1] = [2, 3, 4, 5].map(|i| to_signed(samples[i]));
    let value = add_step(p1.saturating_sub(q1) & is_high, p0, q0) & mask;
    let step = filter_closest(samples, p0, q0, value);
    let step = shift_right_signed(step + i8x16::splat(1), 1);
    let step = step & (is_high ^ i8x16::splat(-1));
    samples[5] = to_samples(q1.saturating_sub(step));
    samples[2] = to_samples(p1.saturating_add(step));
    true
}

#[allow(clippy::inline_always)] // See `EdgeFilter::apply`.
#[inline(always)]
fn filter_mb_edge(samples: &mut Samples, limits: &Limits) -> bool {
    let (mask, is_high) = masks(samples, limits.mb_edge, limits);
    if is_empty(cast(mask)) {
        return false;
    }
    let [p2, p1, p0, q0, q1, q2] = [1, 2, 3, 4, 5, 6].map(|i| to_signed(samples[i]));
    let value = add_step(p1.saturating_sub(q1), p0, q0) & mask;

    // Where the variance is high, only the closest samples change.
    filter_closest(samples, p0, q0, value & is_high);
    let [p0, q0] = [3, 4].map(|i| to_signed(samples[i]));

    // Elsewhere, about 3/7, 2/7 and 1/7 of the step.
    let halves: [i16x8; 2] = cast(i16x16::from_i8x16(value & (is_high ^ i8x16::splat(-1))));
    let ninths = halves.map(|half| half * i16x8::splat(9));
    let mut sums = [i16x8::splat(63); 2];
    let mut next_step = || {
        for (sum, ninth) in sums.iter_mut().zip(ninths) {
            *sum += ninth;
        }
        i8x16::from_i16x16_saturate(cast(sums.map(|sum| sum >> 7)))
    };
    for (i, (p, q)) in [(p2, q2), (p1, q1), (p0, q0)].into_iter().enumerate() {
        let step = next_step();
        samples[1 + i] = to_samples(p.saturating_add(step));
        samples[6 - i] = to_samples(q.saturating_sub(step));
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILTERS: [EdgeFilter; 4] = [
        EdgeFilter::Macroblock,
        EdgeFilter::Block,
        EdgeFilter::SimpleMacroblock,
        EdgeFilter::SimpleBlock,
    ];

    /// The filters for one position along the edge, with integers that cannot overflow.
    fn filter_one(filter: EdgeFilter, samples: [u8; 8], limits: &Limits) -> [u8; 8] {
        let limit = |limit: u8x16| i32::from(limit.as_array_ref()[0]);
        let edge_limit = match filter {
            EdgeFilter::Macroblock | EdgeFilter::SimpleMacroblock => limit(limits.mb_edge),
            EdgeFilter::Block | EdgeFilter::SimpleBlock => limit(limits.block_edge),
        };
        let is_simple = matches!(filter, EdgeFilter::SimpleMacroblock | EdgeFilter::SimpleBlock);
        let clamp = |value: i32| value.clamp(-128, 127);
        let mut s = samples.map(|sample| i32::from(sample) - 128);
        let step = |a: usize, b: usize| (s[a] - s[b]).abs();

        let is_edge_flat = step(3, 4) * 2 + step(2, 5) / 2 <= edge_limit;
        let is_inside_flat = [0, 1, 2, 4, 5, 6]
            .iter()
            .all(|&i| step(i, i + 1) <= limit(limits.interior));
        if !is_edge_flat || !(is_simple || is_inside_flat) {
            return samples;
        }
        let is_high = step(2, 3).max(step(4, 5)) > limit(limits.high_variance);

        let has_outer = is_high || filter != EdgeFilter::Block;
        let outer = if has_outer { clamp(s[2] - s[5]) } else { 0 };
        let value = clamp(outer + 3 * (s[4] - s[3]));
        if filter == EdgeFilter::Macroblock && !is_high {
            for (i, weight) in [(1, 9), (2, 18), (3, 27)] {
                let step = clamp((value * weight + 63) >> 7);
                s[i] = clamp(s[i] + step);
                s[7 - i] = clamp(s[7 - i] - step);
            }
        } else {
            let step = clamp(value + 4) >> 3;
            s[4] = clamp(s[4] - step);
            s[3] = clamp(s[3] + (clamp(value + 3) >> 3));
            if filter == EdgeFilter::Block && !is_high {
                let step = (step + 1) >> 1;
                s[5] = clamp(s[5] - step);
                s[2] = clamp(s[2] + step);
            }
        }
        s.map(|value| u8::try_from(value + 128).expect("clamped"))
    }

    /// Rows across an edge: extreme samples, any samples, and small steps, which are those that the filters change.
    fn rows(random: &mut impl FnMut(u32) -> u32) -> [[u8; 8]; 16] {
        core::array::from_fn(|_| {
            let kind = random(4);
            let largest_step = 1 + random(40);
            let mut sample = [0, 255, random(256)][random(3) as usize] as i32;
            core::array::from_fn(|i| {
                sample = match kind {
                    0 => random(2) as i32 * 255,
                    1 => random(256) as i32,
                    _ => {
                        let largest_step = if i == 4 { largest_step * 2 } else { largest_step / 2 };
                        sample + random(2 * largest_step + 1) as i32 - largest_step as i32
                    }
                }
                .clamp(0, 255);
                sample as u8
            })
        })
    }

    #[test]
    fn edges_are_filtered_like_single_positions() {
        let mut state = 1u32;
        let mut random = |end: u32| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 8) % end
        };
        let mut changes = [0; 4];
        for level in 1..=63 {
            for sharpness in 0..8 {
                for is_key_frame in [false, true] {
                    let limits = Limits::new(level, sharpness, is_key_frame);
                    for _ in 0..4 {
                        let rows = rows(&mut random);
                        for (filter, changes) in FILTERS.into_iter().zip(&mut changes) {
                            let expected = rows.map(|row| filter_one(filter, row, &limits));
                            *changes += i32::from(expected != rows);
                            check_directions(filter, &rows, &expected, &limits);
                        }
                    }
                }
            }
        }
        assert!(changes.iter().all(|&changes| changes > 1000), "{changes:?}");
    }

    #[test]
    fn edges_do_not_change_below_the_lowest_level() {
        let mut state = 3u32;
        let mut random = |end: u32| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 8) % end
        };
        let mut useful = 0;
        for _ in 0..20_000 {
            // The same row everywhere, so that the level is not the lowest one of different rows.
            let row = rows(&mut random)[0];
            let min_level = min_level(&row.map(u8x16::splat));
            for is_key_frame in [false, true] {
                for level in 1..min_level.min(64) {
                    let limits = Limits::new(level, 0, is_key_frame);
                    let filtered = filter_one(EdgeFilter::Macroblock, row, &limits);
                    assert_eq!(filtered, row, "level {level} of {min_level}");
                }
            }
            useful += i32::from(min_level > 1);

            let plane = |data: Vec<u8>, stride| PlaneBuffer {
                data,
                stride,
                ..PlaneBuffer::default()
            };
            let vertical = plane(row.repeat(16), 8);
            assert_eq!(min_level_of_vertical_edge(&vertical, 4), min_level);
            let horizontal = plane(row.iter().flat_map(|&sample| [sample; 16]).collect(), 16);
            assert_eq!(min_level_of_horizontal_edge(&horizontal, 4 * 16), min_level);
        }
        assert!(useful > 10_000, "{useful}");
    }

    #[test]
    fn edges_of_a_macroblock_are_filtered_like_one_after_the_other() {
        const STRIDE: usize = 24;
        let mut state = 7u32;
        let mut random = |end: u32| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 8) % end
        };
        let mut changes = 0;
        for level in 1..=63 {
            let limits = Limits::new(level, level % 8, level % 2 == 0);
            for (left_edge, inner_edge) in [
                (None, EdgeFilter::Block),
                (Some(EdgeFilter::Macroblock), EdgeFilter::Block),
                (None, EdgeFilter::SimpleBlock),
                (Some(EdgeFilter::SimpleMacroblock), EdgeFilter::SimpleBlock),
            ] {
                let parts = [rows(&mut random), rows(&mut random), rows(&mut random)];
                let mut plane = PlaneBuffer {
                    data: (0..16)
                        .flat_map(|y| parts.iter().flat_map(move |rows| rows[y]))
                        .collect(),
                    stride: STRIDE,
                    ..PlaneBuffer::default()
                };
                let before = plane.clone();
                let mut expected = plane.clone();
                if let Some(left_edge) = left_edge {
                    left_edge.filter_vertical(&mut expected, 4, &limits);
                }
                for x in [4, 8, 12] {
                    inner_edge.filter_vertical(&mut expected, 4 + x, &limits);
                }
                inner_edge.filter_macroblock_vertical(left_edge, &mut plane, 4, &limits);
                assert_eq!(plane, expected, "{left_edge:?} {inner_edge:?} {limits:?}");
                changes += i32::from(plane != before);

                // The first and the last 8 rows, as two chroma planes.
                let [first, last] = [0, 8].map(|y| PlaneBuffer {
                    data: before.data[y * STRIDE..][..8 * STRIDE].to_vec(),
                    ..before.clone()
                });
                let mut planes = [first, last];
                let mut expected = planes.clone();
                if let Some(left_edge) = left_edge {
                    left_edge.filter_vertical_chroma(&mut expected, 4, &limits);
                }
                inner_edge.filter_vertical_chroma(&mut expected, 4 + 4, &limits);
                inner_edge.filter_macroblock_vertical_chroma(left_edge, &mut planes, 4, &limits);
                assert_eq!(planes, expected, "{left_edge:?} {inner_edge:?} {limits:?}");
            }
        }
        assert!(changes > 200, "{changes}");
    }

    fn check_directions(filter: EdgeFilter, rows: &[[u8; 8]; 16], expected: &[[u8; 8]; 16], limits: &Limits) {
        let plane = |rows: &[[u8; 8]]| PlaneBuffer {
            data: rows.concat(),
            stride: 8,
            ..PlaneBuffer::default()
        };
        let transposed = |rows: &[[u8; 8]]| PlaneBuffer {
            data: (0..8).flat_map(|i| rows.iter().map(move |row| row[i])).collect(),
            stride: rows.len(),
            ..PlaneBuffer::default()
        };

        let mut luma = plane(rows);
        filter.filter_vertical(&mut luma, 4, limits);
        assert_eq!(luma, plane(expected), "{filter:?} {limits:?}");

        let mut luma = transposed(rows);
        filter.filter_horizontal(&mut luma, 4 * 16, limits);
        assert_eq!(luma, transposed(expected), "{filter:?} {limits:?}");

        let mut chroma = [plane(&rows[..8]), plane(&rows[8..])];
        filter.filter_vertical_chroma(&mut chroma, 4, limits);
        assert_eq!(
            chroma,
            [plane(&expected[..8]), plane(&expected[8..])],
            "{filter:?} {limits:?}"
        );

        let mut chroma = [transposed(&rows[..8]), transposed(&rows[8..])];
        filter.filter_horizontal_chroma(&mut chroma, 4 * 8, limits);
        assert_eq!(
            chroma,
            [transposed(&expected[..8]), transposed(&expected[8..])],
            "{filter:?} {limits:?}"
        );
    }
}
