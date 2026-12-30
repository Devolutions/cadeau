//! Conversion of left and right to mid and side.

use crate::silk::fixed::{
    div32_var_q, fix, rshift_round, sat16, smlabb, smlawb, smulbb, smulwb, sqrt_approx, sum_sqr_shift,
};
use crate::silk::stereo::{quantization_step, PredictorIndices, INTERPOLATION_MS, SUB_STEPS};
use crate::silk::tables::STEREO_PRED_QUANT_Q13;
use crate::silk::MAX_FRAME_LENGTH;

const ONE_Q14: i32 = 1 << 14;
/// The side channel ends only after its last samples left the look-ahead of the noise shaping.
const LOOK_AHEAD_MS: usize = 5;
/// The value of `silent_length` when the side channel ended.
const SILENT: usize = 10_000;

/// Mid and side with two bands: the mean of 3 samples, and the rest.
struct Bands {
    low: [i16; MAX_FRAME_LENGTH],
    high: [i16; MAX_FRAME_LENGTH],
}

impl Bands {
    fn new(signal: &[i16]) -> Self {
        let mut bands = Self {
            low: [0; MAX_FRAME_LENGTH],
            high: [0; MAX_FRAME_LENGTH],
        };
        for ((x, low), high) in signal.windows(3).zip(&mut bands.low).zip(&mut bands.high) {
            let mean = rshift_round(i32::from(x[0]) + i32::from(x[2]) + (i32::from(x[1]) << 1), 2);
            *low = mean as i16;
            *high = (i32::from(x[1]) - mean) as i16;
        }
        bands
    }
}

/// The amplitudes of the mid channel, and of the side channel without its prediction.
#[derive(Clone, Copy, Debug)]
struct Amplitudes {
    mid: i32,
    residual: i32,
}

impl Amplitudes {
    const START: Self = Self { mid: 0, residual: 1 };

    /// Finds the predictor of the side channel. Also gives the ratio of the amplitudes.
    fn find_predictor(&mut self, mid: &[i16], side: &[i16], smoothing_q16: i32) -> (i32, i32) {
        let (mid_energy, mid_shift) = sum_sqr_shift(mid);
        let (side_energy, side_shift) = sum_sqr_shift(side);
        let shift = mid_shift.max(side_shift);
        let shift = shift + (shift & 1);
        let side_energy = side_energy >> (shift - side_shift);
        let mid_energy = (mid_energy >> (shift - mid_shift)).max(1);
        let product = mid.iter().zip(side).fold(0i32, |sum, (&x, &y)| {
            sum.wrapping_add((i32::from(x) * i32::from(y)) >> shift)
        });
        let predictor_q13 = div32_var_q(product, mid_energy, 13).clamp(-(1 << 14), 1 << 14);
        let square_q10 = smulwb(predictor_q13, predictor_q13);

        // Follow a strong predictor faster.
        let smoothing_q16 = smoothing_q16.max(square_q10.abs());
        let half_shift = shift >> 1;
        let smooth = |value: i32, energy: i32| {
            let amplitude = sqrt_approx(energy) << half_shift;
            smlawb(value, amplitude.wrapping_sub(value), smoothing_q16)
        };
        self.mid = smooth(self.mid, mid_energy);
        let residual_energy = side_energy
            .wrapping_sub(smulwb(product, predictor_q13) << 4)
            .wrapping_add(smulwb(mid_energy, square_q10) << 6);
        self.residual = smooth(self.residual, residual_energy);
        let ratio_q14 = div32_var_q(self.residual, self.mid.max(1), 14).clamp(0, 32767);
        (predictor_q13, ratio_q14)
    }
}

/// Replaces the predictors by quantized ones, and gives their indices.
fn quantize_predictors(predictors_q13: &mut [i32; 2]) -> [PredictorIndices; 2] {
    let indices = [0, 1].map(|n| {
        let mut best = ([0; 3], i32::MAX, 0);
        'search: for i in 0..STEREO_PRED_QUANT_Q13.len() - 1 {
            let (low_q13, step_q13) = quantization_step(i);
            for j in 0..SUB_STEPS {
                let level_q13 = smlabb(low_q13, step_q13, 2 * j + 1);
                let error_q13 = (predictors_q13[n] - level_q13).abs();
                if error_q13 >= best.1 {
                    break 'search;
                }
                let high = i as u8 / 3;
                best = ([i as u8 - 3 * high, j as u8, high], error_q13, level_q13);
            }
        }
        predictors_q13[n] = best.2;
        best.0
    });
    predictors_q13[0] -= predictors_q13[1];
    indices
}

