//! Concealment of lost packets, by a repetition of the past that fades out.

use super::channel::{Channel, Parameters};
use crate::silk::fixed::{
    clz32, inverse32_var_q, rand, rshift_round, sat16, smlawb, smulbb, smulwb, smulww, sqrt_approx, sum_sqr_shift,
};
use crate::silk::{lpc, SignalType, LTP_ORDER, MAX_FRAME_LENGTH, MAX_LPC_ORDER, MAX_LTP_MEMORY, MAX_SUBFRAME_LENGTH};

/// Attenuations of the harmonic part and of the random part, for the first frame and for the next ones.
const HARMONIC_ATTENUATION_Q15: [i32; 2] = [32440, 31130];
const RANDOM_ATTENUATION_VOICED_Q15: [i32; 2] = [31130, 26214];
const RANDOM_ATTENUATION_UNVOICED_Q15: [i32; 2] = [32440, 29491];

const BANDWIDTH_Q16: i32 = 64881; // 0.99
const MIN_LTP_GAIN_Q14: i32 = 11469;
const MAX_LTP_GAIN_Q14: i32 = 15565;
const RANDOM_LENGTH: usize = 128;
const LOG2_INVERSE_GAIN_HIGH: u32 = 3;
const LOG2_INVERSE_GAIN_LOW: u32 = 8;
const PITCH_DRIFT_Q16: i32 = 655;
const MAX_LAG_MS: usize = 18;

/// What is known of the last frames.
#[derive(Clone, Debug)]
pub(super) struct Concealment {
    lag_q8: i32,
    ltp_q14: [i16; LTP_ORDER],
    lpc_q12: [i16; MAX_LPC_ORDER],
    last_frame_lost: bool,
    seed: i32,
    random_scale_q14: i16,
    energy: i32,
    energy_shift: i32,
    ltp_scale_q14: i32,
    /// Gains of the last two subframes.
    gains_q16: [i32; 2],
    rate_khz: usize,
    subframes: usize,
    subframe_length: usize,
}

impl Concealment {
    pub(super) fn new() -> Self {
        Self {
            lag_q8: 0,
            ltp_q14: [0; LTP_ORDER],
            lpc_q12: [0; MAX_LPC_ORDER],
            last_frame_lost: false,
            seed: 0,
            random_scale_q14: 0,
            energy: 0,
            energy_shift: 0,
            ltp_scale_q14: 0,
            gains_q16: [1 << 16; 2],
            rate_khz: 0,
            subframes: 2,
            subframe_length: 20,
        }
    }

    /// Must be called for each frame. A new rate resets a part of the state.
    pub(super) fn set_rate(&mut self, rate_khz: usize, frame_length: usize) {
        if self.rate_khz != rate_khz {
            self.rate_khz = rate_khz;
            self.lag_q8 = (frame_length as i32) << 7;
            self.gains_q16 = [1 << 16; 2];
            self.subframes = 2;
            self.subframe_length = 20;
        }
    }

    /// The gain of the noise in the concealed signal.
    pub(super) fn random_gain_q16(&self) -> i32 {
        smulww(i32::from(self.random_scale_q14), self.gains_q16[1])
    }

