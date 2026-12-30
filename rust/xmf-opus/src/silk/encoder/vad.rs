//! Detection of speech.

use crate::silk::fixed::{lin2log, rshift_round, sat16, smlabb, smlawb, smulwb, smulww, sqrt_approx};
use crate::silk::MAX_FRAME_LENGTH;

/// Frequency bands, the lowest one first. Each of the last ones is twice as wide as the one before it.
const BANDS: usize = 4;
const PARTS: usize = 4;
const NOISE_BIAS: i32 = 50;
const NOISE_SMOOTHING_Q16: i32 = 1024;
const SNR_FACTOR_Q16: i32 = 45000;
const NEGATIVE_OFFSET_Q5: i32 = 128;
const SNR_SMOOTHING_Q18: i32 = 4096;
const TILT_WEIGHTS: [i32; BANDS] = [30000, 6000, -12000, -12000];

/// What the detector knows about a frame.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Activity {
    /// How likely speech is.
    pub(super) speech_q8: i32,
    pub(super) quality_q15: [i32; BANDS],
    /// Positive if the low frequencies have more energy than the high ones.
    pub(super) tilt_q15: i32,
}

#[derive(Clone, Debug)]
pub(super) struct ActivityDetector {
    filters: [[i32; 2]; 3],
    high_pass: i16,
    /// The energy of the last part of the previous frame.
    last_energy: [i32; BANDS],
    snr_q8: [i32; BANDS],
    noise: [i32; BANDS],
    inverse_noise: [i32; BANDS],
    frames: i32,
}

impl Default for ActivityDetector {
    fn default() -> Self {
        let noise = [0, 1, 2, 3].map(|band| 100 * noise_bias(band));
        Self {
            filters: [[0; 2]; 3],
            high_pass: 0,
            last_energy: [0; BANDS],
            snr_q8: [100 * 256; BANDS],
            noise,
            inverse_noise: noise.map(|n| i32::MAX / n),
            frames: 15,
        }
    }
}

fn noise_bias(band: usize) -> i32 {
    NOISE_BIAS / (band as i32 + 1)
}

/// Approximate sigmoid function.
fn sigmoid_q15(value_q5: i32) -> i32 {
    const SLOPES_Q10: [i32; 6] = [237, 153, 73, 30, 12, 7];
    const POSITIVE_Q15: [i32; 6] = [16384, 23955, 28861, 31213, 32178, 32548];
    const NEGATIVE_Q15: [i32; 6] = [16384, 8812, 3906, 1554, 589, 219];

    let abs = value_q5.wrapping_abs();
    let index = (abs >> 5) as usize;
    match (SLOPES_Q10.get(index), value_q5 < 0) {
        (Some(slope), true) => NEGATIVE_Q15[index] - slope * (abs & 0x1F),
        (Some(slope), false) => POSITIVE_Q15[index] + slope * (abs & 0x1F),
        (None, true) => 0,
        (None, false) => 32767,
    }
}

/// Splits a signal in two bands of half its length. The low one replaces the start of the signal.
fn split_bands(state: &mut [i32; 2], signal: &mut [i16], high: &mut [i16]) {
    const A0: i32 = 5394 << 1;
    const A1: i32 = -24290;
    for (k, high) in high.iter_mut().enumerate() {
        let x = i32::from(signal[2 * k]) << 10;
        let y = x.wrapping_sub(state[0]);
        let y = smlawb(y, y, A1);
        let first = state[0].wrapping_add(y);
        state[0] = x.wrapping_add(y);

        let x = i32::from(signal[2 * k + 1]) << 10;
        let y = smulwb(x.wrapping_sub(state[1]), A0);
        let second = state[1].wrapping_add(y);
        state[1] = x.wrapping_add(y);

        signal[k] = sat16(rshift_round(second.wrapping_add(first), 11));
        *high = sat16(rshift_round(second.wrapping_sub(first), 11));
    }
}

