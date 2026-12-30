//! Quantization of the excitation, with noise shaping.
//!
//! The quantizer runs the decoder, and shapes the difference with the input.

mod delayed;
mod simple;

use super::signal::MAX_SHAPING_ORDER;
use crate::silk::fixed::{div32_var_q, inverse32_var_q, rshift_round, smlawb, smulbb, smulwb, smulww};
use crate::silk::tables::QUANTIZATION_OFFSETS_Q10;
use crate::silk::{
    lpc, SignalType, LTP_ORDER, MAX_FRAME_LENGTH, MAX_LPC_ORDER, MAX_LTP_MEMORY, MAX_SUBFRAMES, MAX_SUBFRAME_LENGTH,
    QUANT_LEVEL_ADJUST_Q10,
};

/// What the quantizer keeps between frames.
#[derive(Clone, Debug)]
pub(super) struct QuantizerState {
    /// The past output, and the past difference with the input after shaping.
    output: [i16; MAX_LTP_MEMORY],
    shape_q14: [i32; MAX_LTP_MEMORY],
    lpc_q14: [i32; MAX_LPC_ORDER],
    ar_q14: [i32; MAX_SHAPING_ORDER],
    low_frequency_q14: i32,
    difference_q14: i32,
    /// The lag and the gain of the last subframe.
    lag: usize,
    gain_q16: i32,
}

/// How to quantize a frame.
#[derive(Clone, Debug)]
pub(super) struct Parameters {
    pub(super) subframes: usize,
    pub(super) subframe_length: usize,
    pub(super) lpc_order: usize,
    pub(super) shaping_order: usize,
    /// Number of paths that are tried at the same time.
    pub(super) paths: usize,
    pub(super) warping_q16: i32,

    pub(super) signal_type: SignalType,
    pub(super) high_offset: bool,
    pub(super) nlsf_interpolation_q2: i8,
    pub(super) seed: i8,
    /// The prediction filters of both halves of the frame.
    pub(super) prediction_q12: [[i16; MAX_LPC_ORDER]; 2],
    pub(super) ltp_q14: [[i16; LTP_ORDER]; MAX_SUBFRAMES],
    pub(super) ltp_scale_q14: i32,
    pub(super) lags: [usize; MAX_SUBFRAMES],
    pub(super) gains_q16: [i32; MAX_SUBFRAMES],

    pub(super) shaping_q13: [[i16; MAX_SHAPING_ORDER]; MAX_SUBFRAMES],
    pub(super) low_frequency_ma_q14: [i16; MAX_SUBFRAMES],
    pub(super) low_frequency_ar_q14: [i16; MAX_SUBFRAMES],
    pub(super) tilt_q14: [i32; MAX_SUBFRAMES],
    pub(super) harmonic_gain_q14: [i32; MAX_SUBFRAMES],
    /// The weight of the rate against the distortion.
    pub(super) lambda_q10: i32,
}

impl Parameters {
    fn is_voiced(&self) -> bool {
        self.signal_type == SignalType::Voiced
    }

    /// Whether the past output must be filtered again, because the prediction filter changes.
    fn filters_past(&self, subframe: usize) -> bool {
        let halves_differ = self.nlsf_interpolation_q2 != 4;
        self.is_voiced() && (subframe == 0 || subframe == 2 && halves_differ)
    }

    fn ltp_memory(&self) -> usize {
        4 * self.subframe_length
    }

    fn offset_q10(&self) -> i32 {
        i32::from(QUANTIZATION_OFFSETS_Q10[self.signal_type as usize >> 1][usize::from(self.high_offset)])
    }

