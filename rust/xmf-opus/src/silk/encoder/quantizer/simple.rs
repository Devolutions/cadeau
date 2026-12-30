//! The quantizer that decides each sample at once.

use super::{closest_levels, scale, short_term_prediction, Parameters, QuantizerState, Signals};
use crate::silk::fixed::{rand, rshift_round, smlawb, smulwb};
use crate::silk::{lpc, MAX_LPC_ORDER, MAX_SUBFRAME_LENGTH};

impl QuantizerState {
    pub(super) fn quantize_simply<const ORDER: usize>(
        &mut self,
        parameters: &Parameters,
        input: &[i16],
        pulses: &mut [i8],
    ) -> i8 {
        let length = parameters.subframe_length;
        let memory = parameters.ltp_memory();
        let mut signals = Signals::new(self, memory);
        let mut seed = i32::from(parameters.seed);
        let mut lag = self.lag;
        let mut lpc_q14 = [0; MAX_LPC_ORDER + MAX_SUBFRAME_LENGTH];
        lpc_q14[..MAX_LPC_ORDER].copy_from_slice(&self.lpc_q14);
        let mut scaled_q10 = [0; MAX_SUBFRAME_LENGTH];
        let scaled_q10 = &mut scaled_q10[..length];

        for (k, (input, pulses)) in input
            .chunks_exact(length)
            .zip(pulses.chunks_exact_mut(length))
            .enumerate()
        {
            let filters = parameters.filters(k);
            if filters.voiced {
                lag = parameters.lags[k];
            }
            let factor = signals.begin_subframe(parameters, k, input, scaled_q10, &mut self.gain_q16, 0);
            if let Some(factor_q16) = factor {
                scale(std::slice::from_mut(&mut self.low_frequency_q14), factor_q16);
                scale(std::slice::from_mut(&mut self.difference_q14), factor_q16);
                scale(&mut lpc_q14[..MAX_LPC_ORDER], factor_q16);
                scale(&mut self.ar_q14, factor_q16);
            }

            let order = filters.shaping_q13.len();
            for (i, (&x_q10, pulse)) in scaled_q10.iter().zip(pulses).enumerate() {
                seed = rand(seed);
                let prediction_q10 =
                    short_term_prediction::<ORDER>(&lpc_q14[..MAX_LPC_ORDER + i], filters.prediction_q12);
                let long_term_q13 = if filters.voiced {
                    signals.long_term_prediction(&filters, lag, i)
                } else {
                    0
                };

                // The shaped noise of the past.
                for j in (1..order).rev() {
                    self.ar_q14[j] = self.ar_q14[j - 1];
                }
                self.ar_q14[0] = self.difference_q14;
                let mut ar_q12 = order as i32 / 2;
                for (&s, &c) in self.ar_q14[..order].iter().zip(filters.shaping_q13).rev() {
                    ar_q12 = smlawb(ar_q12, s, i32::from(c));
                }
                let ar_q12 = smlawb(ar_q12 << 1, self.low_frequency_q14, filters.tilt_q14);
                let last_shape_q14 = signals.shape_q14[signals.start + i - 1];
                let low_q12 = smlawb(
                    smulwb(last_shape_q14, filters.low_frequency_ma_q14),
                    self.low_frequency_q14,
                    filters.low_frequency_ar_q14,
                );

                let sum_q12 = (prediction_q10 << 2).wrapping_sub(ar_q12).wrapping_sub(low_q12);
                let target_q10 = if lag > 0 {
                    let harmonic_q13 = signals.harmonic_shaping(&filters, lag, i) << 1;
                    let sum_q13 = long_term_q13.wrapping_sub(harmonic_q13).wrapping_add(sum_q12 << 1);
                    rshift_round(sum_q13, 3)
                } else {
                    rshift_round(sum_q12, 2)
                };

                let sign = if seed < 0 { -1 } else { 1 };
                let residual_q10 = x_q10.wrapping_sub(target_q10).wrapping_mul(sign);
                let residual_q10 = residual_q10.clamp(-(31 << 10), 30 << 10);
                let [first, second] = closest_levels(residual_q10, filters.offset_q10, filters.lambda_q10);
                let level = if second.cost_q20 < first.cost_q20 {
                    second
                } else {
                    first
                };
                *pulse = rshift_round(level.value_q10, 10) as i8;

                // Run the decoder.
                let excitation_q14 = (level.value_q10 << 4) * sign;
                let excitation_q14 = excitation_q14.wrapping_add(long_term_q13 << 1);
                let output_q14 = excitation_q14.wrapping_add(prediction_q10 << 4);
                signals.output[signals.start + i] = lpc::scale_q14(output_q14, filters.gain_q10);
                lpc_q14[MAX_LPC_ORDER + i] = output_q14;
                signals.excitation_q15[signals.excitation_start + i] = excitation_q14 << 1;

                self.difference_q14 = output_q14.wrapping_sub(x_q10 << 4);
                self.low_frequency_q14 = self.difference_q14.wrapping_sub(ar_q12 << 2);
                signals.shape_q14[signals.start + i] = self.low_frequency_q14.wrapping_sub(low_q12 << 2);
                seed = seed.wrapping_add(i32::from(*pulse));
            }
            lpc_q14.copy_within(length..length + MAX_LPC_ORDER, 0);
            signals.start += length;
            signals.excitation_start += length;
        }

        self.lpc_q14.copy_from_slice(&lpc_q14[..MAX_LPC_ORDER]);
        self.lag = parameters.lags[parameters.subframes - 1];
        signals.save(self, memory);
        parameters.seed
    }
}
