use super::sets::ScalingLists;
use crate::common::tables::{DEQUANTIZATION_4X4, DEQUANTIZATION_8X8};

/// Factors of the coefficients, for all the quantizers.
///
/// A coefficient of a 4x4 block is the level times its factor, divided by 16. For an 8x8 block, divided by 64.
#[derive(Debug)]
pub struct Factors {
    lists: ScalingLists,
    blocks_4x4: Vec<[[i32; 16]; 52]>,
    blocks_8x8: Vec<[[i32; 64]; 52]>,
}

impl Factors {
    pub fn new(lists: &ScalingLists) -> Self {
        let blocks_4x4 = |list: &[u8; 16]| {
            std::array::from_fn(|qp| {
                // This table is already multiplied by the power of 2.
                std::array::from_fn(|i| i32::from(list[i]) * i32::from(DEQUANTIZATION_4X4[qp][i % 8]))
            })
        };
        let blocks_8x8 = |list: &[u8; 64]| {
            std::array::from_fn(|qp| {
                std::array::from_fn(|i| (i32::from(list[i]) * i32::from(DEQUANTIZATION_8X8[qp % 6][i])) << (qp / 6))
            })
        };
        Self {
            lists: lists.clone(),
            blocks_4x4: lists.blocks_4x4.iter().map(blocks_4x4).collect(),
            blocks_8x8: lists.blocks_8x8.iter().map(blocks_8x8).collect(),
        }
    }

    pub fn are_for(&self, lists: &ScalingLists) -> bool {
        self.lists == *lists
    }

    /// The factors of the 4x4 blocks of a plane.
    #[inline]
    pub fn blocks_4x4(&self, is_intra: bool, plane: usize, qp: usize) -> &[i32; 16] {
        &self.blocks_4x4[if is_intra { plane } else { 3 + plane }][qp]
    }

    /// The factors of the 8x8 blocks of the luma.
    #[inline]
    pub fn blocks_8x8(&self, is_intra: bool, qp: usize) -> &[i32; 64] {
        &self.blocks_8x8[usize::from(!is_intra)][qp]
    }
}

/// `level * factor / 2^SHIFT`, rounded. It only wraps for levels that no valid stream has.
#[inline(always)]
pub fn scale<const SHIFT: u32>(level: i32, factor: i32) -> i16 {
    (level.wrapping_mul(factor).wrapping_add(1 << (SHIFT - 1)) >> SHIFT) as i16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flat_lists_change_nothing() {
        let factors = Factors::new(&ScalingLists::FLAT);
        for qp in 0..52 {
            for i in 0..16 {
                let factor = factors.blocks_4x4(true, 0, qp)[i];
                assert_eq!(scale::<4>(-3, factor), -3 * DEQUANTIZATION_4X4[qp][i % 8] as i16);
            }
        }
        // 20 * 16 * 2^(36 / 6) / 64.
        assert_eq!(scale::<6>(1, factors.blocks_8x8(false, 36)[0]), 320);
    }
}