/// How to code a stereo frame.
#[derive(Clone, Copy, Debug)]
pub(super) struct StereoFrame {
    pub(super) indices: [PredictorIndices; 2],
    /// The side channel is not coded.
    pub(super) mid_only: bool,
    /// The bitrates of mid and side.
    pub(super) rates: [i32; 2],
}

#[derive(Clone, Copy, Debug)]
pub(super) struct StereoInput {
    pub(super) rate_khz: usize,
    pub(super) bitrate: i32,
    pub(super) previous_speech_q8: i32,
    pub(super) to_mono: bool,
}

#[derive(Clone, Debug)]
pub(super) struct StereoEncoder {
    predictors_q13: [i16; 2],
    mid: [i16; 2],
    side: [i16; 2],
    low: Amplitudes,
    high: Amplitudes,
    smoothed_width_q14: i16,
    width_q14: i16,
    silent_length: usize,
}

impl Default for StereoEncoder {
    /// The state before the first packet. [`Self::restart`] makes it ready for stereo.
    fn default() -> Self {
        Self {
            predictors_q13: [0; 2],
            mid: [0; 2],
            side: [0; 2],
            low: Amplitudes { mid: 0, residual: 0 },
            high: Amplitudes { mid: 0, residual: 0 },
            smoothed_width_q14: 0,
            width_q14: 0,
            silent_length: 0,
        }
    }
}

impl StereoEncoder {
    /// Prepares for stereo after mono.
    pub(super) fn restart(&mut self) {
        self.predictors_q13 = [0; 2];
        self.side = [0; 2];
        self.low = Amplitudes::START;
        self.high = Amplitudes::START;
        self.width_q14 = 0;
        self.smoothed_width_q14 = ONE_Q14 as i16;
    }

    pub(super) fn width_q14(&self) -> i32 {
        i32::from(self.smoothed_width_q14)
    }

    /// Delays a mono signal as [`Self::convert`] does. The first two samples are free.
    pub(super) fn delay_mono(&mut self, mid: &mut [i16]) {
        let end = mid.len() - 2;
        mid[..2].copy_from_slice(&self.mid);
        self.mid.copy_from_slice(&mid[end..]);
    }

    /// Replaces left by mid, and right by side. The first two samples of both are free, and the output is after the
    /// first one.
    pub(super) fn convert(&mut self, left: &mut [i16], right: &mut [i16], input: &StereoInput) -> StereoFrame {
        let length = left.len() - 2;
        let mut side = [0; MAX_FRAME_LENGTH + 2];
        let side = &mut side[..length + 2];
        for ((left, &right), side) in left.iter_mut().zip(&*right).zip(&mut *side) {
            let (l, r) = (i32::from(*left), i32::from(right));
            *left = rshift_round(l + r, 1) as i16;
            *side = sat16(rshift_round(l - r, 1));
        }
        let mid = left;
        self.delay_mono(mid);
        side[..2].copy_from_slice(&self.side);
        self.side.copy_from_slice(&side[length..]);

        let is_10_ms = length == 10 * input.rate_khz;
        let smoothing_q16 = fix(if is_10_ms { 0.01 / 2.0 } else { 0.01 }, 16);
        let speech_q8 = input.previous_speech_q8;
        let smoothing_q16 = smulwb(smulbb(speech_q8, speech_q8), smoothing_q16);
        let mid_bands = Bands::new(mid);
        let side_bands = Bands::new(side);
        let (low_q13, low_ratio_q14) =
            self.low
                .find_predictor(&mid_bands.low[..length], &side_bands.low[..length], smoothing_q16);
        let (high_q13, high_ratio_q14) =
            self.high
                .find_predictor(&mid_bands.high[..length], &side_bands.high[..length], smoothing_q16);
        let ratio_q16 = smlabb(high_ratio_q14, low_ratio_q14, 3).min(1 << 16);

        let bitrate = (input.bitrate - if is_10_ms { 1200 } else { 600 }).max(1);
        let mut predictors_q13 = [low_q13, high_q13];
        let (mut frame, width_q14) = self.choose_width(&mut predictors_q13, ratio_q16, smoothing_q16, bitrate, input);
        if frame.mid_only {
            // Wait until all the past of the side channel is coded.
            self.silent_length += length - INTERPOLATION_MS * input.rate_khz;
            if self.silent_length < LOOK_AHEAD_MS * input.rate_khz {
                frame.mid_only = false;
            } else {
                self.silent_length = SILENT;
            }
        } else {
            self.silent_length = 0;
        }
        if !frame.mid_only && frame.rates[1] < 1 {
            frame.rates = [(bitrate - 1).max(1), 1];
        }

        self.write_side(
            mid,
            side,
            &mut right[1..=length],
            predictors_q13,
            width_q14,
            input.rate_khz,
        );
        frame
    }

