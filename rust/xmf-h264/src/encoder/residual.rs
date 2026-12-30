//! Residuals of the macroblocks: transform, quantization and reconstruction.

use super::macroblock::Macroblock;
use super::quantize::{
    dequantize, flat, has_chroma_dc, nonzero_count, quantize_chroma_dc, quantize_luma_dc, scan, scan_ac, transform_4x4,
    transform_8x8, weight, Block, FourBlocks, Quantizer,
};
use crate::common::interpolate;
use crate::common::tables::{BLOCK_TO_RASTER, CHROMA_QP, DEQUANTIZATION_4X4};
use crate::common::transform::{
    add_four_4x4, hadamard_2x2, hadamard_4x4, reconstruct_4x4, reconstruct_dc, reconstruct_four_4x4,
};

/// A 16x16 luma block.
pub(super) type Luma = [u8; 256];
/// An 8x8 block of Cb, then one of Cr.
pub(super) type Chroma = [u8; 128];

/// Positions of the 8x8 blocks in a [`Luma`].
const QUARTERS: [usize; 4] = [0, 8, 128, 136];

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
    let mut weights = [0; 4];
    for (i, at) in QUARTERS.into_iter().enumerate() {
        residual.luma[i] = transform_8x8(&source[at..], 16, &prediction[at..], 16);
        if quantizer.makes_zeros(&residual.luma[i]) {
            levels.luma[4 * i..4 * i + 4].fill([0; 16]);
            continue;
        }
        for (block, levels) in residual.luma[i].iter_mut().zip(&mut levels.luma[4 * i..]) {
            let largest = quantizer.block(block);
            if largest == 0 {
                *levels = [0; 16];
                continue;
            }
            *levels = scan(block);
            if largest > 1 {
                weights[i] += LARGE_WEIGHT;
            } else if weights[i] < MIN_LUMA_WEIGHT {
                weights[i] += weight(levels);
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
                mb.counts[usize::from(BLOCK_TO_RASTER[index])] = nonzero_count(&levels.luma[index]);
                dequantize(block, mb.qp);
            }
        } else {
            *blocks = [[0; 16]; 4];
        }
    }
}

/// Transforms and quantizes a chroma plane. Returns the coefficients for the inverse transform.
fn code_chroma_plane(
    source: &[u8],
    prediction: &[u8],
    plane: usize,
    mb: &mut Macroblock,
    levels: &mut Levels,
) -> FourBlocks {
    let intra = mb.kind.is_intra();
    let quantizer = Quantizer::new(mb.chroma_qp, intra);
    let mut blocks = transform_8x8(source, 8, prediction, 8);
    let mut dc = quantize_chroma_dc(&mut blocks, quantizer);
    levels.chroma_dc[plane] = dc;
    let mut total = 0;
    let is_zero = quantizer.makes_zeros(&blocks);
    if is_zero {
        levels.chroma[plane] = [[0; 16]; 4];
    }
    for (block, levels) in blocks.iter_mut().zip(&mut levels.chroma[plane]).filter(|_| !is_zero) {
        let largest = quantizer.block(block);
        if largest == 0 {
            *levels = [0; 16];
            continue;
        }
        *levels = scan_ac(block);
        if intra {
            total = MIN_CHROMA_WEIGHT;
        } else if largest > 1 {
            total += LARGE_WEIGHT;
        } else if total < MIN_CHROMA_WEIGHT {
            total += weight(levels);
        }
    }
    let count_at = |block: usize| 16 + 2 * plane + block / 2 * 4 + block % 2;
    if total < MIN_CHROMA_WEIGHT {
        blocks = [[0; 16]; 4];
        for block in 0..4 {
            mb.counts[count_at(block)] = 0;
        }
    } else {
        for (i, block) in blocks.iter_mut().enumerate() {
            mb.counts[count_at(i)] = nonzero_count(&levels.chroma[plane][i]);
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
    blocks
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
    for (plane, out) in out.into_iter().enumerate() {
        let (source, prediction) = (&source[64 * plane..], &prediction[64 * plane..]);
        let blocks = code_chroma_plane(source, prediction, plane, mb, levels);
        reconstruct_four_4x4(flat(&blocks), prediction, 8, out, stride);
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
    for plane in 0..2 {
        let (source, prediction) = (&source.1[64 * plane..], &prediction.1[64 * plane..]);
        residual.chroma[plane] = code_chroma_plane(source, prediction, plane, mb, levels);
    }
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
    interpolate::copy(prediction.0, 16, luma, strides[0], [16, 16]);
    for (i, at) in QUARTERS.into_iter().enumerate() {
        if coded & (1 << i) != 0 {
            let out = &mut luma[at / 16 * strides[0] + at % 16..];
            add_four_4x4(flat(&residual.luma[i]), out, strides[0]);
        }
    }
    for (plane, out) in [cb, cr].into_iter().enumerate() {
        interpolate::copy(&prediction.1[64 * plane..], 8, out, strides[1], [8, 8]);
        if coded >> 4 != 0 {
            add_four_4x4(flat(&residual.chroma[plane]), out, strides[1]);
        }
    }
}

/// Whether the difference with the prediction is small enough to skip the macroblock.
pub(super) fn can_skip(source: (&Luma, &Chroma), prediction: (&Luma, &Chroma), qp: u8) -> bool {
    // Whether the coefficients become zeros, or a few ones.
    let is_small = |mut blocks: FourBlocks, quantizer: Quantizer, total: &mut i32, limit: i32, chroma: bool| {
        quantizer.makes_zeros(&blocks)
            || blocks.iter_mut().all(|block| {
                let largest = quantizer.block(block);
                if largest == 1 {
                    *total += weight(&if chroma { scan_ac(block) } else { scan(block) });
                }
                largest <= 1 && *total < limit
            })
    };
    let quantizer = Quantizer::new(qp, false);
    let mut total = 0;
    let small_luma = QUARTERS.into_iter().all(|at| {
        let blocks = transform_8x8(&source.0[at..], 16, &prediction.0[at..], 16);
        is_small(blocks, quantizer, &mut total, MIN_LUMA_WEIGHT, false)
    });
    let quantizer = Quantizer::new(CHROMA_QP[usize::from(qp)], false);
    small_luma
        && [0, 64].into_iter().all(|at| {
            let blocks = transform_8x8(&source.1[at..], 8, &prediction.1[at..], 8);
            !has_chroma_dc(&blocks, quantizer) && is_small(blocks, quantizer, &mut 0, MIN_CHROMA_WEIGHT, true)
        })
}
