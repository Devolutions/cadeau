//! Deblocking filter: smooths the edges of the blocks, after the macroblocks that need the samples without it.

use super::macroblock::MacroblockInfo;
use super::picture::{Motion, Picture, Vector};
use super::slice_header::FilterParameters;
use crate::common::edge_filter::{
    filter_chroma_columns, filter_chroma_columns_strong, filter_chroma_rows, filter_chroma_rows_strong,
    filter_luma_columns, filter_luma_columns_strong, filter_luma_rows, filter_luma_rows_strong, Limits,
};
use crate::common::tables::{ALPHA, BETA, CHROMA_QP, TC0};

/// What the filter needs to know of each slice.
#[derive(Debug, Clone, Copy)]
pub struct SliceFilter {
    pub parameters: FilterParameters,
    pub chroma_qp_offsets: [i32; 2],
}

/// Boundary strength of each part of an edge.
type Strengths = [u8; 4];

/// The motion of a macroblock for each list, from [`Picture::motion_of`].
type Motions<'a> = [Option<&'a Motion>; 2];

/// The strongest filter, between macroblocks with an intra one.
const STRONG: Strengths = [4; 4];

/// Which way an edge goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Edge {
    Vertical,
    Horizontal,
}

/// Filters a picture by rows of macroblocks.
#[derive(Debug, Default)]
pub struct PictureFilter {
    /// The parameters of each slice.
    pub slices: Vec<SliceFilter>,
    /// [`MacroblockInfo::slice`] for the first one.
    first_slice: u32,
    /// Number of rows that are filtered.
    rows: usize,
}

impl PictureFilter {
    pub fn new(first_slice: u32) -> Self {
        Self {
            first_slice,
            ..Self::default()
        }
    }

    /// Filters the rows before `end`, except those that are already filtered.
    ///
    /// The intra predictions use samples that are not filtered, so the row `end` must be decoded, if there is one. Doing
    /// this during the decoding is faster, since the samples are still in the cache.
    pub fn filter_until(&mut self, end: usize, picture: &mut Picture, infos: &[MacroblockInfo], width: usize) {
        for row in self.rows..end {
            self.filter_row(row, picture, infos, width);
        }
        self.rows = self.rows.max(end);
    }

    fn filter_row(&self, row: usize, picture: &mut Picture, infos: &[MacroblockInfo], width: usize) {
        for address in row * width..(row + 1) * width {
            let info = &infos[address];
            let slice = &self.slices[(info.slice - self.first_slice) as usize];
            if slice.parameters.is_disabled {
                continue;
            }
            let position = [address - row * width, row];
            for (edge, distance, is_first) in [
                (Edge::Vertical, 1, position[0] == 0),
                (Edge::Horizontal, width, position[1] == 0),
            ] {
                let before = address
                    .checked_sub(distance)
                    .filter(|_| !is_first)
                    .filter(|&before| !slice.parameters.stops_at_slices || infos[before].slice == info.slice);
                if let Some(before) = before {
                    let motions = [picture.motion_of(before), picture.motion_of(address)];
                    let strengths = outer_strengths(edge, [&infos[before], info], motions);
                    if strengths != [0; 4] {
                        let qps = [infos[before].qp, info.qp];
                        filter_edge(picture, position, edge, 0, strengths, qps, slice);
                    }
                }
                let strengths = inner_strengths(edge, info, picture.motion_of(address));
                for (i, strengths) in (1..).zip(strengths) {
                    if strengths != [0; 4] {
                        filter_edge(picture, position, edge, i, strengths, [info.qp; 2], slice);
                    }
                }
            }
        }
    }
}

/// The 4x4 block at `along` on the edge number `across`.
#[inline(always)]
fn block(edge: Edge, across: usize, along: usize) -> usize {
    match edge {
        Edge::Vertical => along * 4 + across,
        Edge::Horizontal => across * 4 + along,
    }
}