    /// The filters of a subframe.
    fn filters(&self, subframe: usize) -> Filters<'_> {
        let half = if self.nlsf_interpolation_q2 == 4 {
            1
        } else {
            subframe >> 1
        };
        let harmonic_gain_q14 = self.harmonic_gain_q14[subframe];
        Filters {
            prediction_q12: &self.prediction_q12[half],
            ltp_q14: &self.ltp_q14[subframe],
            shaping_q13: &self.shaping_q13[subframe][..self.shaping_order],
            low_frequency_ma_q14: i32::from(self.low_frequency_ma_q14[subframe]),
            low_frequency_ar_q14: i32::from(self.low_frequency_ar_q14[subframe]),
            tilt_q14: self.tilt_q14[subframe],
            harmonic_sides_q14: harmonic_gain_q14 >> 2,
            harmonic_center_q14: harmonic_gain_q14 >> 1,
            gain_q10: self.gains_q16[subframe] >> 6,
            offset_q10: self.offset_q10(),
            lambda_q10: self.lambda_q10,
            voiced: self.is_voiced(),
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Filters<'a> {
    prediction_q12: &'a [i16; MAX_LPC_ORDER],
    ltp_q14: &'a [i16; LTP_ORDER],
    shaping_q13: &'a [i16],
    low_frequency_ma_q14: i32,
    low_frequency_ar_q14: i32,
    tilt_q14: i32,
    harmonic_sides_q14: i32,
    harmonic_center_q14: i32,
    gain_q10: i32,
    offset_q10: i32,
    lambda_q10: i32,
    voiced: bool,
}

/// Buffers with the past and the current frame.
#[derive(Debug)]
struct Signals {
    output: [i16; MAX_LTP_MEMORY + MAX_FRAME_LENGTH],
    shape_q14: [i32; MAX_LTP_MEMORY + MAX_FRAME_LENGTH],
    /// The excitation before short-term prediction, which long-term prediction uses.
    excitation_q15: [i32; MAX_LTP_MEMORY + MAX_FRAME_LENGTH],
    /// Where the current subframe starts in `output` and `shape_q14`.
    start: usize,
    /// Where the current subframe starts in `excitation_q15`.
    excitation_start: usize,
}

impl Signals {
    fn new(state: &QuantizerState, memory: usize) -> Self {
        let mut signals = Self {
            output: [0; MAX_LTP_MEMORY + MAX_FRAME_LENGTH],
            shape_q14: [0; MAX_LTP_MEMORY + MAX_FRAME_LENGTH],
            excitation_q15: [0; MAX_LTP_MEMORY + MAX_FRAME_LENGTH],
            start: memory,
            excitation_start: memory,
        };
        signals.output[..memory].copy_from_slice(&state.output[..memory]);
        signals.shape_q14[..memory].copy_from_slice(&state.shape_q14[..memory]);
        signals
    }

    /// Keeps the end of the frame for the next one.
    fn save(&self, state: &mut QuantizerState, memory: usize) {
        state.output[..memory].copy_from_slice(&self.output[self.start - memory..self.start]);
        state.shape_q14[..memory].copy_from_slice(&self.shape_q14[self.start - memory..self.start]);
    }

    /// Scales the signals for a new subframe. If the gain changes, gives the factor for the states of the caller.
    ///
    /// The last `delay` samples of the excitation are not final yet.
    fn begin_subframe(
        &mut self,
        parameters: &Parameters,
        subframe: usize,
        input: &[i16],
        scaled_q10: &mut [i32],
        previous_gain_q16: &mut i32,
        delay: usize,
    ) -> Option<i32> {
        let memory = parameters.ltp_memory();
        let lag = parameters.lags[subframe];
        let gain_q16 = parameters.gains_q16[subframe];
        let inverse_gain_q31 = inverse32_var_q(gain_q16.max(1), 47);
        let inverse_gain_q26 = rshift_round(inverse_gain_q31, 5);
        for (out, &x) in scaled_q10.iter_mut().zip(input) {
            *out = smulww(i32::from(x), inverse_gain_q26);
        }

        let filters_past = parameters.filters_past(subframe);
        if filters_past {
            self.excitation_start = memory;
            let scale_q31 = if subframe == 0 {
                smulwb(inverse_gain_q31, parameters.ltp_scale_q14) << 2
            } else {
                inverse_gain_q31
            };
            let order = parameters.lpc_order;
            let length = lag + LTP_ORDER / 2;
            let mut filtered = [0; MAX_LTP_MEMORY];
            let filtered = &mut filtered[..length + order];
            let filter = &parameters.filters(subframe).prediction_q12[..order];
            lpc::analysis_filter(filtered, &self.output[self.start - length - order..self.start], filter);
            for (out, &x) in self.excitation_q15[memory - length..]
                .iter_mut()
                .zip(&filtered[order..])
            {
                *out = smulwb(scale_q31, i32::from(x));
            }
        }

        let previous = std::mem::replace(previous_gain_q16, gain_q16);
        if gain_q16 == previous {
            return None;
        }
        let factor_q16 = div32_var_q(previous, gain_q16, 16);
        scale(&mut self.shape_q14[self.start - memory..self.start], factor_q16);
        if parameters.is_voiced() && !filters_past {
            let start = self.excitation_start - lag - LTP_ORDER / 2;
            scale(
                &mut self.excitation_q15[start..self.excitation_start - delay],
                factor_q16,
            );
        }
        Some(factor_q16)
    }

