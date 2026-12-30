//! Decoding of the frames of one channel.

use super::cng::ComfortNoise;
use super::plc::Concealment;
use super::{idle_resampler, LostFlag};
use crate::range::RangeDecoder;
use crate::silk::fixed::{div32_var_q, fix, inverse32_var_q, rand, smulwb, smulww};
use crate::silk::resampler::{Direction, Resampler};
use crate::silk::side_info::{nlsf_codebook, PreviousPitch, SideInfo};
use crate::silk::tables::{LTP_CODEBOOKS, LTP_SCALES_Q14, QUANTIZATION_OFFSETS_Q10};
use crate::silk::{
    gains, lpc, nlsf, pitch, pulses, Conditional, SignalType, SilkError, LTP_MEMORY_MS, LTP_ORDER, MAX_FRAMES,
    MAX_FRAME_LENGTH, MAX_LPC_ORDER, MAX_LTP_MEMORY, MAX_SUBFRAMES, MAX_SUBFRAME_LENGTH, MIN_LPC_ORDER,
    QUANT_LEVEL_ADJUST_Q10,
};

/// Applied to the prediction filter of the first frame after a loss.
const BANDWIDTH_AFTER_LOSS_Q16: i32 = 63570;

/// The parameters of a frame, ready to use.
#[derive(Clone, Debug, Default)]
pub(super) struct Parameters {
    pub(super) lags: [usize; MAX_SUBFRAMES],
    pub(super) gains_q16: [i32; MAX_SUBFRAMES],
    /// The filters of both halves of the frame.
    pub(super) lpc_q12: [[i16; MAX_LPC_ORDER]; 2],
    pub(super) ltp_q14: [[i16; LTP_ORDER]; MAX_SUBFRAMES],
    pub(super) ltp_scale_q14: i32,
}

#[derive(Clone, Debug)]
pub(super) struct Channel {
    previous_gain_q16: i32,
    pub(super) excitation_q14: [i32; MAX_FRAME_LENGTH],
    pub(super) lpc_state_q14: [i32; MAX_LPC_ORDER],
    /// The last samples of output, and space for the first half of a frame.
    pub(super) history: [i16; MAX_LTP_MEMORY + 2 * MAX_SUBFRAME_LENGTH],
    pub(super) previous_lag: usize,
    pub(super) previous_gain_index: i8,
    /// 0 until the format is known.
    pub(super) rate_khz: usize,
    pub(super) api_rate: i32,
    pub(super) subframes: usize,
    pub(super) subframe_length: usize,
    pub(super) frame_length: usize,
    pub(super) ltp_memory: usize,
    pub(super) lpc_order: usize,
    pub(super) previous_nlsf_q15: nlsf::Nlsf,
    pub(super) first_frame_after_reset: bool,
    pub(super) frames_decoded: usize,
    pub(super) frames_per_packet: usize,
    previous_pitch: PreviousPitch,
    /// Which frames of the packet have speech.
    pub(super) active: [bool; MAX_FRAMES],
    /// Which frames of the previous packet are in this one, for error correction.
    pub(super) corrected: [bool; MAX_FRAMES],
    pub(super) resampler: Resampler,
    pub(super) info: SideInfo,
    comfort_noise: ComfortNoise,
    pub(super) losses: u32,
    pub(super) previous_signal_type: SignalType,
    pub(super) concealment: Concealment,
}

impl Channel {
    pub(super) fn new() -> Self {
        Self {
            previous_gain_q16: 65536,
            excitation_q14: [0; MAX_FRAME_LENGTH],
            lpc_state_q14: [0; MAX_LPC_ORDER],
            history: [0; MAX_LTP_MEMORY + 2 * MAX_SUBFRAME_LENGTH],
            previous_lag: 0,
            previous_gain_index: 0,
            rate_khz: 0,
            api_rate: 0,
            subframes: 0,
            subframe_length: 0,
            frame_length: 0,
            ltp_memory: 0,
            lpc_order: 0,
            previous_nlsf_q15: [0; MAX_LPC_ORDER],
            first_frame_after_reset: true,
            frames_decoded: 0,
            frames_per_packet: 0,
            previous_pitch: PreviousPitch::default(),
            active: [false; MAX_FRAMES],
            corrected: [false; MAX_FRAMES],
            resampler: idle_resampler(),
            info: SideInfo::default(),
            comfort_noise: ComfortNoise::new(),
            losses: 0,
            previous_signal_type: SignalType::Inactive,
            concealment: Concealment::new(),
        }
    }

