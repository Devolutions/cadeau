//! Residuals of the macroblocks: transform, quantization and reconstruction.

use super::macroblock::Macroblock;
use super::quantize::{
    code_chroma, code_luma, dequantize, flat, nonzero_count, quantize_luma_dc, scan, scan_ac, transform_4x4,
    transform_8x8, weight, Block, FourBlocks, Nonzero, Quantizer,
};
use crate::common::interpolate;
use crate::common::tables::{BLOCK_TO_RASTER, CHROMA_QP, DEQUANTIZATION_4X4};
use crate::common::transform::{hadamard_2x2, hadamard_4x4, reconstruct_4x4, reconstruct_dc, reconstruct_four_4x4};

/// A 16x16 luma block.
pub(super) type Luma = [u8; 256];
/// An 8x8 block of Cb, then one of Cr.
pub(super) type Chroma = [u8; 128];

/// Positions of the 8x8 blocks in a [`Luma`].
pub(super) const QUARTERS: [usize; 4] = [0, 8, 128, 136];

/// Below this weight, the coefficients of a macroblock are not worth their bits.
const MIN_LUMA_WEIGHT: i32 = 6;
/// The same for an 8x8 block of luma.
const MIN_QUARTER_WEIGHT: i32 = 4;
/// The same for a chroma plane.
const MIN_CHROMA_WEIGHT: i32 = 7;
/// Weight of a block with values above 1.
const LARGE_WEIGHT: i32 = 9;

/// Coded blocks: chroma with DC coefficients only.
const CHROMA_DC_CODED: u8 = 0x10;
/// Coded blocks: chroma with all the coefficients.
const CHROMA_AC_CODED: u8 = 0x20;

/// Quantized coefficients in the order of the stream.
#[derive(Debug, Clone, Default)]
pub(super) struct Levels {
    pub(super) luma_dc: Block,
    /// All the coefficients, or those after the first one in an Intra 16x16 macroblock.
    pub(super) luma: [Block; 16],
    pub(super) chroma_dc: [[i16; 4]; 2],
    pub(super) chroma: [[Block; 4]; 2],
}

/// Coefficients of an inter macroblock, ready for the inverse transform.
#[derive(Debug, Clone, Default)]
pub(super) struct Residual {
    luma: [FourBlocks; 4],
    chroma: [FourBlocks; 2],
}

/// Codes an Intra 16x16 macroblock, and writes its reconstruction to `out`.
pub(super) fn code_intra_16x16(
    source: &Luma,
    prediction: &Luma,
    mb: &mut Macroblock,
    levels: &mut Levels,
    out: &mut [u8],
    stride: usize,
) {
    let quantizer = Quantizer::new(mb.qp, true);
    let mut blocks = QUARTERS.map(|at| transform_8x8(&source[at..], 16, &prediction[at..], 16));
    let mut dc = quantize_luma_dc(&blocks, quantizer);
    levels.luma_dc = scan(&dc);
    let has_dc = levels.luma_dc != [0; 16];
    let mut has_ac = false;
    for (i, block) in blocks.iter_mut().flatten().enumerate() {
        quantizer.block(block);
        levels.luma[i] = scan_ac(block);
        let count = nonzero_count(&levels.luma[i]);
        mb.counts[usize::from(BLOCK_TO_RASTER[i])] = count;
        has_ac |= count > 0;
    }
    if has_dc {
        dequantize_luma_dc(&mut dc, mb.qp);
    }
    if has_ac {
        mb.coded = 15;
        for (i, block) in blocks.iter_mut().flatten().enumerate() {
            dequantize(block, mb.qp);
            block[0] = dc[usize::from(BLOCK_TO_RASTER[i])];
        }
        for (blocks, at) in blocks.iter().zip(QUARTERS) {
            let out = &mut out[at / 16 * stride + at % 16..];
            reconstruct_four_4x4(flat(blocks), &prediction[at..], 16, out, stride);
        }
    } else if has_dc {
        reconstruct_dc::<4>(&dc, prediction, 16, out, stride);
    } else {
        interpolate::copy(prediction, 16, out, stride, [16, 16]);
    }
}

fn dequantize_luma_dc(dc: &mut Block, qp: u8) {
    hadamard_4x4(dc);
    let step = DEQUANTIZATION_4X4[usize::from(qp)][0];
    if qp < 12 {
        let step = i32::from(DEQUANTIZATION_4X4[usize::from(qp % 6)][0]);
        let shift = 2 - qp / 6;
        for value in dc {
            *value = ((i32::from(*value) * step + (1 << (shift - 1))) >> shift) as i16;
        }
    } else {
        for value in dc {
            *value = value.wrapping_mul((step >> 2) as i16);
        }
    }
}

