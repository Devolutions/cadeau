//! Prediction of the macroblocks, and addition of their residual.

use crate::common::frame::{FrameBuffer, PlaneBuffer};
use crate::common::intra::BlockNeighborhood;
use crate::common::modes::{BlockMode, MbEdges, MbMode, ModeInfo, RefFrame};
use crate::common::predict::{self, MbPosition, MotionConfig};
use crate::common::rows::{read_row, write_row};
use crate::common::transform::{
    idct_add_pair, idct_dc_add_pair, idct_dc_sum, idct_sum, inverse_walsh, inverse_walsh_dc,
};
use crate::decoder::tokens::{Block, BlockContent, Residual};

/// Decodes a macroblock, and empties `residual`.
///
/// `reference` is not used for an intra macroblock. `(mb_rows, mb_cols)` is the size of the frame.
pub(crate) fn reconstruct(
    frame: &mut FrameBuffer,
    reference: &FrameBuffer,
    position: MbPosition,
    info: &ModeInfo,
    motion_config: MotionConfig,
    (mb_rows, mb_cols): (usize, usize),
    mut residual: Option<&mut Residual>,
) {
    if info.ref_frame == RefFrame::Intra {
        predict_intra(frame, position, info, residual.as_deref_mut());
    } else {
        let edges = MbEdges::new(position.row, position.col, mb_rows, mb_cols);
        predict::predict_inter(frame, reference, position, info, motion_config, &edges);
    }
    if let Some(residual) = residual {
        add_residual(frame, position, info.mode, residual);
    }
}

/// Predicts an intra macroblock. Adds the luma residual of [`MbMode::Blocks`], because each block uses the ones before.
/// These blocks become empty.
pub(crate) fn predict_intra(
    frame: &mut FrameBuffer,
    position: MbPosition,
    info: &ModeInfo,
    residual: Option<&mut Residual>,
) {
    predict::predict_intra_chroma(frame, position, info.uv_mode);
    let luma = &mut frame.planes[0];
    if info.mode != MbMode::Blocks {
        predict::predict_intra_luma(luma, position, info.mode);
        return;
    }

    let position = luma.at(position.col * 16, position.row * 16);
    predict_blocks(
        luma,
        position,
        &info.block_modes,
        residual.map(|residual| &mut residual.y),
    );
}

/// Predicts the 4x4 blocks of a macroblock, and adds their residual.
///
/// Each block needs the samples of the one before. They stay in registers, because reading them just after they were written
/// makes the processor wait.
fn predict_blocks(
    luma: &mut PlaneBuffer,
    position: usize,
    modes: &[BlockMode; 16],
    mut residual: Option<&mut [Block; 16]>,
) {
    let stride = luma.stride;
    let samples = &mut luma.data;
    let row_above = position - stride;
    // The samples above each block of a row, and those on the right of the macroblock, which are the same for all rows.
    let mut above = [0, 1, 2, 3, 4].map(|col| u32::from_le_bytes(read_row(samples, row_above + 4 * col)));
    for (row, modes) in modes.chunks_exact(4).enumerate() {
        let position = position + 4 * row * stride;
        let mut left = (0..4).fold(0, |left, y| left << 8 | u32::from(samples[position + y * stride - 1]));
        let mut above_left = samples[position - stride - 1];
        for (col, &mode) in modes.iter().enumerate() {
            let neighbors = BlockNeighborhood::new(left, above_left, [above[col], above[col + 1]]);
            let mut block = neighbors.predict(mode);
            if let Some(residual) = &mut residual {
                let coefficients = &mut residual[4 * row + col];
                let Block { coeffs, content } = &*coefficients;
                block = match content {
                    BlockContent::Empty => block,
                    BlockContent::DcOnly => idct_dc_sum(coeffs[0], block),
                    BlockContent::Full => idct_sum(coeffs, block),
                };
                coefficients.clear();
            }
            for (y, row) in block.iter().enumerate() {
                write_row(samples, position + 4 * col + y * stride, row);
            }
            let rows = block.map(u32::from_le_bytes);
            left = rows.iter().fold(0, |left, row| left << 8 | row >> 24);
            above_left = (above[col] >> 24) as u8;
            above[col] = rows[3];
        }
    }
}

/// Adds the residual of a macroblock, except the one that [`predict_intra`] adds. The blocks become empty.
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
        add_blocks(luma, luma.at(col * 16, row * 16), 4, &mut residual.y);
    }
    for (plane, blocks) in chroma.iter_mut().zip(&mut residual.uv) {
        add_blocks(plane, plane.at(col * 8, row * 8), 2, blocks);
    }
}

/// Adds a square of blocks, `cols` per row.
fn add_blocks(plane: &mut PlaneBuffer, position: usize, cols: usize, blocks: &mut [Block]) {
    let stride = plane.stride;
    // Two blocks at once take as long as one.
    for (i, pair) in blocks.chunks_exact_mut(2).enumerate() {
        let position = position + 4 * (2 * i / cols * stride + 2 * i % cols);
        let [a, b] = pair else { continue };
        match (a.content, b.content) {
            (BlockContent::Empty, BlockContent::Empty) => continue,
            (BlockContent::Full, _) | (_, BlockContent::Full) => {
                idct_add_pair([&a.coeffs, &b.coeffs], &mut plane.data, position, stride);
            }
            _ => idct_dc_add_pair([a.coeffs[0], b.coeffs[0]], &mut plane.data, position, stride),
        }
        a.clear();
        b.clear();
    }
}
