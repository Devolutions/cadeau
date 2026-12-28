//! Encoding of a macroblock whose modes are chosen: residual, quantization and reconstruction.

use wide::{i16x8, u8x16};

use crate::common::frame::{FrameBuffer, PlaneBuffer};
use crate::common::modes::{BlockMode, MbMode, ModeInfo};
use crate::common::predict::{self, MbPosition};
use crate::common::transform::{idct_add, idct_dc_add, inverse_walsh, inverse_walsh_dc};
use crate::encoder::quantizer::{BlockQuantizer, QuantizedBlock, Quantizer};
use crate::encoder::source::SourceMb;
use crate::encoder::tokens::QuantizedMb;
use crate::encoder::transform::{dct, dct_8x8, walsh};

/// Transforms the differences between an 8x8 block and its prediction. Returns the coefficients of its 4x4 blocks.
#[inline]
fn transform_8x8(src: &[u8], src_stride: usize, prediction: &[u8], stride: usize) -> [[i16; 16]; 4] {
    let load = |samples: &[u8], start: usize| {
        let mut row = [0; 16];
        row[..8].copy_from_slice(&samples[start..][..8]);
        i16x8::from_u8x16_low(u8x16::new(row))
    };
    dct_8x8([0, 1, 2, 3, 4, 5, 6, 7].map(|y| load(src, y * src_stride) - load(prediction, y * stride)))
}

/// Adds the residual of a block to its prediction.
#[inline]
fn add_block(block: &QuantizedBlock, dst: &mut [u8], stride: usize) {
    if block.len > 1 {
        idct_add(&block.coeffs, dst, stride);
    } else if block.coeffs[0] != 0 {
        idct_dc_add(block.coeffs[0], dst, stride);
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
    let mut coeffs = [[0; 16]; 16];
    for first_block in [0, 2, 8, 10] {
        let src = &src.y[predict::block_offset(first_block, 16)..];
        let prediction = &dst[predict::block_offset(first_block, stride)..];
        let [above_left, above_right, below_left, below_right] = transform_8x8(src, 16, prediction, stride);
        coeffs[first_block] = above_left;
        coeffs[first_block + 1] = above_right;
        coeffs[first_block + 4] = below_left;
        coeffs[first_block + 5] = below_right;
    }
    let y2 = quantizer.y2.quantize(&walsh(&coeffs.map(|coeffs| coeffs[0])));
    let first_coeffs = if y2.len > 1 {
        inverse_walsh(&y2.coeffs)
    } else {
        [inverse_walsh_dc(y2.coeffs[0]); 16]
    };
    output.y2 = Some(y2);
    for (block, (output, coeffs)) in output.y.iter_mut().zip(&coeffs).enumerate() {
        *output = quantizer.y1.quantize(coeffs);
        output.coeffs[0] = first_coeffs[block];
        add_block(output, &mut dst[predict::block_offset(block, stride)..], stride);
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
        let coeffs = transform_8x8(src, 8, dst, stride);
        for (block, (output, coeffs)) in output.iter_mut().zip(&coeffs).enumerate() {
            *output = quantizer.uv.quantize(coeffs);
            add_block(output, &mut dst[4 * (block / 2 * stride + block % 2)..], stride);
        }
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
    let dst = &mut luma.data[mb_position + predict::block_offset(block, stride)..];
    for (dst, row) in dst.chunks_mut(stride).zip(prediction) {
        dst[..4].copy_from_slice(row);
    }
    let src = src.block(block);
    let residual = core::array::from_fn(|i| i16::from(src[i / 4][i % 4]) - i16::from(prediction[i / 4][i % 4]));
    let quantized = quantizer.quantize(&dct(&residual));
    add_block(&quantized, dst, stride);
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
