//! The loop filter for 8-bit 4:2:0 pictures (`vp9_loopfilter.c`, `vpx_dsp/loopfilter.c`).

use super::bitstream::LOOP_FILTER_REFERENCE_DELTAS;
use super::block::{ModeGrid, ModeInfo};
use super::picture::{Picture, Plane};
use super::quantize::ac_quant;
use crate::codec::edge_filter::Limits;
use crate::codec::sample::Sample;
use crate::codec::tables::{BLOCK_16X16, MAX_LOOP_FILTER, NUM_8X8_HIGH, NUM_8X8_WIDE, TX_16X16, TX_4X4, TX_8X8};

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
    limits: Limits,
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
            limits: Limits::new(level, 0),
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
                    u8::filter_vertical(&mut plane.data, at, plane.stride, size, &[edges.limits], 8);
                }
                if edges.has_middle && !(self.is_chroma && column + 1 == self.modes.columns) {
                    u8::filter_vertical(&mut plane.data, at + 4, plane.stride, TX_4X4, &[edges.limits], 8);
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
                    u8::filter_horizontal(&mut plane.data, at, plane.stride, size, &[edges.limits], 8);
                }
                let is_last = row + 1 == self.modes.rows || column + 1 == self.modes.columns;
                if edges.has_middle && !(self.is_chroma && is_last) {
                    u8::filter_horizontal(
                        &mut plane.data,
                        at + 4 * plane.stride,
                        plane.stride,
                        TX_4X4,
                        &[edges.limits],
                        8,
                    );
                }
            }
        }
    }
}
