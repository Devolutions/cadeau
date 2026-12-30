//! Intra prediction of the transforms of a block: `transform_block()` in section 5.11.35 of the specification.

use super::{Reconstruction, Surroundings};
use crate::block::{Block, ColourMap};
use crate::picture::Plane;
use crate::predict::intra::{
    predict, predict_direction, predict_filter, predict_palette, EdgeFilter, Edges, LumaDetail, Target,
};
use crate::sample::Sample;
use crate::types::{FilterIntraMode, IntraMode, TxSize};

/// How to predict a rectangle.
#[derive(Debug, Clone, Copy)]
pub(super) struct IntraPrediction {
    pub mode: IntraMode,
    pub angle_delta: i8,
    pub filter: Option<FilterIntraMode>,
}

impl<S: Sample> Reconstruction<'_, S> {
    /// Predicts the samples of a transform. The position is in units of 4 samples of the plane, in the tile.
    pub fn predict_intra(
        &mut self,
        block: &Block,
        around: &Surroundings,
        colours: &[ColourMap; 2],
        plane: usize,
        (row, column): (usize, usize),
        size: TxSize,
    ) {
        let plane_type = usize::from(plane > 0);
        let (first_row, first_column) = self.place(block, plane);
        if block.info.palette_sizes[plane_type] > 0 {
            let start = ((row - first_row) * ColourMap::STRIDE + column - first_column) * 4;
            let palette = block.palettes[plane].map(|colour| S::clip(colour.into(), 16));
            let mut target = self.target(plane, (row, column), size);
            let indices = &colours[plane_type].as_slice()[start..];
            predict_palette(&palette, indices, ColourMap::STRIDE, &mut target);
            return;
        }

        let mode = if plane == 0 {
            block.info.y_mode
        } else {
            block.info.uv_mode
        };
        let prediction = IntraPrediction {
            mode,
            angle_delta: block.angle_deltas[plane_type],
            filter: block.filter_intra.filter(|_| plane == 0),
        };
        let is_inside = (row > first_row, column > first_column);
        self.predict_rectangle(around, is_inside, plane, (row, column), size, prediction);
        if mode == IntraMode::Cfl && plane > 0 {
            self.add_luma_detail(block, plane, (row, column), size);
        }
    }

    fn target(&mut self, plane: usize, (row, column): (usize, usize), size: TxSize) -> Target<'_, S> {
        let start = self.position(plane, row * 4, column * 4);
        target(
            &mut self.planes[plane],
            self.frame.sequence.colour.bit_depth,
            start,
            size,
        )
    }

    /// `predict_intra()`. `is_inside` tells if the block has samples above the rectangle, and on its left.
    pub(super) fn predict_rectangle(
        &mut self,
        around: &Surroundings,
        is_inside: (bool, bool),
        plane: usize,
        (row, column): (usize, usize),
        size: TxSize,
        prediction: IntraPrediction,
    ) {
        let bit_depth = self.bit_depth();
        let plane_type = usize::from(plane > 0);
        let (width, height) = (size.width(), size.height());
        let (x, y) = self.shifts(plane);
        let side = self.frame.superblock4();
        let (super_row, super_column) = (row & ((side >> y) - 1), column & ((side >> x) - 1));

        // How many samples there are until the end of the frame.
        let columns_left = (((self.frame.columns - self.origin.1) * 4) >> x) - column * 4;
        let rows_left = (((self.frame.rows - self.origin.0) * 4) >> y) - row * 4;
        let done = &self.done[plane];
        let above_count = if !(around.has_above[plane_type] || is_inside.0) {
            0
        } else if done.has_above_right(super_row, super_column, size) {
            columns_left.min(2 * width)
        } else {
            columns_left.min(width)
        };
        let left_count = if !(around.has_left[plane_type] || is_inside.1) {
            0
        } else if done.has_below_left(super_row, super_column, size) {
            rows_left.min(2 * height)
        } else {
            rows_left.min(height)
        };

        let start = self.position(plane, row * 4, column * 4);
        let Plane { samples, stride, .. } = &self.planes[plane];
        let counts = (above_count, left_count);
        let edges = &mut self.scratch.edges;
        edges.load(samples, *stride, start, (width, height), counts, bit_depth);
        let has_edge_filter = self.frame.sequence.enable_intra_edge_filter;
        let mut target = target(&mut self.planes[plane], bit_depth, start, size);
        if let Some(filter) = prediction.filter {
            predict_filter(filter, edges, &mut target);
        } else if prediction.mode.is_directional() {
            let angle = prediction.mode.angle() + 3 * i32::from(prediction.angle_delta);
            let filter = has_edge_filter.then_some(EdgeFilter {
                is_smooth: around.is_smooth[plane_type],
                visible: (columns_left.min(width), rows_left.min(height)),
            });
            predict_direction(angle, filter, edges, &mut target);
        } else {
            predict(prediction.mode, edges, &mut target);
        }
    }

    /// Predict chroma from luma process
    fn add_luma_detail(&mut self, block: &Block, plane: usize, (row, column): (usize, usize), size: TxSize) {
        let (x, y) = self.shifts(plane);
        let alpha = i32::from(block.cfl_alphas[plane - 1]);
        // The luma samples end with the last transform that starts in the frame.
        let transform = block.transforms.size;
        let visible = |start: usize, length: usize, side: usize, end: usize, first: usize| {
            let count = length.min(end - start).next_multiple_of(side);
            (start + count - first) * 4
        };
        let (luma_row, luma_column) = self.place(block, 0);
        let (first_row, first_column) = (row << y, column << x);
        let block_size = block.info.size;
        let end = (self.frame.rows - self.origin.0, self.frame.columns - self.origin.1);
        let visible = (
            visible(
                luma_column,
                block_size.width4(),
                transform.width4(),
                end.1,
                first_column,
            ),
            visible(luma_row, block_size.height4(), transform.height4(), end.0, first_row),
        );
        let luma = &self.planes[0];
        let detail = LumaDetail::new(
            &luma.samples[self.position(0, first_row * 4, first_column * 4)..],
            luma.stride,
            (size.width(), size.height()),
            visible,
            x == 1,
        );
        detail.add(alpha, &mut self.target(plane, (row, column), size));
    }
}

/// The samples of a transform, from this position in the memory of the plane.
fn target<S: Sample>(plane: &mut Plane<S>, bit_depth: u8, start: usize, size: TxSize) -> Target<'_, S> {
    Target {
        samples: &mut plane.samples[start..],
        stride: plane.stride,
        width: size.width(),
        height: size.height(),
        bit_depth,
    }
}
