//! The loop filter of an edge between blocks, for eight positions along it at once (`vpx_dsp/loopfilter.c`).
//!
//! This is for samples of 16 bits. [`edge_filter8`](super::edge_filter8) gives the same results for bytes.

use bytemuck::cast;
use wide::{i16x8, u16x8, CmpGt};

use super::loopfilter::{PlaneView, Units, COLUMNS, ROWS};
use super::tables::{TX_16X16, TX_4X4, TX_8X8};
use crate::view::{rows_mut, View};

/// Samples along an edge that are filtered together.
const LANES: usize = 8;

/// Samples across an edge. Each of the eight lanes is a position along it. The edge is in the middle.
type Lines = [i16x8; 16];

/// What the filter considers as an edge of the picture, that it must keep. For samples of 8 bits.
#[derive(Clone, Copy, Debug, Default)]
pub struct Limits {
    /// Largest difference between neighbors on the same side of the edge.
    pub limit: u8,
    /// The same across the edge.
    pub edge_limit: u8,
    /// Differences beyond this one on the same side make the filter change fewer samples.
    pub threshold: u8,
    /// The level that these limits are for.
    pub level: u8,
}

impl Limits {
    /// `level` is below 64, and `sharpness` below 8.
    pub fn new(level: u8, sharpness: u8) -> Self {
        let limit = match sharpness {
            0 => level,
            1..=4 => (level >> 1).min(9 - sharpness),
            _ => (level >> 2).min(9 - sharpness),
        }
        .max(1);
        Limits {
            limit,
            edge_limit: 2 * (level + 2) + limit,
            threshold: level >> 4,
            level,
        }
    }
}

/// Filters the edges of a superblock, whose first sample is at `origin`.
pub fn filter_units(view: &mut PlaneView<'_, u16>, origin: usize, units: &Units, limits: &[Limits; 64], bit_depth: u8) {
    let stride = view.stride;
    for axis in [COLUMNS, ROWS] {
        let edges = &units.edges[axis];
        for unit in 0..64 {
            let (row, column) = (unit / 8, unit % 8);
            let limits = limits[usize::from(units.levels[row][column]) & 63];
            let at = origin + 8 * row * stride + 8 * column;
            for (size, offset, units) in [
                (TX_16X16, 0, edges.size_16),
                (TX_8X8, 0, edges.size_8),
                (TX_4X4, 0, edges.size_4),
                (TX_4X4, 4, edges.middle),
            ] {
                if units >> unit & 1 == 0 {
                } else if axis == COLUMNS {
                    filter_vertical(view.data, at + offset, stride, size, limits, bit_depth);
                } else {
                    filter_horizontal(view.data, at + offset * stride, stride, size, limits, bit_depth);
                }
            }
        }
    }
}

/// Filters across the vertical edge on the left of the sample `at`. `size` is the transform size that sets how many
/// samples can change.
pub fn filter_vertical(data: &mut [u16], at: usize, stride: usize, size: u8, limits: Limits, bit_depth: u8) {
    if size == TX_16X16 {
        filter_columns::<16>(data, at - 8, stride, size, limits, bit_depth);
    } else {
        filter_columns::<8>(data, at - 4, stride, size, limits, bit_depth);
    }
}

/// Filters across the horizontal edge above the sample `at`. See [`filter_vertical`].
pub fn filter_horizontal(data: &mut [u16], at: usize, stride: usize, size: u8, limits: Limits, bit_depth: u8) {
    if size == TX_16X16 {
        filter_rows::<16>(data, at - 8 * stride, stride, size, limits, bit_depth);
    } else {
        filter_rows::<8>(data, at - 4 * stride, stride, size, limits, bit_depth);
    }
}

/// Filters the `SPAN` columns from the sample `start`.
fn filter_columns<const SPAN: usize>(
    data: &mut [u16],
    start: usize,
    stride: usize,
    size: u8,
    limits: Limits,
    bit_depth: u8,
) {
    let lines = View::new(&data[start..], stride);
    // No filter changes samples that are all equal. This is common in screen recordings.
    if lines.rows::<SPAN>(LANES).all(|line| *line == [line[0]; SPAN]) {
        return;
    }
    let mut values = [i16x8::ZERO; 16];
    let first = (16 - SPAN) / 2;
    for (x, values) in values[first..first + SPAN].chunks_exact_mut(8).enumerate() {
        let mut block = [i16x8::ZERO; 8];
        for (values, line) in block.iter_mut().zip(lines.rows::<SPAN>(LANES)) {
            *values = load(&line[8 * x..]);
        }
        values.copy_from_slice(&i16x8::transpose(block));
    }
    let changed = filter(&mut values, size, limits, bit_depth);
    if changed == 0 {
        return;
    }
    // The filters that change up to four samples on each side only need the middle.
    let (first, start, count) = if changed > 4 {
        (0, start, 2)
    } else {
        (4, start + SPAN / 2 - 4, 1)
    };
    for x in 0..count {
        let values = values[first + 8 * x..][..8]
            .try_into()
            .expect("the slice has this length");
        for (line, values) in rows_mut(&mut data[start + 8 * x..], stride, LANES).zip(i16x8::transpose(values)) {
            store(values, line);
        }
    }
}

