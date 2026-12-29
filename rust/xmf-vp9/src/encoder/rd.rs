//! Weighs rate against distortion (`vp9_rd.c`).

use std::collections::TryReserveError;

use super::cost::{cost_bit, tree_costs, PROB_COST_SHIFT};
use super::picture::try_filled;
use super::quantize::dc_quant;
use super::token::{fill_token_costs, TokenCosts, PROB_SETS, TOKEN_COSTS};
use super::vector::VectorCosts;
use crate::codec::probs::FrameContext;
use crate::codec::spec_tables::{KF_PARTITION_PROBS, KF_UV_MODE_PROBS, KF_Y_MODE_PROBS};
use crate::codec::tables::{INTERP_FILTER_TREE, INTER_MODE_TREE, INTRA_MODE_TREE, PARTITION_TREE};

/// The rate of a choice that is not possible.
pub const NO_RATE: i32 = i32::MAX;

/// Rate and distortion of a choice.
#[derive(Clone, Copy, Debug)]
pub struct RdCost {
    pub rate: i32,
    pub distortion: i64,
    /// Both together.
    pub cost: i64,
}

impl RdCost {
    pub const ZERO: RdCost = RdCost {
        rate: 0,
        distortion: 0,
        cost: 0,
    };
    pub const MAX: RdCost = RdCost {
        rate: NO_RATE,
        distortion: i64::MAX,
        cost: i64::MAX,
    };

    /// Computes the cost again after a change of the rate or of the distortion.
    pub fn update(&mut self, multiplier: i32) {
        if self.rate < NO_RATE && self.distortion < i64::MAX {
            self.cost = signed_rd_cost(multiplier, self.rate, self.distortion);
        } else {
            *self = RdCost::MAX;
        }
    }
}

/// Weighted sum of a rate and a distortion. Wraps like the original, which subtracts from the largest values.
#[inline]
pub fn rd_cost(multiplier: i32, rate: i32, distortion: i64) -> i64 {
    let rate = (i64::from(rate) * i64::from(multiplier) + (1 << (PROB_COST_SHIFT - 1))) >> PROB_COST_SHIFT;
    rate.wrapping_add(distortion.wrapping_shl(7))
}

/// The largest rate whose [`rd_cost`] is at most `limit`, which must be so without a rate.
#[inline]
pub fn largest_rate(multiplier: i32, distortion: i64, limit: i64) -> i32 {
    let rest = limit - (distortion << 7);
    let weighted = ((rest + 1) << PROB_COST_SHIFT) - 1 - (1 << (PROB_COST_SHIFT - 1));
    let rate = weighted.checked_div(i64::from(multiplier));
    rate.map_or(i32::MAX, |rate| rate.min(i64::from(i32::MAX)) as i32)
}

/// Like [`rd_cost`], but rounds negative rates away from zero.
pub fn signed_rd_cost(multiplier: i32, rate: i32, distortion: i64) -> i64 {
    let weighted = rd_cost(multiplier, rate.wrapping_abs(), 0);
    let distortion = distortion.wrapping_shl(7);
    if rate >= 0 {
        weighted.wrapping_add(distortion)
    } else {
        distortion.wrapping_sub(weighted)
    }
}

/// How much a bit costs in units of distortion.
pub fn rd_multiplier(qindex: i32, is_key: bool) -> i32 {
    let factor = match (is_key, qindex) {
        (false, ..=127) => 4.0,
        (false, 128..=189) => 4.5,
        (false, _) => 3.0,
        (true, ..=63) => 4.0,
        (true, 64..=128) => 3.5,
        (true, 129..=189) => 4.5,
        (true, _) => 7.5,
    };
    let step = dc_quant(qindex);
    ((f64::from(step * step) * factor) as i32).max(1)
}

/// Base of the thresholds under which modes are not tried.
pub fn threshold_factor(qindex: i32) -> i32 {
    ((f64::from(dc_quant(qindex)) / 4.0).powf(1.25) * 5.12).max(8.0) as i32
}

/// The costs of all the symbols. Every frame starts with the default probabilities, so they never change.
pub struct Costs {
    pub tokens: Box<TokenCosts>,
    pub partition: [[[i32; 4]; 16]; 2],
    /// Luma modes of key frames, by the modes above and on the left.
    pub key_mode: [[[i32; 10]; 10]; 10],
    /// Luma modes of the other frames.
    pub mode: [i32; 10],
    /// Chroma modes, for inter frames then key frames, by the luma mode.
    pub uv_mode: [[[i32; 10]; 10]; 2],
    pub filter: [[i32; 3]; 4],
    /// Transform sizes, by the largest possible one and the context.
    pub tx_size: [[[i32; 4]; 2]; 4],
}

