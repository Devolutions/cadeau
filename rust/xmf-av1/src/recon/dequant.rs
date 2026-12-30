//! From the levels of the stream to the coefficients of the transforms: section 7.12.3 of the specification.

use super::Reconstruction;
use crate::block::Block;
use crate::picture::Plane;
use crate::sample::Sample;
use crate::tables::matrix;
use crate::tables::quantizer::{ac_step, dc_step};
use crate::transform::InverseTransform;
use crate::types::{TxSize, TxType};

/// Fraction bits of the weights of the matrices.
const WEIGHT_BITS: u32 = 5;

/// Quantizer of a plane of a block.
#[derive(Debug, Clone, Copy, Default)]
pub struct Dequantizer {
    /// Steps of the first coefficient, and of the others.
    steps: [u32; 2],
    /// Level of the matrix, when there is one.
    matrix_level: Option<usize>,
    is_chroma: bool,
    bit_depth: u8,
}

/// How to turn the levels of one transform into coefficients.
#[derive(Debug, Clone, Copy)]
pub struct TransformDequantizer {
    quantizer: Dequantizer,
    size: TxSize,
    shift: u32,
}

impl Dequantizer {
    /// `size` and `kind` are those of the transform.
    #[inline(always)]
    pub fn transform(&self, size: TxSize, kind: TxType) -> TransformDequantizer {
        // `dqDenom`: 2 for more than 256 samples, and 4 for more than 1024.
        let shift = match size.width_log2() + size.height_log2() {
            0..=8 => 0,
            9 | 10 => 1,
            _ => 2,
        };
        let mut quantizer = *self;
        if kind >= TxType::Identity {
            quantizer.matrix_level = None;
        }
        TransformDequantizer { quantizer, size, shift }
    }
}

impl TransformDequantizer {
    /// Returns a coefficient, from its position with one column after the other.
    #[inline(always)]
    pub fn coefficient(&self, position: usize, level: u32, is_negative: bool) -> i32 {
        let quantizer = &self.quantizer;
        let mut step = quantizer.steps[usize::from(position > 0)];
        if let Some(matrix_level) = quantizer.matrix_level {
            step = self.weighted(step, matrix_level, position);
        }
        let value = ((level.wrapping_mul(step) & 0xFF_FFFF) >> self.shift) as i32;
        let limit = 1 << (7 + quantizer.bit_depth);
        // Without a branch, since signs are random.
        let sign = -i32::from(is_negative);
        (value.min(limit - 1 - sign) ^ sign) - sign
    }

    #[cold]
    fn weighted(&self, step: u32, matrix_level: usize, position: usize) -> u32 {
        let (width, height) = (self.size.coded_width_log2(), self.size.coded_height_log2());
        let (column, row) = (position >> height, position & ((1 << height) - 1));
        let weight = matrix::weight(matrix_level, self.quantizer.is_chroma, width, height, column, row);
        (step * u32::from(weight) + (1 << (WEIGHT_BITS - 1))) >> WEIGHT_BITS
    }
}

impl<S: Sample> Reconstruction<'_, S> {
    /// Returns the quantizer of a plane of a block.
    pub fn dequantizer(&self, block: &Block, plane: usize) -> Dequantizer {
        /// The matrix of this level does nothing, so it does not exist.
        const FLAT_LEVEL: u8 = 15;

        let quant = &self.frame.header.quant;
        let bit_depth = self.bit_depth();
        let index = i32::from(block.quantizer_index);
        let level = quant.matrix_levels.map_or(FLAT_LEVEL, |levels| levels[plane]);
        Dequantizer {
            steps: [
                dc_step(index + i32::from(quant.dc_deltas[plane]), bit_depth).into(),
                ac_step(index + i32::from(quant.ac_deltas[plane]), bit_depth).into(),
            ],
            matrix_level: (!block.is_lossless && level < FLAT_LEVEL).then_some(level.into()),
            is_chroma: plane > 0,
            bit_depth,
        }
    }

    /// Adds the residual of a transform. The position is in units of 4 samples of the plane.
    pub fn add_residual(&mut self, plane: usize, (row, column): (usize, usize), transform: &InverseTransform<'_>) {
        let bit_depth = self.bit_depth();
        let start = self.position(plane, row * 4, column * 4);
        let Plane { samples, stride, .. } = &mut self.planes[plane];
        S::add_inverse_transform(transform, bit_depth, &mut samples[start..], *stride);
    }
}