/// Codes the 4x4 block `index` (in the order of the stream) of an Intra 4x4 macroblock, and writes its reconstruction to
/// `out`.
#[inline]
pub(super) fn code_intra_4x4(
    source: &[u8],
    prediction: &[[u8; 4]; 4],
    index: usize,
    mb: &mut Macroblock,
    levels: &mut Levels,
    out: &mut [u8],
    stride: usize,
) {
    let mut block = transform_4x4(source, 16, prediction);
    Quantizer::new(mb.qp, true).block(&mut block);
    levels.luma[index] = scan(&block);
    let count = nonzero_count(&levels.luma[index]);
    mb.counts[usize::from(BLOCK_TO_RASTER[index])] = count;
    if count > 0 {
        mb.coded |= 1 << (index / 4);
        dequantize(&mut block, mb.qp);
        reconstruct_4x4(&block, bytemuck::cast_slice(prediction), 4, out, stride);
    } else {
        for (y, row) in prediction.iter().enumerate() {
            out[y * stride..][..4].copy_from_slice(row);
        }
    }
}

/// Transforms and quantizes the luma of an inter macroblock.
fn code_inter_luma(
    source: &Luma,
    prediction: &Luma,
    mb: &mut Macroblock,
    levels: &mut Levels,
    residual: &mut Residual,
) {
    let quantizer = Quantizer::new(mb.qp, false);
    let found = code_luma(
        source,
        prediction,
        quantizer,
        false,
        &mut residual.luma,
        &mut levels.luma,
    );
    let mut weights = [0; 4];
    for (total, found) in weights.iter_mut().zip(found) {
        for (mask, is_large) in found.masks.into_iter().zip(found.large) {
            if is_large {
                *total += LARGE_WEIGHT;
            } else if *total < MIN_LUMA_WEIGHT {
                *total += weight(mask);
            }
        }
    }
    mb.counts[..16].fill(0);
    let worth_it = weights.iter().sum::<i32>() >= MIN_LUMA_WEIGHT;
    for (i, blocks) in residual.luma.iter_mut().enumerate() {
        if worth_it && weights[i] >= MIN_QUARTER_WEIGHT {
            mb.coded |= 1 << i;
            for (j, block) in blocks.iter_mut().enumerate() {
                let index = 4 * i + j;
                mb.counts[usize::from(BLOCK_TO_RASTER[index])] = found[i].masks[j].count_ones() as i8;
                dequantize(block, mb.qp);
            }
        } else {
            *blocks = [[0; 16]; 4];
        }
    }
}

/// Transforms and quantizes the chroma. `blocks` receives the coefficients for the inverse transform.
fn code_chroma_planes(
    source: &Chroma,
    prediction: &Chroma,
    mb: &mut Macroblock,
    levels: &mut Levels,
    blocks: &mut [FourBlocks; 2],
) {
    let quantizer = Quantizer::new(mb.chroma_qp, mb.kind.is_intra());
    let found = code_chroma(
        source,
        prediction,
        quantizer,
        &mut levels.chroma_dc,
        blocks,
        &mut levels.chroma,
    );
    for (plane, (blocks, found)) in blocks.iter_mut().zip(found).enumerate() {
        choose_chroma_levels(plane, found, levels.chroma_dc[plane], mb, blocks);
    }
}

/// Chooses which levels of a chroma plane are worth their bits, and multiplies them by the steps of the quantizer.
fn choose_chroma_levels(plane: usize, found: Nonzero, mut dc: [i16; 4], mb: &mut Macroblock, blocks: &mut FourBlocks) {
    let intra = mb.kind.is_intra();
    let mut total = 0;
    for (mask, is_large) in found.masks.into_iter().zip(found.large).filter(|(mask, _)| *mask != 0) {
        if intra {
            total = MIN_CHROMA_WEIGHT;
        } else if is_large {
            total += LARGE_WEIGHT;
        } else if total < MIN_CHROMA_WEIGHT {
            total += weight(mask);
        }
    }
    let count_at = |block: usize| 16 + 2 * plane + block / 2 * 4 + block % 2;
    if total < MIN_CHROMA_WEIGHT {
        *blocks = [[0; 16]; 4];
        for block in 0..4 {
            mb.counts[count_at(block)] = 0;
        }
    } else {
        for (i, block) in blocks.iter_mut().enumerate() {
            mb.counts[count_at(i)] = found.masks[i].count_ones() as i8;
            dequantize(block, mb.chroma_qp);
        }
        mb.coded = mb.coded & 15 | CHROMA_AC_CODED;
    }
    if dc != [0; 4] {
        if mb.coded >> 4 != 2 {
            mb.coded |= CHROMA_DC_CODED;
        }
        hadamard_2x2(&mut dc);
        let step = i32::from(DEQUANTIZATION_4X4[usize::from(mb.chroma_qp)][0]);
        for (block, dc) in blocks.iter_mut().zip(dc) {
            block[0] = ((i32::from(dc) * step) >> 1) as i16;
        }
    }
}

