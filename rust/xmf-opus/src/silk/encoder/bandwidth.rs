//! Changes of the internal sampling rate, without a sudden change of the bandwidth.

use super::EncoderControl;
use crate::silk::fixed::{rshift_round, sat16, smlawb, smulwb};
use crate::silk::tables::{TRANSITION_LP_A_Q28, TRANSITION_LP_B_Q28};

/// Number of frames of a transition.
const TRANSITION_FRAMES: i32 = 5120 / 20;
const FILTERS: usize = 5;

/// A low-pass filter with a cutoff that moves before or after a change of the sampling rate.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct LowPass {
    state: [i32; 2],
    /// Goes from 0 (the lowest cutoff) to [`TRANSITION_FRAMES`].
    transition_frame: i32,
    /// What each frame adds to `transition_frame`, or 0 if the filter is off.
    step: i32,
    /// The sampling rate before the encoder was reset.
    pub(super) saved_rate_khz: usize,
}

impl LowPass {
    pub(super) fn is_off(&self) -> bool {
        self.step == 0
    }

    pub(super) fn forget_signal(&mut self) {
        self.state = [0; 2];
    }

    /// Chooses the internal rate for the next packet, in kHz.
    pub(super) fn choose_rate(&mut self, rate_khz: usize, allow_switch: bool, control: &mut EncoderControl) -> usize {
        let original_khz = if rate_khz == 0 { self.saved_rate_khz } else { rate_khz };
        let original = original_khz as i32 * 1000;
        if original == 0 {
            return control.desired_internal_rate.min(control.api_rate) as usize / 1000;
        }
        if original > control.api_rate || original > control.max_internal_rate || original < control.min_internal_rate {
            let rate = control.api_rate.min(control.max_internal_rate);
            return rate.max(control.min_internal_rate) as usize / 1000;
        }

        if self.transition_frame >= TRANSITION_FRAMES {
            self.step = 0;
        }
        if !allow_switch && !control.opus_can_switch {
            return original_khz;
        }
        if original > control.desired_internal_rate {
            if self.step == 0 {
                self.transition_frame = TRANSITION_FRAMES;
                self.forget_signal();
            }
            if control.opus_can_switch {
                self.step = 0;
                return if original_khz == 16 { 12 } else { 8 };
            }
            if self.transition_frame <= 0 {
                control.ask_for_switch();
            } else {
                self.step = -2;
            }
        } else if original < control.desired_internal_rate {
            if control.opus_can_switch {
                self.transition_frame = 0;
                self.forget_signal();
                self.step = 1;
                return if original_khz == 8 { 12 } else { 16 };
            }
            if self.step == 0 {
                control.ask_for_switch();
            } else {
                self.step = 1;
            }
        } else if self.step < 0 {
            self.step = 1;
        }
        original_khz
    }

    /// Filters a frame, unless the filter is off.
    pub(super) fn process(&mut self, frame: &mut [i16]) {
        if self.is_off() {
            return;
        }
        let frames_per_filter = TRANSITION_FRAMES / (FILTERS as i32 - 1);
        let position_q16 = ((TRANSITION_FRAMES - self.transition_frame) << 16) / frames_per_filter;
        let index = (position_q16 >> 16) as usize;
        let fraction_q16 = position_q16 & 0xFFFF;
        let b_q28 = interpolate(&TRANSITION_LP_B_Q28, index, fraction_q16);
        let a_q28 = interpolate(&TRANSITION_LP_A_Q28, index, fraction_q16);
        self.transition_frame = (self.transition_frame + self.step).clamp(0, TRANSITION_FRAMES);
        filter(&mut self.state, frame, b_q28, a_q28);
    }
}

fn interpolate<const N: usize>(filters: &[[i32; N]; FILTERS], index: usize, fraction_q16: i32) -> [i32; N] {
    let Some(next) = filters.get(index + 1) else {
        return filters[FILTERS - 1];
    };
    let mut out = filters[index];
    for (out, &next) in out.iter_mut().zip(next) {
        let difference = next - *out;
        *out = if fraction_q16 < 32768 {
            smlawb(*out, difference, fraction_q16)
        } else {
            smlawb(next, difference, fraction_q16 - (1 << 16))
        };
    }
    out
}

/// Second order filter.
fn filter(state: &mut [i32; 2], signal: &mut [i16], b_q28: [i32; 3], a_q28: [i32; 2]) {
    let [(a0_low, a0_high), (a1_low, a1_high)] = a_q28.map(|a| (-a & 0x3FFF, -a >> 14));
    for x in signal {
        let input = i32::from(*x);
        let out_q14 = smlawb(state[0], b_q28[0], input) << 2;

        state[0] = state[1].wrapping_add(rshift_round(smulwb(out_q14, a0_low), 14));
        state[0] = smlawb(state[0], out_q14, a0_high);
        state[0] = smlawb(state[0], b_q28[1], input);

        state[1] = rshift_round(smulwb(out_q14, a1_low), 14);
        state[1] = smlawb(state[1], out_q14, a1_high);
        state[1] = smlawb(state[1], b_q28[2], input);

        *x = sat16(out_q14.wrapping_add((1 << 14) - 1) >> 14);
    }
}