    /// Learns from a frame that is not lost.
    pub(super) fn update(
        &mut self,
        parameters: &Parameters,
        signal_type: SignalType,
        subframes: usize,
        subframe_length: usize,
        lpc_order: usize,
    ) {
        self.ltp_q14 = [0; LTP_ORDER];
        if signal_type == SignalType::Voiced {
            // Take the largest gain of the subframes that the last pitch period covers.
            let mut gain_q14 = 0;
            let covered = parameters.lags[subframes - 1].div_ceil(subframe_length);
            for k in (0..subframes).rev().take(covered) {
                let sum = parameters.ltp_q14[k].iter().map(|&b| i32::from(b)).sum();
                if sum > gain_q14 {
                    gain_q14 = sum;
                    self.lag_q8 = (parameters.lags[k] as i32) << 8;
                }
            }
            let tap = i32::from(gain_q14 as i16);
            self.ltp_q14[LTP_ORDER / 2] = if gain_q14 < MIN_LTP_GAIN_Q14 {
                smulbb(tap, (MIN_LTP_GAIN_Q14 << 10) / gain_q14.max(1)) >> 10
            } else if gain_q14 > MAX_LTP_GAIN_Q14 {
                smulbb(tap, (MAX_LTP_GAIN_Q14 << 14) / gain_q14) >> 14
            } else {
                tap
            } as i16;
        } else {
            self.lag_q8 = ((self.rate_khz * MAX_LAG_MS) as i32) << 8;
        }
        self.lpc_q12[..lpc_order].copy_from_slice(&parameters.lpc_q12[1][..lpc_order]);
        self.ltp_scale_q14 = parameters.ltp_scale_q14;
        self.gains_q16
            .copy_from_slice(&parameters.gains_q16[subframes - 2..subframes]);
        self.subframes = subframes;
        self.subframe_length = subframe_length;
    }

    /// Makes the change from concealed frames to a good one smooth, in case the energy increases.
    pub(super) fn glue(&mut self, lost: bool, frame: &mut [i16]) {
        if lost {
            (self.energy, self.energy_shift) = sum_sqr_shift(frame);
            self.last_frame_lost = true;
            return;
        }
        if !self.last_frame_lost {
            return;
        }
        self.last_frame_lost = false;
        let (mut energy, shift) = sum_sqr_shift(frame);
        if shift > self.energy_shift {
            self.energy >>= shift - self.energy_shift;
        } else {
            energy >>= self.energy_shift - shift;
        }
        if energy <= self.energy {
            return;
        }
        let zeros = clz32(self.energy) - 1;
        self.energy <<= zeros;
        let energy = energy >> (24 - zeros).max(0);
        let ratio_q24 = self.energy / energy.max(1);
        let mut gain_q16 = sqrt_approx(ratio_q24) << 4;
        let slope_q16 = ((1 << 16) - gain_q16) / frame.len() as i32 * 4;
        for x in frame {
            *x = smulwb(gain_q16, i32::from(*x)) as i16;
            gain_q16 += slope_q16;
            if gain_q16 > 1 << 16 {
                break;
            }
        }
    }
}

impl Channel {
    /// The last subframe that has the least energy, to draw noise from. The energy includes the gain.
    fn random_source(&self, gains_q10: [i32; 2]) -> &[i32; RANDOM_LENGTH] {
        let mut energies = [(0, 0); 2];
        let last_two = &self.excitation_q14[(self.subframes - 2) * self.subframe_length..self.frame_length];
        for ((energy, excitation), gain_q10) in energies
            .iter_mut()
            .zip(last_two.chunks_exact(self.subframe_length))
            .zip(gains_q10)
        {
            let mut scaled = [0; MAX_SUBFRAME_LENGTH];
            for (out, &x) in scaled.iter_mut().zip(excitation) {
                *out = sat16(smulww(x, gain_q10) >> 8);
            }
            *energy = sum_sqr_shift(&scaled[..self.subframe_length]);
        }
        let [(energy1, shift1), (energy2, shift2)] = energies;
        let plc = &self.concealment;
        let subframes = if energy1 >> shift2 < energy2 >> shift1 {
            plc.subframes - 1
        } else {
            plc.subframes
        };
        let start = (subframes * plc.subframe_length).saturating_sub(RANDOM_LENGTH);
        self.excitation_q14[start..][..RANDOM_LENGTH]
            .try_into()
            .expect("the slice has this length")
    }

