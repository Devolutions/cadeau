//! The loop filter for 8-bit 4:2:0 pictures (`vp9_loopfilter.c`, `vpx_dsp/loopfilter.c`).

use wide::{i16x8, CmpGt};

use super::bitstream::LOOP_FILTER_REFERENCE_DELTAS;
use super::block::{ModeGrid, ModeInfo};
use super::picture::{Picture, Plane};
use super::quantize::ac_quant;
use crate::codec::tables::{BLOCK_16X16, MAX_LOOP_FILTER, NUM_8X8_HIGH, NUM_8X8_WIDE, TX_16X16, TX_4X4, TX_8X8};
use crate::lanes::{load_samples, store_samples};

/// Samples along an edge that are filtered together.
const LANES: usize = 8;

/// Strength of the filter for a quantizer.
pub fn pick_level(qindex: i32, is_key: bool) -> i32 {
    if qindex == 0 {
        return 0;
    }
    let level = (ac_quant(qindex) * 20_723 + 1_015_158 + (1 << 17)) >> 18;
    (if is_key { level - 4 } else { level }).clamp(0, MAX_LOOP_FILTER)
}

/// Filters a frame, in the order of the decoders.
pub fn filter_frame(picture: &mut Picture, modes: &ModeGrid, level: i32) {
    if level == 0 {
        return;
    }
    let scale = 1 << (level >> 5);
    let levels = LOOP_FILTER_REFERENCE_DELTAS.map(|delta| (level + delta * scale).clamp(0, MAX_LOOP_FILTER));
    for row in (0..modes.rows).step_by(8) {
        for column in (0..modes.columns).step_by(8) {
            for (i, plane) in picture.planes.iter_mut().enumerate() {
                let filter = PlaneFilter {
                    modes,
                    levels,
                    is_chroma: i > 0,
                    first: [row, column],
                };
                filter.filter_columns(plane);
                filter.filter_rows(plane);
            }
        }
    }
}

/// Filters a superblock of a plane.
struct PlaneFilter<'a> {
    modes: &'a ModeGrid,
    /// By reference.
    levels: [i32; 4],
    is_chroma: bool,
    /// Row and column of the superblock.
    first: [usize; 2],
}

/// The edges at the start and in the middle of 8x8 samples.
struct Edges {
    level: i32,
    start: Option<u8>,
    has_middle: bool,
}

impl PlaneFilter<'_> {
    /// Number of modes in 8x8 samples.
    fn step(&self) -> usize {
        1 + usize::from(self.is_chroma)
    }

    /// Edges of 8x8 samples that cross the direction `axis`: 0 for the horizontal ones, 1 for the vertical ones.
    #[inline]
    fn edges(&self, mode: &ModeInfo, position: usize, axis: usize) -> Edges {
        let level = self.levels[mode.reference.max(0) as usize];
        let mut edges = Edges {
            level,
            start: None,
            has_middle: false,
        };
        if level == 0 {
            return edges;
        }
        let (tx_size, size) = if self.is_chroma {
            (mode.uv_tx_size(), mode.size.max(BLOCK_16X16))
        } else {
            (mode.tx_size, mode.size)
        };
        let blocks = if axis == 0 { NUM_8X8_HIGH } else { NUM_8X8_WIDE };
        let is_block_edge = position % usize::from(blocks[usize::from(size)]) == 0;
        let has_residual = !(mode.is_inter() && mode.skip);
        // Position in units of 4 samples of the plane.
        let offset = (position - self.first[axis]) / self.step() * 2;
        if position > 0 && (is_block_edge || (has_residual && offset % (1 << tx_size) == 0)) {
            let is_last = self.is_chroma && position + 1 == [self.modes.rows, self.modes.columns][axis];
            edges.start = Some(match tx_size {
                TX_4X4 if offset % 8 == 0 => TX_8X8,
                TX_4X4 | TX_8X8 => tx_size,
                _ if is_last => TX_8X8,
                _ => TX_16X16,
            });
        }
        edges.has_middle = has_residual && tx_size == TX_4X4;
        edges
    }

    /// Positions of the 8x8 samples along an axis.
    fn positions(&self, axis: usize) -> impl Iterator<Item = usize> {
        let end = [self.modes.rows, self.modes.columns][axis].min(self.first[axis] + 8);
        (self.first[axis]..end).step_by(self.step())
    }

    /// Filters across the vertical edges.
    fn filter_columns(&self, plane: &mut Plane) {
        let samples = 8 / self.step();
        for row in self.positions(0) {
            for column in self.positions(1) {
                let edges = self.edges(self.modes.at(row, column), column, 1);
                let at = plane.at(column * samples, row * samples);
                if let Some(size) = edges.start {
                    filter_vertical(&mut plane.data, at, plane.stride, size, edges.level);
                }
                if edges.has_middle && !(self.is_chroma && column + 1 == self.modes.columns) {
                    filter_vertical(&mut plane.data, at + 4, plane.stride, TX_4X4, edges.level);
                }
            }
        }
    }

    /// Filters across the horizontal edges.
    fn filter_rows(&self, plane: &mut Plane) {
        let samples = 8 / self.step();
        for row in self.positions(0) {
            for column in self.positions(1) {
                let edges = self.edges(self.modes.at(row, column), row, 0);
                let at = plane.at(column * samples, row * samples);
                if let Some(size) = edges.start {
                    filter_horizontal(&mut plane.data, at, plane.stride, size, edges.level);
                }
                let is_last = row + 1 == self.modes.rows || column + 1 == self.modes.columns;
                if edges.has_middle && !(self.is_chroma && is_last) {
                    filter_horizontal(
                        &mut plane.data,
                        at + 4 * plane.stride,
                        plane.stride,
                        TX_4X4,
                        edges.level,
                    );
                }
            }
        }
    }
}