impl ActivityDetector {
    pub(super) fn analyze(&mut self, input: &[i16], rate_khz: usize) -> Activity {
        let length = input.len();
        let mut low = [0; MAX_FRAME_LENGTH];
        low[..length].copy_from_slice(input);
        let mut high1 = [0; MAX_FRAME_LENGTH / 2];
        let mut high2 = [0; MAX_FRAME_LENGTH / 4];
        let mut high3 = [0; MAX_FRAME_LENGTH / 8];
        let high1 = &mut high1[..length / 2];
        let high2 = &mut high2[..length / 4];
        let high3 = &mut high3[..length / 8];
        split_bands(&mut self.filters[0], &mut low[..length], high1);
        split_bands(&mut self.filters[1], &mut low[..length / 2], high2);
        split_bands(&mut self.filters[2], &mut low[..length / 4], high3);

        // High-pass filter for the lowest band.
        let low = &mut low[..length / 8];
        let mut previous = std::mem::replace(&mut self.high_pass, low[length / 8 - 1] >> 1);
        for x in low.iter_mut() {
            let half = *x >> 1;
            *x = half.wrapping_sub(previous);
            previous = half;
        }

        let mut energy = [0; BANDS];
        for (b, band) in [&*low, &*high3, &*high2, &*high1].into_iter().enumerate() {
            energy[b] = self.last_energy[b];
            let mut part_energy = 0;
            // With 10 ms at 12 kHz, some samples are left.
            for (s, part) in band.chunks_exact(band.len() / PARTS).take(PARTS).enumerate() {
                part_energy = 0;
                for &x in part {
                    let x = i32::from(x) >> 3;
                    part_energy = smlabb(part_energy, x, x);
                }
                let shift = u32::from(s == PARTS - 1);
                energy[b] = energy[b].saturating_add(part_energy >> shift);
            }
            self.last_energy[b] = part_energy;
        }

        self.update_noise(&energy);

        let mut ratio_q8 = [256; BANDS];
        let mut sum_of_squares = 0;
        let mut tilt = 0;
        for b in 0..BANDS {
            let speech = energy[b] - self.noise[b];
            if speech > 0 {
                ratio_q8[b] = if energy[b] >> 23 == 0 {
                    (energy[b] << 8) / (self.noise[b] + 1)
                } else {
                    energy[b] / ((self.noise[b] >> 8) + 1)
                };
                let mut snr_q7 = lin2log(ratio_q8[b]) - 8 * 128;
                sum_of_squares = smlabb(sum_of_squares, snr_q7, snr_q7);
                if speech < 1 << 20 {
                    snr_q7 = smulwb(sqrt_approx(speech) << 6, snr_q7);
                }
                tilt = smlawb(tilt, TILT_WEIGHTS[b], snr_q7);
            }
        }
        let snr_db_q7 = i32::from((3 * sqrt_approx(sum_of_squares / BANDS as i32)) as i16);
        let mut speech_q15 = sigmoid_q15(smulwb(SNR_FACTOR_Q16, snr_db_q7) - NEGATIVE_OFFSET_Q5);
        let tilt_q15 = (sigmoid_q15(tilt) - 16384) << 1;

        let mut speech = 0i32;
        for b in 0..BANDS {
            speech = speech.wrapping_add((b as i32 + 1).wrapping_mul((energy[b] - self.noise[b]) >> 4));
        }
        if length == 20 * rate_khz {
            speech >>= 1;
        }
        if speech <= 0 {
            speech_q15 >>= 1;
        } else if speech < 16384 {
            speech_q15 = smulwb(32768 + sqrt_approx(speech << 16), speech_q15);
        }

        let mut smoothing_q16 = smulwb(SNR_SMOOTHING_Q18, smulwb(speech_q15, speech_q15));
        if length == 10 * rate_khz {
            smoothing_q16 >>= 1;
        }
        let mut quality_q15 = [0; BANDS];
        for b in 0..BANDS {
            self.snr_q8[b] = smlawb(self.snr_q8[b], ratio_q8[b].wrapping_sub(self.snr_q8[b]), smoothing_q16);
            let snr_q7 = 3 * (lin2log(self.snr_q8[b]) - 8 * 128);
            quality_q15[b] = sigmoid_q15((snr_q7 - 16 * 128) >> 4);
        }
        Activity {
            speech_q8: (speech_q15 >> 7).min(255),
            quality_q15,
            tilt_q15,
        }
    }

    fn update_noise(&mut self, energy: &[i32; BANDS]) {
        // The noise changes faster at the start.
        let min_coefficient = if self.frames < 1000 {
            let coefficient = i32::from(i16::MAX) / ((self.frames >> 4) + 1);
            self.frames += 1;
            coefficient
        } else {
            0
        };
        for k in 0..BANDS {
            let noise = self.noise[k];
            let energy = energy[k].saturating_add(noise_bias(k));
            let inverse = i32::MAX / energy;
            let coefficient = if energy > noise << 3 {
                NOISE_SMOOTHING_Q16 >> 3
            } else if energy < noise {
                NOISE_SMOOTHING_Q16
            } else {
                smulwb(smulww(inverse, noise), NOISE_SMOOTHING_Q16 << 1)
            };
            let coefficient = coefficient.max(min_coefficient);
            self.inverse_noise[k] = smlawb(self.inverse_noise[k], inverse - self.inverse_noise[k], coefficient);
            self.noise[k] = (i32::MAX / self.inverse_noise[k].max(1)).min(0x00FF_FFFF);
        }
    }
}

const _: () = assert!(BANDS == 4);
