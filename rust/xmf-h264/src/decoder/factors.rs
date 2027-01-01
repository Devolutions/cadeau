use super::samples::{ChromaFormat, Sample};
use super::sets::{SampleFormat, ScalingLists};
use crate::common::memory::filled;
use crate::common::tables::{DEQUANTIZATION_4X4, DEQUANTIZATION_8X8};
use crate::error::{DecodeError, Result};

/// Factors of the coefficients, for all the quantizers.
///
/// A coefficient of a 4x4 block is the level times its factor, divided by 16. For an 8x8 block, divided by 64.
///
/// For each list, there are [`count`](Self::count) quantizers.
#[derive(Debug)]
pub struct Factors {
    lists: ScalingLists,
    format: SampleFormat,
    count: usize,
    blocks_4x4: Vec<[i32; 16]>,
    blocks_8x8: Vec<[i32; 64]>,
}

impl Factors {
    pub fn new(lists: &ScalingLists, format: SampleFormat) -> Result<Self> {
        let offset = format.qp_offset(0).max(format.qp_offset(1)) as usize;
        // The first coefficients of the chroma have a larger quantizer in 4:2:2.
        let count = 52 + offset + if format.chroma == ChromaFormat::Yuv422 { 3 } else { 0 };
        let mut blocks_4x4 = filled([0; 16], lists.blocks_4x4.len() * count).ok_or(DecodeError::OutOfMemory)?;
        for (factors, list) in blocks_4x4.chunks_exact_mut(count).zip(&lists.blocks_4x4) {
            for (qp, factors) in factors.iter_mut().enumerate() {
                let factor = |i: usize| i32::from(list[i]) * i32::from(DEQUANTIZATION_4X4[qp % 6][i % 8]);
                *factors = std::array::from_fn(|i| factor(i) << (qp / 6));
            }
        }
        let lists_8x8 = &lists.blocks_8x8[..ScalingLists::count_8x8(format.chroma)];
        let mut blocks_8x8 = filled([0; 64], lists_8x8.len() * count).ok_or(DecodeError::OutOfMemory)?;
        for (factors, list) in blocks_8x8.chunks_exact_mut(count).zip(lists_8x8) {
            for (qp, factors) in factors.iter_mut().enumerate() {
                let factor = |i: usize| i32::from(list[i]) * i32::from(DEQUANTIZATION_8X8[qp % 6][i]);
                *factors = std::array::from_fn(|i| factor(i) << (qp / 6));
            }
        }
        Ok(Self {
            lists: lists.clone(),
            format,
            count,
            blocks_4x4,
            blocks_8x8,
        })
    }

    pub fn are_for(&self, lists: &ScalingLists, format: SampleFormat) -> bool {
        self.lists == *lists && self.format == format
    }

    /// The factors of the 4x4 blocks of a plane. `qp` is never negative: it includes the offset of the bit depth.
    #[inline]
    pub fn blocks_4x4(&self, is_intra: bool, plane: usize, qp: usize) -> &[i32; 16] {
        let list = if is_intra { plane } else { 3 + plane };
        &self.blocks_4x4[list * self.count + qp]
    }

    /// The factors of the 8x8 blocks of a plane.
    #[inline]
    pub fn blocks_8x8(&self, is_intra: bool, plane: usize, qp: usize) -> &[i32; 64] {
        let list = 2 * plane + usize::from(!is_intra);
        &self.blocks_8x8[list * self.count + qp]
    }
}

/// Factors that change nothing, for lossless macroblocks.
pub static LOSSLESS_4X4: [i32; 16] = [16; 16];
pub static LOSSLESS_8X8: [i32; 64] = [64; 64];

/// `level * factor / 2^SHIFT`, rounded. It only wraps for levels that no valid stream has.
#[inline(always)]
pub fn scale<P: Sample, const SHIFT: u32>(level: i32, factor: i32) -> P::Coefficient {
    P::coefficient(level.wrapping_mul(factor).wrapping_add(1 << (SHIFT - 1)) >> SHIFT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flat_lists_change_nothing() {
        let factors = Factors::new(&ScalingLists::FLAT, SampleFormat::USUAL).expect("enough memory");
        for qp in 0..52 {
            for i in 0..16 {
                let factor = factors.blocks_4x4(true, 0, qp)[i];
                assert_eq!(scale::<u8, 4>(-3, factor), -3 * DEQUANTIZATION_4X4[qp][i % 8] as i16);
            }
        }
        // 20 * 16 * 2^(36 / 6) / 64.
        assert_eq!(scale::<u8, 6>(1, factors.blocks_8x8(false, 0, 36)[0]), 320);
    }
}
