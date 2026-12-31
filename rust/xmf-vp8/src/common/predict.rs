//! Prediction of whole macroblocks.

use core::ops::Range;

use crate::common::frame::{FrameBuffer, PlaneBuffer};
use crate::common::inter::{Interpolation, SubPixel};
use crate::common::intra::{BlockNeighborhood, Neighborhood};
use crate::common::modes::{MbEdges, MbMode, ModeInfo, Mv};
use crate::common::rows::read_row;

/// Sample above the frame.
const ABOVE: u8 = 127;
/// Sample on the left of the frame, except above its first row.
const LEFT: u8 = 129;

/// Writes the samples that intra prediction uses above the frame.
pub(crate) fn fill_above_frame(frame: &mut FrameBuffer) {
    for plane in &mut frame.planes {
        // Blocks of 4x4 samples use 4 more samples on the right.
        let start = plane.at(0, 0) - plane.stride - 1;
        plane.data[start..][..plane.width + 5].fill(ABOVE);
    }
}

/// Writes the samples that intra prediction uses on the left of a row of macroblocks.
pub(crate) fn fill_left_of_row(frame: &mut FrameBuffer, mb_row: usize) {
    for (p, plane) in frame.planes.iter_mut().enumerate() {
        let size = mb_size(p);
        let start = plane.at(0, mb_row * size) - 1;
        for row in plane.data[start..].chunks_mut(plane.stride).take(size) {
            row[0] = LEFT;
        }
    }
}

/// Writes the samples that intra prediction uses above and on the right of the next row of macroblocks.
pub(crate) fn extend_right_of_row(frame: &mut FrameBuffer, mb_row: usize) {
    let plane = &mut frame.planes[0];
    let end = plane.at(plane.width, mb_row * 16 + 15);
    let last = plane.data[end - 1];
    plane.data[end..][..4].fill(last);
}

/// Size of a macroblock in a plane.
pub(crate) fn mb_size(p: usize) -> usize {
    if p == 0 {
        16
    } else {
        8
    }
}

/// Position of a macroblock.
#[derive(Debug, Clone, Copy)]
pub(crate) struct MbPosition {
    pub(crate) row: usize,
    pub(crate) col: usize,
}

/// Predicts the chroma of an intra macroblock.
pub(crate) fn predict_intra_chroma(frame: &mut FrameBuffer, MbPosition { row, col }: MbPosition, mode: MbMode) {
    for plane in &mut frame.planes[1..] {
        let (position, stride) = (plane.at(col * 8, row * 8), plane.stride);
        Neighborhood::<8>::read(&plane.data, position, stride, row > 0, col > 0).predict(
            mode,
            &mut plane.data[position..],
            stride,
        );
    }
}

/// Predicts the luma of an intra macroblock, except for [`MbMode::Blocks`].
pub(crate) fn predict_intra_luma(luma: &mut PlaneBuffer, MbPosition { row, col }: MbPosition, mode: MbMode) {
    let (position, stride) = (luma.at(col * 16, row * 16), luma.stride);
    Neighborhood::<16>::read(&luma.data, position, stride, row > 0, col > 0).predict(
        mode,
        &mut luma.data[position..],
        stride,
    );
}

/// The samples above a macroblock, on its right.
///
/// All 4x4 blocks of the last column use them, because what is on their right comes later.
pub(crate) fn above_right(luma: &PlaneBuffer, position: usize) -> [u8; 4] {
    let mut samples = [0; 4];
    samples.copy_from_slice(&luma.data[position - luma.stride + 16..][..4]);
    samples
}

