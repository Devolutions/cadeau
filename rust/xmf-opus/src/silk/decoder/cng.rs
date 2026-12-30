//! Comfort noise, added to concealed frames so that the background noise does not stop.

use crate::silk::fixed::{rand, smultt, smulwb, smulww, sqrt_approx};
use crate::silk::{lpc, nlsf, MAX_FRAME_LENGTH, MAX_LPC_ORDER};

const GAIN_SMOOTHING_Q16: i32 = 4634;
const GAIN_THRESHOLD_Q16: i32 = 46396;
const NLSF_SMOOTHING_Q16: i32 = 16348;
const EXCITATION_MASK: usize = 255;

/// What the background noise looks like.
#[derive(Clone, Debug)]
pub(super) struct ComfortNoise {
    excitation_q14: [i32; MAX_FRAME_LENGTH],
    nlsf_q15: nlsf::Nlsf,
    state_q14: [i32; MAX_LPC_ORDER],
    gain_q16: i32,
    seed: i32,
    rate_khz: usize,
}

impl ComfortNoise {
    pub(super) fn new() -> Self {
        Self {
            excitation_q14: [0; MAX_FRAME_LENGTH],
            nlsf_q15: [0; MAX_LPC_ORDER],
            state_q14: [0; MAX_LPC_ORDER],
            gain_q16: 0,
            seed: 0,
            rate_khz: 0,
        }
    }

    /// Must be called for each frame. A new rate resets the noise.
    pub(super) fn set_rate(&mut self, rate_khz: usize, lpc_order: usize) {
        if self.rate_khz == rate_khz {
            return;
        }
        self.rate_khz = rate_khz;
        let step = i16::MAX / (lpc_order as i16 + 1);
        for (nlsf, i) in self.nlsf_q15[..lpc_order].iter_mut().zip(1..) {
            *nlsf = i * step;
        }
        self.gain_q16 = 0;
        self.seed = 3_176_576;
    }

    /// Learns from a frame without speech.
    pub(super) fn update(&mut self, nlsf_q15: &[i16], gains_q16: &[i32], excitation_q14: &[i32]) {
        for (smooth, &nlsf) in self.nlsf_q15.iter_mut().zip(nlsf_q15) {
            *smooth += smulwb(i32::from(nlsf) - i32::from(*smooth), NLSF_SMOOTHING_Q16) as i16;
        }

        // Keep the excitation of the loudest subframe.
        let mut loudest = 0;
        for (i, &gain) in gains_q16.iter().enumerate() {
            if gain > gains_q16[loudest] {
                loudest = i;
            }
        }
        let length = excitation_q14.len() / gains_q16.len();
        self.excitation_q14.copy_within(..excitation_q14.len() - length, length);
        self.excitation_q14[..length].copy_from_slice(&excitation_q14[loudest * length..][..length]);

        for &gain in gains_q16 {
            self.gain_q16 += smulwb(gain - self.gain_q16, GAIN_SMOOTHING_Q16);
            if smulww(self.gain_q16, GAIN_THRESHOLD_Q16) > gain {
                self.gain_q16 = gain;
            }
        }
    }

    pub(super) fn forget_signal(&mut self, lpc_order: usize) {
        self.state_q14[..lpc_order].fill(0);
    }

    /// Adds noise to a concealed frame, which already has some with a gain of `concealed_gain_q16`.
    pub(super) fn add(&mut self, concealed_gain_q16: i32, lpc_order: usize, out: &mut [i16]) {
        let gain_q16 = if concealed_gain_q16 >= 1 << 21 || self.gain_q16 > 1 << 23 {
            let square =
                smultt(self.gain_q16, self.gain_q16).wrapping_sub(smultt(concealed_gain_q16, concealed_gain_q16) << 5);
            sqrt_approx(square) << 16
        } else {
            let square =
                smulww(self.gain_q16, self.gain_q16).wrapping_sub(smulww(concealed_gain_q16, concealed_gain_q16) << 5);
            sqrt_approx(square) << 8
        };
        let gain_q10 = gain_q16 >> 6;

        let mut mask = EXCITATION_MASK;
        while mask > out.len() {
            mask >>= 1;
        }
        let mut signal_q14 = [0; MAX_LPC_ORDER + MAX_FRAME_LENGTH];
        let signal_q14 = &mut signal_q14[..MAX_LPC_ORDER + out.len()];
        signal_q14[..MAX_LPC_ORDER].copy_from_slice(&self.state_q14);
        for s in &mut signal_q14[MAX_LPC_ORDER..] {
            self.seed = rand(self.seed);
            *s = self.excitation_q14[(self.seed >> 24) as usize & mask];
        }

        let filter_q12 = nlsf::to_lpc(&self.nlsf_q15[..lpc_order]);
        lpc::synthesis_filter(signal_q14, &filter_q12[..lpc_order], |i, s| {
            out[i] = out[i].saturating_add(lpc::scale_q14(s, gain_q10));
        });
        self.state_q14.copy_from_slice(&signal_q14[out.len()..]);
    }
}