impl Costs {
    /// Fails if there is not enough memory.
    pub fn new(probs: &FrameContext) -> Result<Self, TryReserveError> {
        let mut tokens: Box<TokenCosts> = try_filled([[0; TOKEN_COSTS]; 2], PROB_SETS)?
            .try_into()
            .unwrap_or_else(|_| unreachable!("the length is right"));
        fill_token_costs(&mut tokens, &probs.coef);
        let mut tx_size = [[[0; 4]; 2]; 4];
        for largest in 1..4 {
            for context in 0..2 {
                let probs = &probs.tx[largest][context];
                let mut cost = 0;
                for size in 0..=largest {
                    let last = if size == largest {
                        0
                    } else {
                        cost_bit(probs[size], false) as i32
                    };
                    tx_size[largest][context][size] = cost + last;
                    if size < largest {
                        cost += cost_bit(probs[size], true) as i32;
                    }
                }
            }
        }
        Ok(Costs {
            tokens,
            partition: [
                probs.partition.map(|probs| tree_costs(&PARTITION_TREE, &probs)),
                std::array::from_fn(|i| tree_costs(&PARTITION_TREE, &KF_PARTITION_PROBS[i * 3..])),
            ],
            key_mode: std::array::from_fn(|above| {
                std::array::from_fn(|left| tree_costs(&INTRA_MODE_TREE, &KF_Y_MODE_PROBS[(above * 10 + left) * 9..]))
            }),
            mode: tree_costs(&INTRA_MODE_TREE, &probs.y_mode[1]),
            uv_mode: [
                probs.uv_mode.map(|probs| tree_costs(&INTRA_MODE_TREE, &probs)),
                std::array::from_fn(|mode| tree_costs(&INTRA_MODE_TREE, &KF_UV_MODE_PROBS[mode * 9..])),
            ],
            filter: probs.interp_filter.map(|probs| tree_costs(&INTERP_FILTER_TREE, &probs)),
            tx_size,
        })
    }
}

/// The costs of inter blocks. The faster presets only fill them now and then, and use zeros before that.
#[derive(Clone)]
pub struct InterCosts {
    /// By the context, then `mode - NEARESTMV`.
    pub mode: [[i32; 4]; 7],
    /// Without and with vectors of an eighth of a sample. The costs of the joints are those of the last table filled.
    vectors: [VectorCosts; 2],
}

impl InterCosts {
    /// Fails if there is not enough memory.
    pub fn new() -> Result<Self, TryReserveError> {
        Ok(InterCosts {
            mode: [[0; 4]; 7],
            vectors: [VectorCosts::new()?, VectorCosts::new()?],
        })
    }

    pub fn fill(&mut self, probs: &FrameContext, high_precision: bool) {
        self.mode = probs.inter_mode.map(|probs| tree_costs(&INTER_MODE_TREE, &probs));
        let vectors = &mut self.vectors[usize::from(high_precision)];
        if vectors.joint == [0; 4] || !vectors.is_filled() {
            vectors.fill(probs, high_precision);
        }
        let joint = vectors.joint;
        self.vectors[usize::from(!high_precision)].joint = joint;
    }

    pub fn vectors(&self, high_precision: bool) -> &VectorCosts {
        &self.vectors[usize::from(high_precision)]
    }
}

