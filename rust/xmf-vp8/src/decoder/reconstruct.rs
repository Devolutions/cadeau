//! Prediction of the macroblocks, and addition of their residual.

use crate::common::frame::{FrameBuffer, PlaneBuffer};
use crate::common::modes::{MbMode, ModeInfo};
use crate::common::predict::{self, MbPosition};
use crate::common::rows::write_row;
use crate::common::transform::{
    idct_add, idct_add_pair, idct_dc_add, idct_dc_add_pair, inverse_walsh, inverse_walsh_dc,
};
use crate::decoder::tokens::{Block, BlockContent, Residual};

/// Predicts an intra macroblock. Adds the luma residual of [`MbMode::Blocks`], because each block uses the ones before.
pub(crate) fn predict_intra(
    frame: &mut FrameBuffer,
    position: MbPosition,
    info: &ModeInfo,
    residual: Option<&Residual>,
) {
    predict::predict_intra_chroma(frame, position, info.uv_mode);
    let luma = &mut frame.planes[0];
    if info.mode != MbMode::Blocks {
        predict::predict_intra_luma(luma, position, info.mode);
        return;
    }

    let (position, stride) = (luma.at(position.col * 16, position.row * 16), luma.stride);
    let above_right = predict::above_right(luma, position);
    for (block, &mode) in info.block_modes.iter().enumerate() {
        let rows = predict::block_neighborhood(luma, position, block, above_right).predict(mode);
        let position = position + predict::block_offset(block, stride);
        for (y, row) in rows.iter().enumerate() {
            write_row(&mut luma.data, position + y * stride, row);
        }
        if let Some(residual) = residual {
            add_block(&residual.y[block], &mut luma.data, position, stride);
        }
    }
}

/// Adds the residual of a macroblock, except the one that [`predict_intra`] adds.
pub(crate) fn add_residual(
    frame: &mut FrameBuffer,
    MbPosition { row, col }: MbPosition,
    mode: MbMode,
    residual: &mut Residual,
) {
    if let Some(y2) = &residual.y2 {
        let dcs = match y2.content {
            BlockContent::Full => inverse_walsh(&y2.coeffs),
            _ => [inverse_walsh_dc(y2.coeffs[0]); 16],
        };
        for (block, dc) in residual.y.iter_mut().zip(dcs) {
            block.coeffs[0] = dc;
            if block.content == BlockContent::Empty {
                block.content = BlockContent::DcOnly;
            }
        }
    }
    let [luma, chroma @ ..] = &mut frame.planes;
    if mode != MbMode::Blocks {
        add_blocks(luma, luma.at(col * 16, row * 16), 4, &residual.y);
    }
    for (plane, blocks) in chroma.iter_mut().zip(&residual.uv) {
        add_blocks(plane, plane.at(col * 8, row * 8), 2, blocks);
    }
}

/// Adds a square of blocks, `cols` per row.
fn add_blocks(plane: &mut PlaneBuffer, position: usize, cols: usize, blocks: &[Block]) {
    let stride = plane.stride;
    // Two blocks at once take as long as one.
    for (i, pair) in blocks.chunks_exact(2).enumerate() {
        let position = position + 4 * (2 * i / cols * stride + 2 * i % cols);
        let [a, b] = [&pair[0], &pair[1]];
        match (a.content, b.content) {
            (BlockContent::Empty, BlockContent::Empty) => {}
            (BlockContent::Full, _) | (_, BlockContent::Full) => {
                idct_add_pair([&a.coeffs, &b.coeffs], &mut plane.data, position, stride);
            }
            _ => idct_dc_add_pair([a.coeffs[0], b.coeffs[0]], &mut plane.data, position, stride),
        }
    }
}

fn add_block(block: &Block, samples: &mut [u8], position: usize, stride: usize) {
    match block.content {
        BlockContent::Empty => {}
        BlockContent::DcOnly => idct_dc_add(block.coeffs[0], samples, position, stride),
        BlockContent::Full => idct_add(&block.coeffs, samples, position, stride),
    }
}
