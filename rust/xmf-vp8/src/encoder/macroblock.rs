//! Encoding of a macroblock whose modes are chosen: residual, quantization and reconstruction.

use bytemuck::{cast, cast_ref};
use wide::{i16x8, u8x16};

use crate::common::frame::{FrameBuffer, PlaneBuffer};
use crate::common::modes::{BlockMode, MbMode, ModeInfo};
use crate::common::predict::{self, MbPosition};
use crate::common::rows::{load_row, write_row};
use crate::common::transform::{
    idct_add, idct_add_pair, idct_dc_add, idct_dc_add_pair, inverse_walsh, inverse_walsh_dc,
};
use crate::encoder::distortion::{chroma_sad, half_block_sads};
use crate::encoder::quantizer::{BlockQuantizer, QuantizedBlock, Quantizer};
use crate::encoder::source::SourceMb;
use crate::encoder::tokens::QuantizedMb;
use crate::encoder::transform::{dct, dct_8x8, first_coeffs_8x8, walsh};

/// Differences between an 8x8 block and its prediction, by row.
#[inline]
fn residual_8x8(src: &[u8], src_stride: usize, prediction: &[u8], stride: usize) -> [i16x8; 8] {
    let load = |samples: &[u8], position: usize| i16x8::from_u8x16_low(load_row::<8>(samples, position));
    [0, 1, 2, 3, 4, 5, 6, 7].map(|y| load(src, y * src_stride) - load(prediction, y * stride))
}

/// Adds the residual of a block to its prediction.
#[inline]
fn add_block(block: &QuantizedBlock, samples: &mut [u8], position: usize, stride: usize) {
    if block.len > 1 {
        idct_add(cast_ref(&block.coeffs), samples, position, stride);
    } else if block.first_coeff() != 0 {
        idct_dc_add(block.first_coeff(), samples, position, stride);
    }
}

/// Same as [`add_block`] for two blocks side by side, which take as long as one.
#[inline]
fn add_pair([a, b]: [&QuantizedBlock; 2], samples: &mut [u8], position: usize, stride: usize) {
    let first_coeffs = [a.first_coeff(), b.first_coeff()];
    if a.len.max(b.len) > 1 {
        idct_add_pair([cast_ref(&a.coeffs), cast_ref(&b.coeffs)], samples, position, stride);
    } else if first_coeffs != [0; 2] {
        idct_dc_add_pair(first_coeffs, samples, position, stride);
    }
}

/// Encodes the luma of a macroblock whose prediction is in the frame, and adds the residual to the prediction.
pub(crate) fn encode_luma(
    src: &SourceMb,
    luma: &mut PlaneBuffer,
    MbPosition { row, col }: MbPosition,
    quantizer: &Quantizer,
    output: &mut QuantizedMb,
) {
    let (position, stride) = (luma.at(col * 16, row * 16), luma.stride);
    let dst = &mut luma.data[position..];
    let sads = half_block_sads(&src.y, dst, stride);
    if sads == [[0; 2]; 4] {
        // Common on screens.
        output.y2 = Some(QuantizedBlock::default());
        output.y = [QuantizedBlock::default(); 16];
        return;
    }
    let max_empty_sad = quantizer.y1.max_empty_sads[0];
    let mut first_coeffs = [0; 16];
    // Blocks with small differences only need their first coefficient. They are common, and this is faster.
    let mut is_empty = [false; 16];
    for first_block in [0, 2, 8, 10] {
        let residual = residual_8x8(
            &src.y[predict::block_offset(first_block, 16)..],
            16,
            &dst[predict::block_offset(first_block, stride)..],
            stride,
        );
        let blocks = [0, 1, 4, 5].map(|block| first_block + block);
        let (row, column) = (first_block / 4, first_block % 4 / 2);
        if sads[row][column].max(sads[row + 1][column]) <= max_empty_sad {
            for (block, first_coeff) in blocks.into_iter().zip(first_coeffs_8x8(residual)) {
                first_coeffs[block] = first_coeff;
                is_empty[block] = true;
            }
        } else {
            for (block, coeffs) in blocks.into_iter().zip(dct_8x8(residual)) {
                first_coeffs[block] = coeffs[0].to_array()[0];
                output.y[block] = quantizer.y1.quantize(coeffs);
            }
        }
    }
    let y2 = quantizer.y2.quantize(cast(walsh(&first_coeffs)));
    if y2.len == 0 && is_empty == [true; 16] {
        output.y2 = Some(y2);
        output.y = [QuantizedBlock::default(); 16];
        return;
    }
    let first_coeffs = if y2.len > 1 {
        inverse_walsh(cast_ref(&y2.coeffs))
    } else {
        [inverse_walsh_dc(y2.first_coeff()); 16]
    };
    output.y2 = Some(y2);
    for (block, output) in output.y.iter_mut().enumerate() {
        if is_empty[block] {
            *output = QuantizedBlock::default();
        }
        output.set_first_coeff(first_coeffs[block]);
    }
    for (pair, blocks) in output.y.chunks_exact(2).enumerate() {
        let position = predict::block_offset(2 * pair, stride);
        add_pair([&blocks[0], &blocks[1]], dst, position, stride);
    }
}