    /// The prediction of a sample from the previous period. It has 13 fractional bits.
    #[inline]
    fn long_term_prediction(&self, filters: &Filters<'_>, lag: usize, i: usize) -> i32 {
        let end = self.excitation_start + i + LTP_ORDER / 2 + 1 - lag;
        lpc::long_term_prediction(filters.ltp_q14, &self.excitation_q15[end - LTP_ORDER..end])
    }

    /// The noise of the previous period, filtered. It has 12 fractional bits.
    #[inline]
    fn harmonic_shaping(&self, filters: &Filters<'_>, lag: usize, i: usize) -> i32 {
        let end = self.start + i + 2 - lag;
        let shape: &[i32] = &self.shape_q14[end - 3..end];
        smlawb(
            smulwb(shape[2].saturating_add(shape[0]), filters.harmonic_sides_q14),
            shape[1],
            filters.harmonic_center_q14,
        )
    }
}

fn scale(values: &mut [i32], factor_q16: i32) {
    for value in values {
        *value = smulww(factor_q16, *value);
    }
}

/// A quantized value of the residual, and the cost of using it.
#[derive(Clone, Copy, Debug)]
struct Level {
    value_q10: i32,
    cost_q20: i32,
}

/// The two quantized values that are the closest to a residual.
///
/// Without branches, because the residual is close to noise.
#[inline]
fn closest_levels(residual_q10: i32, offset_q10: i32, lambda_q10: i32) -> [Level; 2] {
    let q_q10 = residual_q10 - offset_q10;
    // For a low rate, prefer the values closer to zero.
    let bias = if lambda_q10 > 2048 { lambda_q10 / 2 - 512 } else { 0 };
    let q_q10 = {
        let rest = q_q10 - q_q10.clamp(-bias, bias);
        // Just below zero, the two values are -1 and 0.
        if q_q10 < 0 {
            rest.min(-1)
        } else {
            rest
        }
    };
    let q = q_q10 >> 10;
    let first_q10 = (q << 10) - q.signum() * QUANT_LEVEL_ADJUST_Q10 + offset_q10;
    // One of the values is zero, without adjustment.
    let next_to_zero = i32::from(q == 0) | i32::from(q == -1);
    let second_q10 = first_q10 + 1024 - next_to_zero * QUANT_LEVEL_ADJUST_Q10;
    [first_q10, second_q10].map(|value_q10| {
        let error_q10 = residual_q10 - value_q10;
        let rate_q20 = smulbb(value_q10.abs(), lambda_q10);
        Level {
            value_q10,
            cost_q20: rate_q20.wrapping_add(smulbb(error_q10, error_q10)),
        }
    })
}

/// The product of a filter and the last samples, plus a rounding term.
#[inline]
fn short_term_prediction<const ORDER: usize>(history_q14: &[i32], a_q12: &[i16; MAX_LPC_ORDER]) -> i32 {
    let history: &[i32; ORDER] = history_q14[history_q14.len() - ORDER..]
        .try_into()
        .expect("the slice has this length");
    let mut sum = ORDER as i32 / 2;
    // The last sample comes last, because it is not ready before.
    for j in (0..ORDER).rev() {
        sum = smlawb(sum, history[ORDER - 1 - j], i32::from(a_q12[j]));
    }
    sum
}

/// The result of the quantization of a frame.
#[derive(Clone, Debug)]
pub(super) struct Quantized {
    /// The seed that the decoder must use.
    pub(super) seed: i8,
    /// The state for the next frame.
    pub(super) state: QuantizerState,
}

impl QuantizerState {
    /// The state after a reset.
    pub(super) fn new() -> Self {
        Self {
            output: [0; MAX_LTP_MEMORY],
            shape_q14: [0; MAX_LTP_MEMORY],
            lpc_q14: [0; MAX_LPC_ORDER],
            ar_q14: [0; MAX_SHAPING_ORDER],
            low_frequency_q14: 0,
            difference_q14: 0,
            lag: 100,
            gain_q16: 1 << 16,
        }
    }

    pub(super) fn quantize(&self, parameters: &Parameters, input: &[i16], pulses: &mut [i8]) -> Quantized {
        let delayed = parameters.paths > 1 || parameters.warping_q16 > 0;
        let mut state = self.clone();
        let seed = match (delayed, parameters.lpc_order == MAX_LPC_ORDER) {
            (false, false) => state.quantize_simply::<10>(parameters, input, pulses),
            (false, true) => state.quantize_simply::<16>(parameters, input, pulses),
            (true, false) => state.quantize_with_delay::<10>(parameters, input, pulses),
            (true, true) => state.quantize_with_delay::<16>(parameters, input, pulses),
        };
        Quantized { seed, state }
    }
}

const _: () = assert!(4 * MAX_SUBFRAME_LENGTH == MAX_LTP_MEMORY);