const RATE_TABLE: [i32; 104] = [
    65536, 6086, 5574, 5275, 5063, 4899, 4764, 4651, 4553, 4389, 4255, 4142, 4044, 3958, 3881, 3811, 3748, 3635, 3538,
    3453, 3376, 3307, 3244, 3186, 3133, 3037, 2952, 2877, 2809, 2747, 2690, 2638, 2589, 2501, 2423, 2353, 2290, 2232,
    2179, 2130, 2084, 2001, 1928, 1862, 1802, 1748, 1698, 1651, 1608, 1530, 1460, 1398, 1342, 1290, 1243, 1199, 1159,
    1086, 1021, 963, 911, 864, 821, 781, 745, 680, 623, 574, 530, 490, 455, 424, 395, 345, 304, 269, 239, 213, 190,
    171, 154, 126, 104, 87, 73, 61, 52, 44, 38, 28, 21, 16, 12, 10, 8, 6, 5, 3, 2, 1, 1, 1, 0, 0,
];
const DISTORTION_TABLE: [i32; 104] = [
    0, 0, 1, 1, 1, 2, 2, 2, 3, 3, 4, 5, 5, 6, 7, 7, 8, 9, 11, 12, 13, 15, 16, 17, 18, 21, 24, 26, 29, 31, 34, 36, 39,
    44, 49, 54, 59, 64, 69, 73, 78, 88, 97, 106, 115, 124, 133, 142, 151, 167, 184, 200, 215, 231, 245, 260, 274, 301,
    327, 351, 375, 397, 418, 439, 458, 495, 528, 559, 587, 613, 637, 659, 680, 717, 749, 777, 801, 823, 842, 859, 874,
    899, 919, 936, 949, 960, 969, 977, 983, 994, 1001, 1006, 1010, 1013, 1015, 1017, 1018, 1020, 1022, 1022, 1023,
    1023, 1023, 1024,
];
const RATIO_TABLE: [i32; 104] = [
    0, 4, 8, 12, 16, 20, 24, 28, 32, 40, 48, 56, 64, 72, 80, 88, 96, 112, 128, 144, 160, 176, 192, 208, 224, 256, 288,
    320, 352, 384, 416, 448, 480, 544, 608, 672, 736, 800, 864, 928, 992, 1120, 1248, 1376, 1504, 1632, 1760, 1888,
    2016, 2272, 2528, 2784, 3040, 3296, 3552, 3808, 4064, 4576, 5088, 5600, 6112, 6624, 7136, 7648, 8160, 9184, 10208,
    11232, 12256, 13280, 14304, 15328, 16352, 18400, 20448, 22496, 24544, 26592, 28640, 30688, 32736, 36832, 40928,
    45024, 49120, 53216, 57312, 61408, 65504, 73696, 81888, 90080, 98272, 106464, 114656, 122848, 131040, 147424,
    163808, 180192, 196576, 212960, 229344, 245728,
];

/// Rate and distortion of a source with a Laplace distribution, for one sample. Both are scaled by 1024, and so is the
/// ratio between the square of the step size and the variance.
#[inline]
fn model_normalized(ratio: i32) -> (i32, i32) {
    let offset = (ratio >> 2) + 8;
    let k = offset.ilog2() as i32 - 3;
    let index = ((k << 3) + ((offset >> k) & 7)) as usize;
    let a = ((ratio - RATIO_TABLE[index]) << 10) >> (2 + k);
    let b = 1024 - a;
    let interpolate = |table: &[i32; 104]| (table[index] * b + table[index + 1] * a) >> 10;
    (interpolate(&RATE_TABLE), interpolate(&DISTORTION_TABLE))
}

/// Estimates the rate and distortion of `1 << samples_log2` samples from the sum of their squared errors
/// (`vp9_model_rd_from_var_lapndz`).
pub fn model_from_variance(variance: u32, samples_log2: u32, step: u32) -> (i32, i64) {
    if variance == 0 {
        return (0, 0);
    }
    let ratio = ((u64::from(step) * u64::from(step)) << (samples_log2 + 10)) + u64::from(variance >> 1);
    let ratio = (ratio / u64::from(variance)).min(245_727) as i32;
    let (rate, distortion) = model_normalized(ratio);
    let rate = ((rate << samples_log2) + (1 << (10 - PROB_COST_SHIFT - 1))) >> (10 - PROB_COST_SHIFT);
    (rate, (i64::from(variance) * i64::from(distortion) + 512) >> 10)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn largest_rate_is_the_last_one_inside_the_limit() {
        for (multiplier, distortion) in [(1, 0), (3, 17), (150, 12), (4_096, 99_999), (200_000, 1 << 30)] {
            for rest in [0, 1, 255, 256, 257, 1_000, 123_456, 1 << 24] {
                let limit = rd_cost(multiplier, 0, distortion) + rest;
                let rate = largest_rate(multiplier, distortion, limit);
                assert!(
                    rd_cost(multiplier, rate, distortion) <= limit,
                    "{multiplier} {distortion} {rest}"
                );
                assert!(
                    rate == i32::MAX || rd_cost(multiplier, rate + 1, distortion) > limit,
                    "{multiplier} {distortion} {rest}"
                );
            }
        }
        assert_eq!(largest_rate(0, 5, 1_000), i32::MAX);
    }
}