    pub(super) fn set_format(&mut self, rate_khz: usize, subframes: usize, api_rate: i32) -> Result<(), SilkError> {
        if self.rate_khz != rate_khz || self.api_rate != api_rate {
            self.resampler = Resampler::new(rate_khz as i32 * 1000, api_rate, Direction::Decode)?;
            self.api_rate = api_rate;
        }
        self.subframes = subframes;
        self.subframe_length = 5 * rate_khz;
        self.frame_length = subframes * self.subframe_length;
        if self.rate_khz != rate_khz {
            self.ltp_memory = LTP_MEMORY_MS * rate_khz;
            self.lpc_order = if rate_khz == 16 { MAX_LPC_ORDER } else { MIN_LPC_ORDER };
            self.rate_khz = rate_khz;
            self.forget_signal();
        }
        Ok(())
    }

    /// Forgets what the next frame would be predicted from.
    pub(super) fn forget_signal(&mut self) {
        self.history.fill(0);
        self.lpc_state_q14.fill(0);
        self.previous_lag = 100;
        self.previous_gain_index = 10;
        self.previous_signal_type = SignalType::Inactive;
        self.first_frame_after_reset = true;
    }

    /// Whether the packet has error correction for a frame.
    pub(super) fn corrected_frame(&self, frame: usize) -> bool {
        self.corrected.get(frame).copied().unwrap_or(false)
    }

    pub(super) fn decode_side_info(&mut self, range: &mut RangeDecoder<'_>, active: bool, conditional: Conditional) {
        self.info.decode(
            range,
            &mut self.previous_pitch,
            self.rate_khz,
            self.subframes,
            active,
            conditional,
        );
    }

    /// Decodes or conceals a frame. The length of `out` is the one of the frame.
    pub(super) fn decode_frame(
        &mut self,
        range: &mut RangeDecoder<'_>,
        out: &mut [i16],
        lost: LostFlag,
        conditional: Conditional,
    ) {
        let mut parameters = Parameters::default();
        let present = match lost {
            LostFlag::Normal => true,
            LostFlag::Lost => false,
            LostFlag::Correction => self.corrected_frame(self.frames_decoded),
        };
        if present {
            let active = lost == LostFlag::Correction || self.active[self.frames_decoded];
            self.decode_side_info(range, active, conditional);
            let pulses = pulses::decode(range, self.info.signal_type, self.info.high_offset, self.frame_length);
            self.decode_parameters(&mut parameters, conditional);
            self.synthesize(&mut parameters, &pulses, out);
            self.update_history(out);
            self.update_concealment(&parameters);
            self.losses = 0;
            self.previous_signal_type = self.info.signal_type;
            self.first_frame_after_reset = false;
        } else {
            self.conceal(&mut parameters, out);
            self.update_history(out);
        }
        self.add_comfort_noise(&parameters, out);
        self.concealment.glue(self.losses > 0, out);
        self.previous_lag = parameters.lags[self.subframes - 1];
    }

    fn update_history(&mut self, out: &[i16]) {
        let kept = self.ltp_memory - self.frame_length;
        self.history.copy_within(self.frame_length..self.ltp_memory, 0);
        self.history[kept..self.ltp_memory].copy_from_slice(out);
    }

    fn update_concealment(&mut self, parameters: &Parameters) {
        self.concealment.set_rate(self.rate_khz, self.frame_length);
        self.concealment.update(
            parameters,
            self.info.signal_type,
            self.subframes,
            self.subframe_length,
            self.lpc_order,
        );
    }