    /// Makes up a frame. The result is the last pitch lag.
    pub(super) fn run_concealment(&mut self, out: &mut [i16]) -> usize {
        let order = self.lpc_order;
        let memory = self.ltp_memory;
        let gains_q10 = self.concealment.gains_q16.map(|gain| gain >> 6);
        let random_source = *self.random_source(gains_q10);

        let voiced = self.previous_signal_type == SignalType::Voiced;
        let later = usize::from(self.losses > 0);
        let harmonic_gain_q15 = HARMONIC_ATTENUATION_Q15[later];
        let mut random_gain_q15 = if voiced {
            RANDOM_ATTENUATION_VOICED_Q15[later]
        } else {
            RANDOM_ATTENUATION_UNVOICED_Q15[later]
        };

        let plc = &mut self.concealment;
        if self.first_frame_after_reset {
            plc.lpc_q12 = [0; MAX_LPC_ORDER];
        }
        lpc::expand_bandwidth(&mut plc.lpc_q12[..order], BANDWIDTH_Q16);
        let filter_q12 = plc.lpc_q12;
        let filter_q12 = &filter_q12[..order];

        let mut random_scale_q14 = plc.random_scale_q14;
        if self.losses == 0 {
            random_scale_q14 = 1 << 14;
            if voiced {
                for &b in &plc.ltp_q14 {
                    random_scale_q14 = random_scale_q14.wrapping_sub(b);
                }
                let scale = i32::from(random_scale_q14.max(3277));
                random_scale_q14 = (smulbb(scale, plc.ltp_scale_q14) >> 14) as i16;
            } else {
                // Less noise if the filter has a high gain.
                let inverse_gain_q30 = lpc::inverse_prediction_gain_q30(filter_q12);
                let scale_q30 = inverse_gain_q30
                    .min(1 << (30 - LOG2_INVERSE_GAIN_HIGH))
                    .max(1 << (30 - LOG2_INVERSE_GAIN_LOW))
                    << LOG2_INVERSE_GAIN_HIGH;
                random_gain_q15 = smulwb(scale_q30, random_gain_q15) >> 14;
            }
        }

        let mut lag = rshift_round(plc.lag_q8, 8) as usize;
        let first = memory - lag - order - LTP_ORDER / 2;
        let mut whitened = [0i16; MAX_LTP_MEMORY];
        lpc::analysis_filter(&mut whitened[first..memory], &self.history[first..memory], filter_q12);
        let inverse_gain_q30 = inverse32_var_q(plc.gains_q16[1], 46).min(i32::MAX >> 1);
        let mut signal_q14 = [0i32; MAX_LTP_MEMORY + MAX_FRAME_LENGTH];
        let known = first + order..memory;
        for (out, &x) in signal_q14[known.clone()].iter_mut().zip(&whitened[known]) {
            *out = smulwb(inverse_gain_q30, i32::from(x));
        }

        // Repeat the pitch period, and add noise.
        let max_lag_q8 = ((MAX_LAG_MS * self.rate_khz) as i32) << 8;
        for start in (memory..memory + self.frame_length).step_by(self.subframe_length) {
            for position in start..start + self.subframe_length {
                let past = &signal_q14[position - lag - LTP_ORDER / 2..][..LTP_ORDER];
                let prediction_q12 = lpc::long_term_prediction(&plc.ltp_q14, past);
                plc.seed = rand(plc.seed);
                let random = random_source[(plc.seed >> 25) as usize & (RANDOM_LENGTH - 1)];
                signal_q14[position] = smlawb(prediction_q12, random, i32::from(random_scale_q14)) << 2;
            }
            lpc::scale_taps(&mut plc.ltp_q14, harmonic_gain_q15, 15);
            random_scale_q14 = (smulbb(i32::from(random_scale_q14), random_gain_q15) >> 15) as i16;
            plc.lag_q8 = smlawb(plc.lag_q8, plc.lag_q8, PITCH_DRIFT_Q16).min(max_lag_q8);
            lag = rshift_round(plc.lag_q8, 8) as usize;
        }
        plc.random_scale_q14 = random_scale_q14;

        let signal_q14 = &mut signal_q14[memory - MAX_LPC_ORDER..memory + self.frame_length];
        signal_q14[..MAX_LPC_ORDER].copy_from_slice(&self.lpc_state_q14);
        lpc::synthesis_filter(signal_q14, filter_q12, |i, s| out[i] = lpc::scale_q14(s, gains_q10[1]));
        self.lpc_state_q14.copy_from_slice(&signal_q14[self.frame_length..]);
        lag
    }
}