/// Encodes the chroma of a macroblock whose prediction is in the frame, and adds the residual to the prediction.
pub(crate) fn encode_chroma(
    src: &SourceMb,
    frame: &mut FrameBuffer,
    MbPosition { row, col }: MbPosition,
    quantizer: &Quantizer,
    output: &mut QuantizedMb,
) {
    let planes = frame.planes[1..].iter_mut().zip(&src.uv).zip(&mut output.uv);
    for ((plane, src), output) in planes {
        let (position, stride) = (plane.at(col * 8, row * 8), plane.stride);
        let dst = &mut plane.data[position..];
        if chroma_sad(src, dst, stride) <= quantizer.uv.max_empty_sads[1] {
            *output = [QuantizedBlock::default(); 4];
            continue;
        }
        let coeffs = dct_8x8(residual_8x8(src, 8, dst, stride));
        *output = coeffs.map(|coeffs| quantizer.uv.quantize(coeffs));
        let [a, b, c, d] = &*output;
        add_pair([a, b], dst, 0, stride);
        add_pair([c, d], dst, 4 * stride, stride);
    }
}

/// Predicts and encodes a 4x4 luma block.
pub(crate) fn encode_block(
    src: &SourceMb,
    luma: &mut PlaneBuffer,
    mb_position: usize,
    block: usize,
    prediction: &[[u8; 4]; 4],
    quantizer: &BlockQuantizer,
) -> QuantizedBlock {
    let stride = luma.stride;
    let position = mb_position + predict::block_offset(block, stride);
    for (y, row) in prediction.iter().enumerate() {
        write_row(&mut luma.data, position + y * stride, row);
    }
    let (src, prediction): (u8x16, u8x16) = (cast(src.block(block)), cast(*prediction));
    let residual = [
        i16x8::from_u8x16_low(src) - i16x8::from_u8x16_low(prediction),
        i16x8::from_u8x16_high(src) - i16x8::from_u8x16_high(prediction),
    ];
    let quantized = quantizer.quantize(dct(residual));
    add_block(&quantized, &mut luma.data, position, stride);
    quantized
}

/// Encodes an intra macroblock.
pub(crate) fn encode_intra(
    src: &SourceMb,
    frame: &mut FrameBuffer,
    position: MbPosition,
    info: &ModeInfo,
    quantizer: &Quantizer,
    output: &mut QuantizedMb,
) {
    predict::predict_intra_chroma(frame, position, info.uv_mode);
    encode_chroma(src, frame, position, quantizer, output);

    let luma = &mut frame.planes[0];
    if info.mode != MbMode::Blocks {
        predict::predict_intra_luma(luma, position, info.mode);
        encode_luma(src, luma, position, quantizer, output);
        return;
    }
    output.y2 = None;
    let mb_position = luma.at(position.col * 16, position.row * 16);
    encode_blocks(src, luma, mb_position, &info.block_modes, &quantizer.y1, &mut output.y);
}

fn encode_blocks(
    src: &SourceMb,
    luma: &mut PlaneBuffer,
    mb_position: usize,
    modes: &[BlockMode; 16],
    quantizer: &BlockQuantizer,
    output: &mut [QuantizedBlock; 16],
) {
    let above_right = predict::above_right(luma, mb_position);
    for (block, (&mode, output)) in modes.iter().zip(output).enumerate() {
        let prediction = predict::block_neighborhood(luma, mb_position, block, above_right).predict(mode);
        *output = encode_block(src, luma, mb_position, block, &prediction, quantizer);
    }
}