fn outer_strengths(edge: Edge, infos: [&MacroblockInfo; 2], motions: [Motions<'_>; 2]) -> Strengths {
    if infos.iter().any(|info| info.kind.is_intra()) {
        return STRONG;
    }
    if infos.iter().all(|info| info.coded_blocks == 0 && info.is_whole) {
        return [is_different(motions, [0; 2]).into(); 4];
    }
    let coded = coded_lines(edge, infos[0]) >> 12 | coded_lines(edge, infos[1]);
    strengths_of(coded, |along| {
        is_different(motions, [block(edge, 3, along), block(edge, 0, along)])
    })
}

/// The strengths of an edge: `coded` has a bit for each pair of blocks with coefficients.
#[inline(always)]
fn strengths_of(coded: u16, is_different: impl Fn(usize) -> bool) -> Strengths {
    [0, 1, 2, 3].map(|along| {
        if coded >> along & 1 != 0 {
            2
        } else {
            is_different(along).into()
        }
    })
}

/// The strengths of the three edges inside the macroblock.
fn inner_strengths(edge: Edge, info: &MacroblockInfo, motion: Motions<'_>) -> [Strengths; 3] {
    let is_edge = |i: usize| i % 2 == 0 || !info.has_transform_8x8;
    if info.kind.is_intra() {
        return [1, 2, 3].map(|i| [if is_edge(i) { 3 } else { 0 }; 4]);
    }
    if info.coded_blocks == 0 && info.is_whole {
        return [[0; 4]; 3];
    }
    let lines = coded_lines(edge, info);
    let coded = lines | lines << 4;
    [1, 2, 3].map(|i| {
        if !is_edge(i) {
            return [0; 4];
        }
        let coded = coded >> (4 * i);
        if info.is_whole {
            return strengths_of(coded, |_| false);
        }
        strengths_of(coded, |along| {
            is_different([motion; 2], [block(edge, i - 1, along), block(edge, i, along)])
        })
    })
}

/// The blocks with coefficients, by lines of 4 bits in the direction of the edge: the lowest bits are for the first line.
#[inline(always)]
fn coded_lines(edge: Edge, info: &MacroblockInfo) -> u16 {
    let blocks = info.coded_blocks;
    match edge {
        Edge::Horizontal => blocks,
        Edge::Vertical => {
            // Swaps the rows and the columns.
            let swap = |bits: u16, distance: u32, mask: u16| {
                let different = (bits >> distance ^ bits) & mask;
                bits ^ different ^ different << distance
            };
            swap(swap(blocks, 3, 0x0A0A), 6, 0x00CC)
        }
    }
}

/// Whether two blocks come from different places: other references, or vectors at least one sample away.
#[inline]
fn is_different(motions: [Motions<'_>; 2], blocks: [usize; 2]) -> bool {
    let quarters = blocks.map(|block| block / 8 * 2 + block % 4 / 2);
    if let [[Some(a), None], [Some(b), None]] = motions {
        return a.slots[quarters[0]] != b.slots[quarters[1]] || is_far(a.vectors[blocks[0]], b.vectors[blocks[1]]);
    }
    let slots = |i: usize| motions[i].map(|motion| motion.map_or(-1, |motion| motion.slots[quarters[i]]));
    let vectors = |i: usize| motions[i].map(|motion| motion.map_or([0; 2], |motion| motion.vectors[blocks[i]]));
    let ([a, b], [c, d]) = (slots(0), slots(1));
    let ([va, vb], [vc, vd]) = (vectors(0), vectors(1));
    let same_order = || is_far(va, vc) || is_far(vb, vd);
    let other_order = || is_far(va, vd) || is_far(vb, vc);
    if [a, b] == [c, d] {
        if a == b {
            same_order() && other_order()
        } else {
            same_order()
        }
    } else if [a, b] == [d, c] {
        other_order()
    } else {
        true
    }
}

#[inline(always)]
fn is_far(a: Vector, b: Vector) -> bool {
    a[0].abs_diff(b[0]) >= 4 || a[1].abs_diff(b[1]) >= 4
}

/// Filters the edge number `i` of a macroblock, between blocks with these quantizers.
fn filter_edge(
    picture: &mut Picture,
    [x, y]: [usize; 2],
    edge: Edge,
    i: usize,
    strengths: Strengths,
    qps: [u8; 2],
    slice: &SliceFilter,
) {
    let limits = |qps: [u8; 2]| {
        let average = i32::from((qps[0] + qps[1] + 1) >> 1);
        let [first, second] = slice
            .parameters
            .offsets
            .map(|offset| (average + offset).clamp(0, 51) as usize);
        let limits = Limits {
            alpha: ALPHA[first],
            beta: BETA[second],
        };
        (limits, strengths.map(|strength| TC0[first][usize::from(strength & 3)]))
    };
    let is_strong = strengths == STRONG;
    let [luma, cb, cr] = &mut picture.planes;

    let (luma_limits, tc0) = limits(qps);
    let stride = luma.stride();
    let at = luma.position(x * 16, y * 16);
    let samples = luma.samples_mut();
    match edge {
        Edge::Vertical if is_strong => filter_luma_columns_strong(samples, at, stride, luma_limits),
        Edge::Vertical => filter_luma_columns(samples, at + 4 * i, stride, luma_limits, tc0),
        Edge::Horizontal if is_strong => filter_luma_rows_strong(samples, at, stride, luma_limits),
        Edge::Horizontal => filter_luma_rows(samples, at + 4 * i * stride, stride, luma_limits, tc0),
    }
    if i % 2 != 0 {
        return;
    }
    let stride = cb.stride();
    let at = cb.position(x * 8, y * 8)
        + 2 * i
            * match edge {
                Edge::Vertical => 1,
                Edge::Horizontal => stride,
            };
    let [cb, cr] = [cb.samples_mut(), cr.samples_mut()];
    let filter = |planes: [&mut [u8]; 2], (limits, tc0): (Limits, [i8; 4])| {
        let tc = tc0.map(|tc0| tc0 + 1);
        match edge {
            Edge::Vertical if is_strong => filter_chroma_columns_strong(planes, at, stride, limits),
            Edge::Vertical => filter_chroma_columns(planes, at, stride, limits, tc),
            Edge::Horizontal if is_strong => filter_chroma_rows_strong(planes, at, stride, limits),
            Edge::Horizontal => filter_chroma_rows(planes, at, stride, limits, tc),
        }
    };
    let chroma = slice
        .chroma_qp_offsets
        .map(|offset| limits(qps.map(|qp| CHROMA_QP[(i32::from(qp) + offset).clamp(0, 51) as usize])));
    if chroma[0] == chroma[1] {
        filter([cb, cr], chroma[0]);
        return;
    }
    // This is rare. Filters both planes with the parameters of each one, and undoes what was not for a plane.
    let (start, width) = match edge {
        Edge::Vertical => (at - 2, 4),
        Edge::Horizontal => (at - 2 * stride, 8),
    };
    let read = |plane: &[u8]| -> [u8; 32] { std::array::from_fn(|i| plane[start + i / width * stride + i % width]) };
    let write = |plane: &mut [u8], samples: &[u8; 32]| {
        for (i, &sample) in samples.iter().enumerate() {
            plane[start + i / width * stride + i % width] = sample;
        }
    };
    let cr_before = read(cr);
    filter([&mut *cb, &mut *cr], chroma[0]);
    write(cr, &cr_before);
    let cb_after = read(cb);
    filter([&mut *cb, &mut *cr], chroma[1]);
    write(cb, &cb_after);
}