    fn conceal(&mut self, parameters: &mut Parameters, out: &mut [i16]) {
        self.concealment.set_rate(self.rate_khz, self.frame_length);
        let lag = self.run_concealment(out);
        parameters.lags = [lag; MAX_SUBFRAMES];
        self.losses += 1;
    }

    fn add_comfort_noise(&mut self, parameters: &Parameters, out: &mut [i16]) {
        self.comfort_noise.set_rate(self.rate_khz, self.lpc_order);
        if self.losses > 0 {
            self.comfort_noise
                .add(self.concealment.random_gain_q16(), self.lpc_order, out);
        } else {
            if self.previous_signal_type == SignalType::Inactive {
                self.comfort_noise.update(
                    &self.previous_nlsf_q15[..self.lpc_order],
                    &parameters.gains_q16[..self.subframes],
                    &self.excitation_q14[..self.frame_length],
                );
            }
            self.comfort_noise.forget_signal(self.lpc_order);
        }
    }

    fn decode_parameters(&mut self, parameters: &mut Parameters, conditional: Conditional) {
        parameters.gains_q16 = gains::dequantize(
            &self.info.gains[..self.subframes],
            &mut self.previous_gain_index,
            conditional == Conditional::Dependent,
        );

        let order = self.lpc_order;
        let nlsf_q15 = nlsf_codebook(self.rate_khz).decode(&self.info.nlsf);
        parameters.lpc_q12[1] = nlsf::to_lpc(&nlsf_q15[..order]);
        if self.first_frame_after_reset {
            self.info.nlsf_interpolation_q2 = 4;
        }
        let interpolation_q2 = i32::from(self.info.nlsf_interpolation_q2);
        parameters.lpc_q12[0] = if interpolation_q2 < 4 {
            let interpolated = nlsf::interpolate(&self.previous_nlsf_q15, &nlsf_q15, interpolation_q2);
            nlsf::to_lpc(&interpolated[..order])
        } else {
            parameters.lpc_q12[1]
        };
        self.previous_nlsf_q15[..order].copy_from_slice(&nlsf_q15[..order]);
        if self.losses > 0 {
            for filter in &mut parameters.lpc_q12 {
                lpc::expand_bandwidth(&mut filter[..order], BANDWIDTH_AFTER_LOSS_Q16);
            }
        }

        if self.info.signal_type == SignalType::Voiced {
            parameters.lags = pitch::decode_lags(self.info.lag, self.info.contour, self.rate_khz, self.subframes);
            let vectors_q7 = LTP_CODEBOOKS[self.info.ltp_periodicity as usize].vectors_q7;
            for (taps, &index) in parameters.ltp_q14.iter_mut().zip(&self.info.ltp[..self.subframes]) {
                *taps = vectors_q7[index as usize].map(|b| i16::from(b) << 7);
            }
            parameters.ltp_scale_q14 = i32::from(LTP_SCALES_Q14[self.info.ltp_scale as usize]);
        } else {
            self.info.ltp_periodicity = 0;
        }
    }