/// Filters the `SPAN` rows from the sample `start`.
fn filter_rows<const SPAN: usize>(
    data: &mut [u16],
    start: usize,
    stride: usize,
    size: u8,
    limits: Limits,
    bit_depth: u8,
) {
    let mut rows = View::new(&data[start..], stride).rows::<LANES>(SPAN);
    let is_even = rows.next().map_or(true, |first| rows.all(|row| row == first));
    if is_even {
        return;
    }
    let mut values = [i16x8::ZERO; 16];
    let rows = View::new(&data[start..], stride).rows::<LANES>(SPAN);
    for (values, row) in values[(16 - SPAN) / 2..].iter_mut().zip(rows) {
        *values = load(row);
    }
    let changed = filter(&mut values, size, limits, bit_depth);
    let rows = rows_mut(&mut data[start + (SPAN / 2 - changed) * stride..], stride, 2 * changed);
    for (row, &values) in rows.zip(&values[8 - changed..8 + changed]) {
        store(values, row);
    }
}

#[inline(always)]
fn load(samples: &[u16]) -> i16x8 {
    let samples: [u16; 8] = samples[..8].try_into().expect("the slice has this length");
    cast(samples)
}

/// Stores eight values, which must be samples.
#[inline(always)]
fn store(values: i16x8, out: &mut [u16]) {
    out[..8].copy_from_slice(&cast::<i16x8, [u16; 8]>(values));
}

/// The absolute value of the difference.
#[inline(always)]
fn distance(a: i16x8, b: i16x8) -> i16x8 {
    a.max(b) - a.min(b)
}

/// Takes the lanes of `a` where the mask is set, and those of `b` elsewhere.
#[inline(always)]
fn select(mask: i16x8, a: i16x8, b: i16x8) -> i16x8 {
    b ^ ((a ^ b) & mask)
}

/// Filters the lanes, and gives how many samples on each side of the edge can have changed.
#[inline(always)]
fn filter(v: &mut Lines, size: u8, limits: Limits, bit_depth: u8) -> usize {
    let scale = i32::from(bit_depth) - 8;
    let is_above = |values: i16x8, limit: u8| values.cmp_gt(i16x8::splat(i16::from(limit) << scale));
    let any = |mask: i16x8| mask.move_mask() != 0;

    let (p3, p2, p1, p0) = (v[4], v[5], v[6], v[7]);
    let (q0, q1, q2, q3) = (v[8], v[9], v[10], v[11]);
    let near = distance(p1, p0).max(distance(q1, q0));
    let far = distance(p3, p2)
        .max(distance(p2, p1))
        .max(distance(q2, q1))
        .max(distance(q3, q2));
    let across = (distance(p0, q0) << 1) + (distance(p1, q1) >> 1);
    let mask = !(is_above(near.max(far), limits.limit) | is_above(across, limits.edge_limit));
    if !any(mask) {
        return 0;
    }
    let is_steep = is_above(near, limits.threshold);
    let is_flat = if size == TX_4X4 {
        i16x8::ZERO
    } else {
        let spread = distance(p2, p0)
            .max(distance(q2, q0))
            .max(distance(p3, p0))
            .max(distance(q3, q0));
        mask & !is_above(near.max(spread), 1)
    };
    let is_very_flat = if size == TX_16X16 {
        let mut spread = i16x8::ZERO;
        for k in 0..4 {
            spread = spread.max(distance(v[k], p0)).max(distance(v[12 + k], q0));
        }
        is_flat & !is_above(spread, 1)
    } else {
        i16x8::ZERO
    };

    let original = *v;
    let middle = i16x8::splat(128 << scale);
    let clip = |values: i16x8| {
        values
            .max(i16x8::splat(-128 << scale))
            .min(i16x8::splat((128 << scale) - 1))
    };
    let [a1, a0, b0, b1] = [p1, p0, q0, q1].map(|values| values - middle);
    let difference = b0 - a0;
    let step = clip((clip(a1 - b1) & is_steep) + difference + difference + difference);
    let after = clip(step + i16x8::splat(4)) >> 3;
    let before = clip(step + i16x8::splat(3)) >> 3;
    let outer = (after + i16x8::ONE) >> 1;
    let inner_mask = mask & !is_flat;
    let outer_mask = inner_mask & !is_steep;
    v[8] = select(inner_mask, clip(b0 - after) + middle, q0);
    v[7] = select(inner_mask, clip(a0 + before) + middle, p0);
    v[9] = select(outer_mask, clip(b1 - outer) + middle, q1);
    v[6] = select(outer_mask, clip(a1 + outer) + middle, p1);
    if !any(is_flat) {
        return 2;
    }
    average::<3>(&original, is_flat & !is_very_flat, v);
    if !any(is_very_flat) {
        return 3;
    }
    average::<4>(&original, is_very_flat, v);
    7
}

/// Averages `1 << LOG2` samples around each one that the filter of that length can change. Only changes the lanes where
/// the mask is set.
#[inline(always)]
fn average<const LOG2: u32>(v: &Lines, mask: i16x8, out: &mut Lines) {
    let n = (1isize << (LOG2 - 1)) - 1;
    let line = |k: isize| v[(k.clamp(-(n + 1), n) + 8) as usize];
    let mut sum = i16x8::splat(1 << (LOG2 - 1));
    for k in -2 * n..=0 {
        sum += line(k);
    }
    for k in -n..n {
        let out = &mut out[(k + 8) as usize];
        // With 12 bits, the sums need the sign bit.
        let sums: u16x8 = cast(sum + line(k));
        *out = select(mask, cast(sums >> LOG2), *out);
        sum += line(k + 1 + n) - line(k - n);
    }
}