/// Reads the samples around a 4x4 luma block. `mb_position` is the start of the macroblock.
#[inline]
pub(crate) fn block_neighborhood(
    luma: &PlaneBuffer,
    mb_position: usize,
    block: usize,
    above_right: [u8; 4],
) -> BlockNeighborhood {
    let stride = luma.stride;
    let position = mb_position + block_offset(block, stride);
    let above_right = if block % 4 == 3 {
        above_right
    } else {
        // Not at the same time as the first ones: each block was written alone, and the processor would have to wait.
        read_row(&luma.data, position - stride + 4)
    };
    let left = (0..4).fold(0, |samples, y| {
        samples << 8 | u32::from(luma.data[position + y * stride - 1])
    });
    let above = [read_row(&luma.data, position - stride), above_right];
    BlockNeighborhood::new(left, luma.data[position - stride - 1], above.map(u32::from_le_bytes))
}

/// Offset of a 4x4 luma block from the start of its macroblock.
pub(crate) fn block_offset(block: usize, stride: usize) -> usize {
    4 * (block / 4 * stride + block % 4)
}

/// Copies macroblocks of a row, which do not move, from `reference`.
pub(crate) fn copy_macroblocks(
    frame: &mut FrameBuffer,
    reference: &FrameBuffer,
    mb_row: usize,
    mb_cols: &Range<usize>,
) {
    if mb_cols.is_empty() {
        return;
    }
    for (p, (dst, src)) in frame.planes.iter_mut().zip(&reference.planes).enumerate() {
        let size = mb_size(p);
        let (x, y) = (mb_cols.start * size, mb_row * size);
        let (from, to, stride) = (src.at(x, y), dst.at(x, y), dst.stride);
        let dst = dst.data[to..].chunks_mut(stride);
        for (dst, src) in dst.zip(src.data[from..].chunks(stride)).take(size) {
            let len = mb_cols.len() * size;
            dst[..len].copy_from_slice(&src[..len]);
        }
    }
}

/// How to use motion vectors.
#[derive(Debug, Clone, Copy)]
pub(crate) struct MotionConfig {
    pub(crate) interpolation: Interpolation,
    pub(crate) has_full_pixel_chroma: bool,
}

/// Predicts an inter macroblock from `reference`.
pub(crate) fn predict_inter(
    frame: &mut FrameBuffer,
    reference: &FrameBuffer,
    MbPosition { row, col }: MbPosition,
    info: &ModeInfo,
    config: MotionConfig,
    edges: &MbEdges,
) {
    let limits = MotionLimits::new(edges);
    let luma_mv = |mv: Mv| if info.must_clamp_mvs { limits.clamp(mv) } else { mv };
    let [dst_y, dst_uv @ ..] = &mut frame.planes;
    let [src_y, src_uv @ ..] = &reference.planes;
    let (x, y) = (col * 16, row * 16);

    if info.mode != MbMode::SplitMv {
        let mv = luma_mv(info.mv);
        predict_block::<16, 16>(dst_y, src_y, (x, y), mv, config);
        let mv = config.round_chroma(halve(mv));
        // Only out of the limits after rounding to whole pixels. libvpx then leaves what the buffer had.
        if limits.contains_chroma(mv) {
            for (dst, src) in dst_uv.iter_mut().zip(src_uv) {
                predict_block::<8, 8>(dst, src, (x / 2, y / 2), mv, config);
            }
        }
        return;
    }

    let mvs = &info.block_mvs;
    if info.partitioning < 3 {
        for block in [0, 2, 8, 10] {
            let at = (x + block % 4 * 4, y + block / 4 * 4);
            predict_block::<8, 8>(dst_y, src_y, at, luma_mv(mvs[block]), config);
        }
    } else {
        for block in (0..16).step_by(2) {
            let at = (x + block % 4 * 4, y + block / 4 * 4);
            predict_pair(dst_y, src_y, at, [mvs[block], mvs[block + 1]].map(luma_mv), config);
        }
    }

    for y4 in 0..2 {
        let chroma_mvs = [0, 1].map(|x4| {
            let first = y4 * 8 + x4 * 2;
            let blocks = [mvs[first], mvs[first + 1], mvs[first + 4], mvs[first + 5]];
            let mv = config.round_chroma(average(blocks));
            if info.must_clamp_mvs {
                limits.clamp_chroma(mv)
            } else {
                mv
            }
        });
        for (dst, src) in dst_uv.iter_mut().zip(src_uv) {
            predict_pair(dst, src, (x / 2, y / 2 + y4 * 4), chroma_mvs, config);
        }
    }
}