    /// Makes the signal from the excitation and the parameters.
    fn synthesize(&mut self, parameters: &mut Parameters, pulses: &[i16; MAX_FRAME_LENGTH], out: &mut [i16]) {
        let voiced = self.info.signal_type == SignalType::Voiced;
        let (memory, order) = (self.ltp_memory, self.lpc_order);
        let interpolated = self.info.nlsf_interpolation_q2 < 4;
        self.decode_excitation(pulses);

        let mut whitened = [0i16; MAX_LTP_MEMORY];
        let mut ltp_q15 = [0i32; MAX_LTP_MEMORY + MAX_FRAME_LENGTH];
        let mut lpc_q14 = [0i32; MAX_LPC_ORDER + MAX_SUBFRAME_LENGTH];
        let lpc_q14 = &mut lpc_q14[..MAX_LPC_ORDER + self.subframe_length];
        lpc_q14[..MAX_LPC_ORDER].copy_from_slice(&self.lpc_state_q14);

        for k in 0..self.subframes {
            let start = k * self.subframe_length;
            let excitation_q14 = &self.excitation_q14[start..][..self.subframe_length];
            let filter_q12 = &parameters.lpc_q12[k >> 1][..order];
            let gain_q16 = parameters.gains_q16[k];
            let mut gain_change_q16 = 1 << 16;
            if gain_q16 != self.previous_gain_q16 {
                gain_change_q16 = div32_var_q(self.previous_gain_q16, gain_q16, 16);
                for s in &mut lpc_q14[..MAX_LPC_ORDER] {
                    *s = smulww(gain_change_q16, *s);
                }
                self.previous_gain_q16 = gain_q16;
            }

            // Avoid an abrupt change from a concealed voiced signal to an unvoiced one.
            let transition =
                self.losses > 0 && self.previous_signal_type == SignalType::Voiced && !voiced && k < MAX_SUBFRAMES / 2;
            if transition {
                parameters.ltp_q14[k] = [0, 0, fix(0.25, 14) as i16, 0, 0];
                parameters.lags[k] = self.previous_lag;
            }

            let residual_q14 = &mut lpc_q14[MAX_LPC_ORDER..];
            if voiced || transition {
                let lag = parameters.lags[k];
                let position = memory + start;
                let past = position - lag - LTP_ORDER / 2..position;
                if k == 0 || (k == 2 && interpolated) {
                    // Remove the prediction from the past output, with the current filter.
                    let first = memory - lag - order - LTP_ORDER / 2;
                    if k == 2 {
                        self.history[memory..][..start].copy_from_slice(&out[..start]);
                    }
                    lpc::analysis_filter(
                        &mut whitened[first..memory],
                        &self.history[first + start..memory + start],
                        filter_q12,
                    );
                    let mut inverse_gain_q31 = inverse32_var_q(gain_q16, 47);
                    if k == 0 {
                        inverse_gain_q31 = smulwb(inverse_gain_q31, parameters.ltp_scale_q14) << 2;
                    }
                    for (out, &x) in ltp_q15[past].iter_mut().zip(&whitened[first + order..memory]) {
                        *out = smulwb(inverse_gain_q31, i32::from(x));
                    }
                } else if gain_change_q16 != 1 << 16 {
                    for s in &mut ltp_q15[past] {
                        *s = smulww(gain_change_q16, *s);
                    }
                }

                let taps_q14 = &parameters.ltp_q14[k];
                for (i, (residual, &excitation)) in residual_q14.iter_mut().zip(excitation_q14).enumerate() {
                    let past = &ltp_q15[position + i - lag - LTP_ORDER / 2..][..LTP_ORDER];
                    let prediction_q13 = lpc::long_term_prediction(taps_q14, past);
                    *residual = excitation.wrapping_add(prediction_q13 << 1);
                    ltp_q15[position + i] = *residual << 1;
                }
            } else {
                residual_q14.copy_from_slice(excitation_q14);
            }

            let gain_q10 = gain_q16 >> 6;
            let out = &mut out[start..][..self.subframe_length];
            lpc::synthesis_filter(lpc_q14, filter_q12, |i, s| out[i] = lpc::scale_q14(s, gain_q10));
            lpc_q14.copy_within(self.subframe_length.., 0);
        }
        self.lpc_state_q14.copy_from_slice(&lpc_q14[..MAX_LPC_ORDER]);
    }

    /// Adds the quantization offset and random signs.
    fn decode_excitation(&mut self, pulses: &[i16; MAX_FRAME_LENGTH]) {
        let offsets_q10 = &QUANTIZATION_OFFSETS_Q10[self.info.signal_type as usize >> 1];
        let offset_q14 = i32::from(offsets_q10[usize::from(self.info.high_offset)]) << 4;
        let mut seed = i32::from(self.info.seed);
        for (out, &pulse) in self.excitation_q14[..self.frame_length].iter_mut().zip(pulses) {
            let pulse = i32::from(pulse);
            seed = rand(seed);
            let value = (pulse << 14) - pulse.signum() * (QUANT_LEVEL_ADJUST_Q10 << 4) + offset_q14;
            *out = if seed < 0 { -value } else { value };
            seed = seed.wrapping_add(pulse);
        }
    }
}