/// Samples across an edge. Each of the eight lanes is a position along it. The edge is in the middle.
type Lines = [i16x8; 16];

/// The first eight samples, as an integer.
#[inline(always)]
fn eight(samples: &[u8]) -> u64 {
    u64::from_ne_bytes(samples[..8].try_into().expect("the slice has this length"))
}

fn filter_vertical(data: &mut [u8], at: usize, stride: usize, size: u8, level: i32) {
    let is_long = size == TX_16X16;
    let reach = if is_long { 8 } else { 4 };
    let start = at - reach;
    // No filter changes samples that are all equal. This is common in screen recordings.
    let is_even = |line: &[u8]| {
        let first = u64::from(line[0]) * 0x0101_0101_0101_0101;
        eight(line) == first && (!is_long || eight(&line[8..]) == first)
    };
    if (0..LANES).all(|lane| is_even(&data[start + lane * stride..])) {
        return;
    }
    let read = |start: usize| -> [i16x8; 8] {
        let lines = std::array::from_fn(|lane| load_samples::<8>(&data[start + lane * stride..]));
        i16x8::transpose(lines)
    };
    let mut values = [i16x8::ZERO; 16];
    if is_long {
        values[..8].copy_from_slice(&read(start));
        values[8..].copy_from_slice(&read(start + 8));
    } else {
        values[4..12].copy_from_slice(&read(start));
    }
    let changed = filter(&mut values, size, level);
    let mut write = |start: usize, values: &[i16x8]| {
        let lines = i16x8::transpose(values.try_into().expect("there are eight positions"));
        for (lane, line) in lines.into_iter().enumerate() {
            store_samples(line, &mut data[start + lane * stride..]);
        }
    };
    match changed {
        0 => {}
        1..=4 => write(at - 4, &values[4..12]),
        _ => {
            write(at - 8, &values[..8]);
            write(at, &values[8..]);
        }
    }
}

fn filter_horizontal(data: &mut [u8], at: usize, stride: usize, size: u8, level: i32) {
    let reach = if size == TX_16X16 { 8 } else { 4 };
    let start = at - reach * stride;
    let first = eight(&data[start..]);
    if (1..2 * reach).all(|k| eight(&data[start + k * stride..]) == first) {
        return;
    }
    let mut values = [i16x8::ZERO; 16];
    for (k, values) in values[8 - reach..8 + reach].iter_mut().enumerate() {
        *values = load_samples::<8>(&data[start + k * stride..]);
    }
    let changed = filter(&mut values, size, level);
    for (k, &values) in values[8 - changed..8 + changed].iter().enumerate() {
        store_samples(values, &mut data[at - changed * stride + k * stride..]);
    }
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
fn filter(v: &mut Lines, size: u8, level: i32) -> usize {
    let level = level as i16;
    let limit = level.max(1);
    let edge_limit = 2 * (level + 2) + limit;
    let threshold = level >> 4;
    let is_above = |values: i16x8, limit: i16| values.cmp_gt(i16x8::splat(limit));
    let any = |mask: i16x8| mask.move_mask() != 0;

    let (p3, p2, p1, p0) = (v[4], v[5], v[6], v[7]);
    let (q0, q1, q2, q3) = (v[8], v[9], v[10], v[11]);
    let near = distance(p1, p0).max(distance(q1, q0));
    let far = distance(p3, p2)
        .max(distance(p2, p1))
        .max(distance(q2, q1))
        .max(distance(q3, q2));
    let across = (distance(p0, q0) << 1) + (distance(p1, q1) >> 1);
    let mask = !(is_above(near.max(far), limit) | is_above(across, edge_limit));
    if !any(mask) {
        return 0;
    }
    let is_steep = is_above(near, threshold);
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
    let middle = i16x8::splat(128);
    let clip = |values: i16x8| values.max(i16x8::splat(-128)).min(i16x8::splat(127));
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
        *out = select(mask, (sum + line(k)) >> LOG2, *out);
        sum += line(k + 1 + n) - line(k - n);
    }
}
