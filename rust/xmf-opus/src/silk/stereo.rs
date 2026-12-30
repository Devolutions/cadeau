//! Prediction of the side channel from the mid channel.

use super::fixed::{fix, rshift_round, sat16, smlabb, smlawb, smulbb, smulwb};
use super::tables::{
    STEREO_ONLY_CODE_MID_ICDF, STEREO_PRED_JOINT_ICDF, STEREO_PRED_QUANT_Q13, UNIFORM3_ICDF, UNIFORM5_ICDF,
};
use crate::range::{RangeDecoder, RangeEncoder};

/// The indices of a predictor: the coarse one, the fine one, and the part of the coarse one that is coded for both
/// predictors together.
pub(super) type PredictorIndices = [u8; 3];

/// Steps between two values of [`STEREO_PRED_QUANT_Q13`].
pub(super) const SUB_STEPS: i32 = 5;
/// Duration of the change from the predictors of a frame to the ones of the next frame.
pub(super) const INTERPOLATION_MS: usize = 8;

/// The step of the smaller quantization levels, and the lowest one, for an index of the table.
pub(super) fn quantization_step(index: usize) -> (i32, i32) {
    let low_q13 = i32::from(STEREO_PRED_QUANT_Q13[index]);
    let step_q13 = smulwb(
        i32::from(STEREO_PRED_QUANT_Q13[index + 1]) - low_q13,
        fix(0.5 / f64::from(SUB_STEPS), 16),
    );
    (low_q13, step_q13)
}

pub(super) fn decode_predictors(range: &mut RangeDecoder<'_>) -> [i32; 2] {
    let joint = range.icdf(&STEREO_PRED_JOINT_ICDF, 8);
    let predictors_q13 = [joint / 5, joint % 5].map(|high| {
        let index = range.icdf(&UNIFORM3_ICDF, 8) + 3 * high;
        let sub_index = range.icdf(&UNIFORM5_ICDF, 8) as i32;
        let (low_q13, step_q13) = quantization_step(index);
        smlabb(low_q13, step_q13, 2 * sub_index + 1)
    });
    [predictors_q13[0] - predictors_q13[1], predictors_q13[1]]
}

/// Whether the packet does not have the side channel.
pub(super) fn decode_mid_only(range: &mut RangeDecoder<'_>) -> bool {
    range.icdf(&STEREO_ONLY_CODE_MID_ICDF, 8) != 0
}

pub(super) fn encode_predictors(range: &mut RangeEncoder, indices: &[PredictorIndices; 2]) {
    let joint = 5 * indices[0][2] + indices[1][2];
    range.icdf(usize::from(joint), &STEREO_PRED_JOINT_ICDF, 8);
    for &[index, sub_index, _] in indices {
        range.icdf(usize::from(index), &UNIFORM3_ICDF, 8);
        range.icdf(usize::from(sub_index), &UNIFORM5_ICDF, 8);
    }
}

pub(super) fn encode_mid_only(range: &mut RangeEncoder, mid_only: bool) {
    range.icdf(usize::from(mid_only), &STEREO_ONLY_CODE_MID_ICDF, 8);
}

/// Converts mid and side to left and right.
#[derive(Clone, Debug, Default)]
pub(super) struct StereoDecoder {
    pub(super) predictors_q13: [i16; 2],
    mid: [i16; 2],
    side: [i16; 2],
}

impl StereoDecoder {
    pub(super) fn forget_side(&mut self) {
        self.predictors_q13 = [0; 2];
        self.side = [0; 2];
    }

    /// Delays a mono signal as [`Self::restore_left_right`] does. The first two samples of `mid` are free.
    pub(super) fn delay_mono(&mut self, mid: &mut [i16]) {
        let end = mid.len() - 2;
        mid[..2].copy_from_slice(&self.mid);
        self.mid.copy_from_slice(&mid[end..]);
    }

    /// The first two samples of `mid` and `side` are free. The output is after the first one.
    pub(super) fn restore_left_right(
        &mut self,
        mid: &mut [i16],
        side: &mut [i16],
        predictors_q13: [i32; 2],
        rate_khz: usize,
    ) {
        let length = mid.len() - 2;
        self.delay_mono(mid);
        side[..2].copy_from_slice(&self.side);
        self.side.copy_from_slice(&side[length..]);

        let interpolated = INTERPOLATION_MS * rate_khz;
        let step_q16 = (1 << 16) / interpolated as i32;
        let mut predictor_q13 = self.predictors_q13.map(i32::from);
        let delta_q13 = [0, 1].map(|n| rshift_round(smulbb(predictors_q13[n] - predictor_q13[n], step_q16), 16));
        for (n, (m, side)) in mid.windows(3).zip(&mut side[1..=length]).enumerate() {
            if n < interpolated {
                predictor_q13[0] += delta_q13[0];
                predictor_q13[1] += delta_q13[1];
            } else {
                predictor_q13 = predictors_q13;
            }
            let [m0, m1, m2] = [m[0], m[1], m[2]].map(i32::from);
            let low_pass = (m0 + m2 + (m1 << 1)) << 9;
            let sum = smlawb(i32::from(*side) << 8, low_pass, predictor_q13[0]);
            let sum = smlawb(sum, m1 << 11, predictor_q13[1]);
            *side = sat16(rshift_round(sum, 8));
        }
        self.predictors_q13 = predictors_q13.map(|p| p as i16);

        for (mid, side) in mid[1..=length].iter_mut().zip(&mut side[1..=length]) {
            let (m, s) = (i32::from(*mid), i32::from(*side));
            *mid = sat16(m + s);
            *side = sat16(m - s);
        }
    }
}
