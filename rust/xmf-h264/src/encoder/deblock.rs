//! The deblocking filter of the reconstructed frames.

use super::macroblock::{Macroblock, MbKind};
use crate::common::edge_filter::{
    filter_chroma_columns, filter_chroma_columns_strong, filter_chroma_rows, filter_chroma_rows_strong,
    filter_luma_columns, filter_luma_columns_strong, filter_luma_rows, filter_luma_rows_strong, Limits,
};
use crate::common::tables::{ALPHA, BETA, TC0};

/// Strengths of the four parts of an edge.
type Strengths = [u8; 4];

/// The strength of the edges of intra macroblocks.
const STRONG: Strengths = [4; 4];
/// The strength of the edges inside intra macroblocks.
const INTRA: Strengths = [3; 4];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Edge {
    /// Vertical, between two columns.
    Columns,
    /// Horizontal, between two rows.
    Rows,
}

/// The planes to filter.
pub(super) struct Planes<'a> {
    pub(super) samples: [&'a mut [u8]; 3],
    /// Strides of the luma and of the chroma.
    pub(super) strides: [usize; 2],
}

impl Planes<'_> {
    /// Filters the edge of the luma before the sample at `at`.
    fn filter_luma(&mut self, edge: Edge, at: usize, qp: u8, strengths: Strengths) {
        let (plane, stride) = (&mut *self.samples[0], self.strides[0]);
        let limits = limits(qp);
        match (edge, strengths == STRONG) {
            (Edge::Columns, true) => filter_luma_columns_strong(plane, at, stride, limits),
            (Edge::Rows, true) => filter_luma_rows_strong(plane, at, stride, limits),
            (Edge::Columns, false) => filter_luma_columns(plane, at, stride, limits, tc0(qp, strengths)),
            (Edge::Rows, false) => filter_luma_rows(plane, at, stride, limits, tc0(qp, strengths)),
        }
    }

    /// Filters the edge of both chroma planes before the sample at `at`.
    fn filter_chroma(&mut self, edge: Edge, at: usize, qp: u8, strengths: Strengths) {
        let stride = self.strides[1];
        let [_, cb, cr] = &mut self.samples;
        let planes = [&mut **cb, &mut **cr];
        let limits = limits(qp);
        let tc = tc0(qp, strengths).map(|tc0| tc0 + 1);
        match (edge, strengths == STRONG) {
            (Edge::Columns, true) => filter_chroma_columns_strong(planes, at, stride, limits),
            (Edge::Rows, true) => filter_chroma_rows_strong(planes, at, stride, limits),
            (Edge::Columns, false) => filter_chroma_columns(planes, at, stride, limits, tc),
            (Edge::Rows, false) => filter_chroma_rows(planes, at, stride, limits, tc),
        }
    }
}

fn limits(qp: u8) -> Limits {
    Limits {
        alpha: ALPHA[usize::from(qp)],
        beta: BETA[usize::from(qp)],
    }
}

fn tc0(qp: u8, strengths: Strengths) -> [i8; 4] {
    strengths.map(|strength| TC0[usize::from(qp)][usize::from(strength & 3)])
}

/// Filters the edges of a macroblock whose first samples are at `at` in the luma and the chroma. `left` and `above` are
/// its neighbors, unless the edge between them must stay.
pub(super) fn filter_macroblock(
    planes: &mut Planes<'_>,
    at: [usize; 2],
    mb: &Macroblock,
    left: Option<&Macroblock>,
    above: Option<&Macroblock>,
) {
    let average = |a: u8, b: u8| ((u16::from(a) + u16::from(b) + 1) >> 1) as u8;
    let intra = mb.kind.is_intra();
    for (edge, neighbor) in [(Edge::Columns, left), (Edge::Rows, above)] {
        if let Some(neighbor) = neighbor {
            let strengths = if intra || neighbor.kind.is_intra() {
                STRONG
            } else {
                outer_strengths(mb, neighbor, edge)
            };
            if strengths != [0; 4] {
                planes.filter_luma(edge, at[0], average(mb.qp, neighbor.qp), strengths);
                planes.filter_chroma(edge, at[1], average(mb.chroma_qp, neighbor.chroma_qp), strengths);
            }
        }
        if mb.kind == MbKind::Skip {
            continue;
        }
        for i in 1..4 {
            let strengths = if intra { INTRA } else { inner_strengths(mb, edge, i) };
            if strengths == [0; 4] {
                continue;
            }
            let step = |stride: usize| if edge == Edge::Columns { 1 } else { stride };
            planes.filter_luma(edge, at[0] + 4 * i * step(planes.strides[0]), mb.qp, strengths);
            if i == 2 {
                planes.filter_chroma(edge, at[1] + 4 * step(planes.strides[1]), mb.chroma_qp, strengths);
            }
        }
    }
}

/// Position of a 4x4 block, from the number of its edge and its position along it.
fn block_at(edge: Edge, number: usize, along: usize) -> usize {
    match edge {
        Edge::Columns => 4 * along + number,
        Edge::Rows => 4 * number + along,
    }
}

fn strength(mb: &Macroblock, block: usize, other_mb: &Macroblock, other: usize) -> u8 {
    if mb.counts[block] | other_mb.counts[other] != 0 {
        2
    } else {
        u8::from(!mb.mvs[block].is_near(other_mb.mvs[other]))
    }
}

/// Strengths of the edge between two inter macroblocks.
fn outer_strengths(mb: &Macroblock, neighbor: &Macroblock, edge: Edge) -> Strengths {
    if mb.kind == MbKind::Skip && neighbor.kind == MbKind::Skip && mb.mvs[0] == neighbor.mvs[0] {
        return [0; 4];
    }
    std::array::from_fn(|along| strength(mb, block_at(edge, 0, along), neighbor, block_at(edge, 3, along)))
}

/// Strengths of an edge inside an inter macroblock.
fn inner_strengths(mb: &Macroblock, edge: Edge, number: usize) -> Strengths {
    if mb.coded & 15 == 0 && mb.kind == MbKind::Inter16x16 {
        return [0; 4];
    }
    std::array::from_fn(|along| {
        let [block, before] = [number, number - 1].map(|number| block_at(edge, number, along));
        strength(mb, block, mb, before)
    })
}
