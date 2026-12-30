//! Deblocking filter: smooths the edges of the blocks once the whole picture is decoded.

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

/// The strongest filter, between macroblocks with an intra one.
const STRONG: Strengths = [4; 4];

/// Which way an edge goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Edge {
    Vertical,
    Horizontal,
}

/// Filters a picture. `slices` has the parameters by [`MacroblockInfo::slice`].
pub fn filter_picture(picture: &mut Picture, infos: &[MacroblockInfo], width: usize, slices: &[SliceFilter]) {
    if slices.iter().all(|slice| slice.parameters.is_disabled) {
        return;
    }
    for address in 0..infos.len() {
        let info = &infos[address];
        let slice = &slices[info.slice as usize];
        if slice.parameters.is_disabled {
            continue;
        }
        let position = [address % width, address / width];
        for (edge, distance, is_first) in [
            (Edge::Vertical, 1, position[0] == 0),
            (Edge::Horizontal, width, position[1] == 0),
        ] {
            let before = address
                .checked_sub(distance)
                .filter(|_| !is_first)
                .filter(|&before| !slice.parameters.stops_at_slices || infos[before].slice == info.slice);
            if let Some(before) = before {
                let motions = [&picture.motion[before], &picture.motion[address]];
                let strengths = outer_strengths(edge, [&infos[before], info], motions);
                if strengths != [0; 4] {
                    let qps = [infos[before].qp, info.qp];
                    filter_edge(picture, position, edge, 0, strengths, qps, slice);
                }
            }
            let strengths = inner_strengths(edge, info, &picture.motion[address]);
            for (i, strengths) in (1..).zip(strengths) {
                if strengths != [0; 4] {
                    filter_edge(picture, position, edge, i, strengths, [info.qp; 2], slice);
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

fn outer_strengths(edge: Edge, infos: [&MacroblockInfo; 2], motions: [&Motion; 2]) -> Strengths {
    if infos.iter().any(|info| info.kind.is_intra()) {
        return STRONG;
    }
    std::array::from_fn(|along| {
        let blocks = [block(edge, 3, along), block(edge, 0, along)];
        if is_coded(infos[0], blocks[0]) || is_coded(infos[1], blocks[1]) {
            2
        } else {
            is_different(motions, blocks).into()
        }
    })
}

/// The strengths of the three edges inside the macroblock.
fn inner_strengths(edge: Edge, info: &MacroblockInfo, motion: &Motion) -> [Strengths; 3] {
    let is_edge = |i: usize| i % 2 == 0 || !info.has_transform_8x8;
    if info.kind.is_intra() {
        return [1, 2, 3].map(|i| [if is_edge(i) { 3 } else { 0 }; 4]);
    }
    if info.coded_blocks == 0 && info.is_whole {
        return [[0; 4]; 3];
    }
    [1, 2, 3].map(|i| {
        if !is_edge(i) {
            return [0; 4];
        }
        std::array::from_fn(|along| {
            let blocks = [block(edge, i - 1, along), block(edge, i, along)];
            if is_coded(info, blocks[0]) || is_coded(info, blocks[1]) {
                2
            } else {
                (!info.is_whole && is_different([motion; 2], blocks)).into()
            }
        })
    })
}

#[inline(always)]
fn is_coded(info: &MacroblockInfo, block: usize) -> bool {
    info.coded_blocks >> block & 1 != 0
}

/// Whether two blocks come from different places: other references, or vectors at least one sample away.
#[inline]
fn is_different(motions: [&Motion; 2], blocks: [usize; 2]) -> bool {
    let slots = |i: usize| {
        let quarter = blocks[i] / 8 * 2 + blocks[i] % 4 / 2;
        [motions[i].slots[0][quarter], motions[i].slots[1][quarter]]
    };
    let vectors = |i: usize| [motions[i].vectors[0][blocks[i]], motions[i].vectors[1][blocks[i]]];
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