    /// Splits the bitrate, and quantizes the predictors for the width that it allows.
    fn choose_width(
        &mut self,
        predictors_q13: &mut [i32; 2],
        ratio_q16: i32,
        smoothing_q16: i32,
        bitrate: i32,
        input: &StereoInput,
    ) -> (StereoFrame, i32) {
        let min_mid_rate = 2000 + 600 * input.rate_khz as i32;
        let ratio3_q16 = 3 * ratio_q16;
        let mid_rate = div32_var_q(bitrate, (13 << 16) + ratio3_q16, 19);
        let is_low = mid_rate < min_mid_rate;
        let mid_rate = mid_rate.max(min_mid_rate);
        let side_rate = bitrate - mid_rate;
        let width_q14 = if is_low {
            let needed = smulwb((1 << 16) + ratio3_q16, mid_rate);
            div32_var_q((side_rate << 1) - mid_rate, needed, 16).clamp(0, ONE_Q14)
        } else {
            ONE_Q14
        };
        let mut frame = StereoFrame {
            indices: [[0; 3]; 2],
            mid_only: false,
            rates: [mid_rate, side_rate],
        };
        let smoothed_q14 = i32::from(self.smoothed_width_q14);
        let smoothed_q14 = i32::from(smlawb(smoothed_q14, width_q14 - smoothed_q14, smoothing_q16) as i16);
        self.smoothed_width_q14 = smoothed_q14 as i16;

        if input.to_mono {
            *predictors_q13 = [0; 2];
            frame.indices = quantize_predictors(predictors_q13);
            return (frame, 0);
        }
        // Without a side channel, wait for more bits or for a stronger one.
        let was_mono = self.width_q14 == 0;
        let (rate_factor, min_width_q14) = if was_mono {
            (13, fix(0.05, 14))
        } else {
            (11, fix(0.02, 14))
        };
        let becomes_mono = 8 * bitrate < rate_factor * min_mid_rate || smulwb(ratio_q16, smoothed_q14) < min_width_q14;
        if !becomes_mono && smoothed_q14 > fix(0.95, 14) {
            frame.indices = quantize_predictors(predictors_q13);
            return (frame, ONE_Q14);
        }
        *predictors_q13 = predictors_q13.map(|predictor| smulbb(smoothed_q14, predictor) >> 14);
        frame.indices = quantize_predictors(predictors_q13);
        if becomes_mono {
            *predictors_q13 = [0; 2];
            if was_mono {
                frame.rates = [bitrate, 0];
                frame.mid_only = true;
            }
            return (frame, 0);
        }
        (frame, smoothed_q14)
    }

    /// Subtracts the prediction from the side channel.
    fn write_side(
        &mut self,
        mid: &[i16],
        side: &[i16],
        out: &mut [i16],
        predictors_q13: [i32; 2],
        width_q14: i32,
        rate_khz: usize,
    ) {
        let interpolated = INTERPOLATION_MS * rate_khz;
        let step_q16 = (1 << 16) / interpolated as i32;
        let previous_q13 = self.predictors_q13.map(i32::from);
        let previous_width_q14 = i32::from(self.width_q14);
        let delta_q13 = [0, 1].map(|n| -rshift_round(smulbb(predictors_q13[n] - previous_q13[n], step_q16), 16));
        let width_delta_q24 = smulwb(width_q14 - previous_width_q14, step_q16) << 10;
        let mut factors_q13 = previous_q13.map(|predictor| -predictor);
        let mut width_q24 = previous_width_q14 << 10;
        for (n, ((out, mid), &side)) in out.iter_mut().zip(mid.windows(3)).zip(&side[1..]).enumerate() {
            if n < interpolated {
                factors_q13[0] += delta_q13[0];
                factors_q13[1] += delta_q13[1];
                width_q24 += width_delta_q24;
            } else {
                factors_q13 = predictors_q13.map(|predictor| -predictor);
                width_q24 = width_q14 << 10;
            }
            let [m0, m1, m2] = [mid[0], mid[1], mid[2]].map(i32::from);
            let low_pass = (m0 + m2 + (m1 << 1)) << 9;
            let sum = smlawb(smulwb(width_q24, i32::from(side)), low_pass, factors_q13[0]);
            let sum = smlawb(sum, m1 << 11, factors_q13[1]);
            *out = sat16(rshift_round(sum, 8));
        }
        self.predictors_q13 = predictors_q13.map(|predictor| predictor as i16);
        self.width_q14 = width_q14 as i16;
    }
}