/// Codes the chroma of an intra macroblock, and writes its reconstruction to `out`.
pub(super) fn code_intra_chroma(
    source: &Chroma,
    prediction: &Chroma,
    mb: &mut Macroblock,
    levels: &mut Levels,
    out: [&mut [u8]; 2],
    stride: usize,
) {
    let mut blocks = [FourBlocks::default(); 2];
    code_chroma_planes(source, prediction, mb, levels, &mut blocks);
    for (plane, out) in out.into_iter().enumerate() {
        reconstruct_four_4x4(flat(&blocks[plane]), &prediction[64 * plane..], 8, out, stride);
    }
}

/// Codes an inter macroblock. [`reconstruct_inter`] then makes the reconstruction.
pub(super) fn code_inter(
    source: (&Luma, &Chroma),
    prediction: (&Luma, &Chroma),
    mb: &mut Macroblock,
    levels: &mut Levels,
    residual: &mut Residual,
) {
    mb.coded = 0;
    code_inter_luma(source.0, prediction.0, mb, levels, residual);
    code_chroma_planes(source.1, prediction.1, mb, levels, &mut residual.chroma);
}

/// Writes the reconstruction of an inter macroblock to `out`.
pub(super) fn reconstruct_inter(
    prediction: (&Luma, &Chroma),
    residual: &Residual,
    coded: u8,
    out: [&mut [u8]; 3],
    strides: [usize; 2],
) {
    let [luma, cb, cr] = out;
    for (i, at) in QUARTERS.into_iter().enumerate() {
        let (prediction, out) = (&prediction.0[at..], &mut luma[at / 16 * strides[0] + at % 16..]);
        if coded & (1 << i) != 0 {
            reconstruct_four_4x4(flat(&residual.luma[i]), prediction, 16, out, strides[0]);
        } else {
            interpolate::copy(prediction, 16, out, strides[0], [8, 8]);
        }
    }
    for (plane, out) in [cb, cr].into_iter().enumerate() {
        let prediction = &prediction.1[64 * plane..];
        if coded >> 4 != 0 {
            reconstruct_four_4x4(flat(&residual.chroma[plane]), prediction, 8, out, strides[1]);
        } else {
            interpolate::copy(prediction, 8, out, strides[1], [8, 8]);
        }
    }
}

/// Whether the difference with the prediction is small enough to skip the macroblock.
pub(super) fn can_skip(source: (&Luma, &Chroma), prediction: (&Luma, &Chroma), qp: u8) -> bool {
    // Whether the levels are zeros, or a few ones.
    let is_small = |found: &[Nonzero], limit: i32| {
        found.iter().all(|found| found.large == [false; 4])
            && found.iter().flat_map(|found| found.masks).map(weight).sum::<i32>() < limit
    };
    // The levels are not kept.
    let (mut blocks, mut levels) = ([FourBlocks::default(); 4], [Block::default(); 16]);
    let quantizer = Quantizer::new(qp, false);
    let found = code_luma(source.0, prediction.0, quantizer, true, &mut blocks, &mut levels);
    if !is_small(&found, MIN_LUMA_WEIGHT) {
        return false;
    }
    let (mut dc, mut blocks, mut levels) = <([_; 2], [_; 2], [_; 2])>::default();
    let quantizer = Quantizer::new(CHROMA_QP[usize::from(qp)], false);
    let found = code_chroma(source.1, prediction.1, quantizer, &mut dc, &mut blocks, &mut levels);
    dc == [[0; 4]; 2] && found.iter().all(|found| is_small(&[*found], MIN_CHROMA_WEIGHT))
}