impl MotionConfig {
    fn round_chroma(self, mv: Mv) -> Mv {
        if self.has_full_pixel_chroma {
            Mv {
                row: mv.row & !7,
                col: mv.col & !7,
            }
        } else {
            mv
        }
    }
}

/// Chroma vector for a luma vector, rounded away from zero.
fn halve(mv: Mv) -> Mv {
    let halve = |value: i16| value.wrapping_add(1 | value >> 15) / 2;
    Mv {
        row: halve(mv.row),
        col: halve(mv.col),
    }
}

/// Chroma vector for the vectors of four luma blocks.
fn average(mvs: [Mv; 4]) -> Mv {
    let average = |component: fn(Mv) -> i16| {
        let sum: i32 = mvs.iter().map(|&mv| i32::from(component(mv))).sum();
        ((sum + if sum < 0 { -4 } else { 4 }) / 8) as i16
    };
    Mv {
        row: average(|mv| mv.row),
        col: average(|mv| mv.col),
    }
}

/// How far a vector can go out of the frame, with the border around it.
#[derive(Debug, Clone, Copy)]
struct MotionLimits {
    edges: MbEdges,
}

impl MotionLimits {
    /// Vectors that go further than this out of the frame are changed...
    const MARGIN_BEFORE: i32 = 19 << 3;
    const MARGIN_AFTER: i32 = 18 << 3;
    /// ... to this distance, where all samples are the same as at the edge.
    const CLAMPED: i32 = 16 << 3;

    fn new(edges: &MbEdges) -> Self {
        Self { edges: *edges }
    }

    /// `scale` is the size of a luma pixel, in pixels of the plane, halved for chroma.
    fn clamp_component(value: i16, min: i32, max: i32, scale: i32) -> i16 {
        let scaled = i32::from(value) * scale;
        if scaled < min - Self::MARGIN_BEFORE {
            ((min - Self::CLAMPED) / scale) as i16
        } else if scaled > max + Self::MARGIN_AFTER {
            ((max + Self::CLAMPED) / scale) as i16
        } else {
            value
        }
    }

    fn clamp_scaled(&self, mv: Mv, scale: i32) -> Mv {
        Mv {
            row: Self::clamp_component(mv.row, self.edges.top, self.edges.bottom, scale),
            col: Self::clamp_component(mv.col, self.edges.left, self.edges.right, scale),
        }
    }

    fn clamp(&self, mv: Mv) -> Mv {
        self.clamp_scaled(mv, 1)
    }

    fn clamp_chroma(&self, mv: Mv) -> Mv {
        self.clamp_scaled(mv, 2)
    }

    fn contains_chroma(&self, mv: Mv) -> bool {
        self.clamp_chroma(mv) == mv
    }
}

/// Predicts a block of `W` x `H` samples at (`x`, `y`) of a plane.
fn predict_block<const W: usize, const H: usize>(
    dst: &mut PlaneBuffer,
    src: &PlaneBuffer,
    (x, y): (usize, usize),
    mv: Mv,
    config: MotionConfig,
) {
    let (position, stride) = (dst.at(x, y), dst.stride);
    let at = SubPixel::new(src.at(x, y), stride, mv.row, mv.col);
    config
        .interpolation
        .predict::<W, H>(&src.data, stride, at, &mut dst.data[position..], stride);
}

/// Predicts two 4x4 blocks that are next to each other.
fn predict_pair(dst: &mut PlaneBuffer, src: &PlaneBuffer, (x, y): (usize, usize), mvs: [Mv; 2], config: MotionConfig) {
    if mvs[0] == mvs[1] {
        predict_block::<8, 4>(dst, src, (x, y), mvs[0], config);
    } else {
        predict_block::<4, 4>(dst, src, (x, y), mvs[0], config);
        predict_block::<4, 4>(dst, src, (x + 4, y), mvs[1], config);
    }
}
