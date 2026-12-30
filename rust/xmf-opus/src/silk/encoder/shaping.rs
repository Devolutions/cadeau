//! Analysis of a frame for noise shaping: filters and gains that hide the noise behind the signal.

use super::signal::{
    apply_sine_window, autocorrelation, energy, expand_bandwidth, log2, power_of_2, reflection_to_taps, schur, sigmoid,
    warped_autocorrelation, Slope, MAX_SHAPING_ORDER,
};
use super::vad::Activity;
use crate::silk::{SignalType, MAX_SUBFRAMES};

/// 15 ms at 16 kHz.
const MAX_WINDOW: usize = 240;
const MAX_TAP: f32 = 3.999;
const BACKGROUND_SNR_DECREASE_DB: f32 = 2.0;
const HARMONIC_SNR_INCREASE_DB: f32 = 2.0;
const ENERGY_VARIATION_THRESHOLD: f32 = 0.6;
const WHITE_NOISE: f32 = 3e-5;
/// The part of white noise that pitch analysis adds.
pub(super) const PITCH_WHITE_NOISE: f32 = 1e-3;
const BANDWIDTH_EXPANSION: f32 = 0.94;
const MIN_GAIN_DB: f32 = 2.0;
const LOW_FREQUENCY_SHAPING: f32 = 4.0;
const LOW_QUALITY_DECREASE: f32 = 0.5;
const HARMONIC_SHAPING: f32 = 0.3;
const MORE_HARMONIC_SHAPING: f32 = 0.2;
const HIGH_PASS_NOISE: f32 = 0.25;
const HARMONIC_HIGH_PASS_NOISE: f32 = 0.35;
const SMOOTHING: f32 = 0.4;

/// What the analysis needs to know about the frame.
#[derive(Clone, Copy, Debug)]
pub(super) struct ShapingInput<'a> {
    pub(super) rate_khz: usize,
    pub(super) subframes: usize,
    pub(super) subframe_length: usize,
    /// Number of samples before the frame that the first window has.
    pub(super) look_ahead: usize,
    pub(super) order: usize,
    pub(super) warping_q16: i32,
    pub(super) snr_db_q7: i32,
    pub(super) constant_bitrate: bool,
    pub(super) activity: &'a Activity,
    pub(super) signal_type: SignalType,
    pub(super) lags: &'a [usize; MAX_SUBFRAMES],
    pub(super) pitch_correlation: f32,
    pub(super) prediction_gain: f32,
}

/// The result, before quantization.
#[derive(Clone, Debug, Default)]
pub(super) struct Shaping {
    pub(super) filters: [[f32; MAX_SHAPING_ORDER]; MAX_SUBFRAMES],
    pub(super) gains: [f32; MAX_SUBFRAMES],
    pub(super) low_frequency_ma: [f32; MAX_SUBFRAMES],
    pub(super) low_frequency_ar: [f32; MAX_SUBFRAMES],
    pub(super) tilt: [f32; MAX_SUBFRAMES],
    pub(super) harmonic_gain: [f32; MAX_SUBFRAMES],
    pub(super) high_offset: bool,
    pub(super) input_quality: f32,
    pub(super) coding_quality: f32,
}

/// Values that change slowly between subframes.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct ShapingState {
    harmonic_gain: f32,
    tilt: f32,
}

/// The gain of a filter with a warped frequency scale.
fn warped_gain(taps: &[f32], warping: f32) -> f32 {
    let warping = -warping;
    let mut terms = taps.iter().rev();
    let mut gain = terms.next().copied().unwrap_or(0.0);
    for tap in terms {
        gain = warping * gain + tap;
    }
    1.0 / (1.0 - warping * gain)
}

/// Changes the taps of a warped filter so that the first one is 1. Gives the gain of this change.
fn to_monic(taps: &mut [f32], warping: f32) -> f32 {
    for i in (1..taps.len()).rev() {
        taps[i - 1] -= warping * taps[i];
    }
    let gain = (1.0 - warping * warping) / (1.0 + warping * taps[0]);
    for tap in taps {
        *tap *= gain;
    }
    gain
}

/// The opposite of [`to_monic`].
fn from_monic(taps: &mut [f32], warping: f32, gain: f32) {
    for i in 1..taps.len() {
        taps[i - 1] += warping * taps[i];
    }
    let gain = 1.0 / gain;
    for tap in taps {
        *tap *= gain;
    }
}

/// Makes a filter usable by the quantizer. `warping` is 0 for a usual frequency scale.
fn limit_taps(taps: &mut [f32], warping: f32) {
    let warped = warping > 0.0;
    let mut gain = if warped { to_monic(taps, warping) } else { 1.0 };
    for iteration in 0..10u8 {
        let (mut largest, mut index) = (-1.0f32, 0);
        for (i, tap) in taps.iter().enumerate() {
            if tap.abs() > largest {
                largest = tap.abs();
                index = i;
            }
        }
        if largest <= MAX_TAP {
            return;
        }
        if warped {
            from_monic(taps, warping, gain);
        }
        let chirp = 0.99 - (0.8 + 0.1 * f32::from(iteration)) * (largest - MAX_TAP) / (largest * (index + 1) as f32);
        expand_bandwidth(taps, chirp);
        if warped {
            gain = to_monic(taps, warping);
        }
    }
}

/// Whether the residual has about the same energy all the time.
fn is_steady(input: &ShapingInput<'_>, residual: &[f32]) -> bool {
    let length = 2 * input.rate_khz;
    let segments = 5 * input.subframes / 2;
    let mut variation = 0.0;
    let mut previous = None;
    for segment in residual.chunks_exact(length).take(segments) {
        let log_energy = log2(length as f32 + energy(segment) as f32);
        if let Some(previous) = previous {
            variation += f32::abs(log_energy - previous);
        }
        previous = Some(log_energy);
    }
    variation <= ENERGY_VARIATION_THRESHOLD * (segments - 1) as f32
}

impl ShapingState {
    /// `x` starts before the frame, by the look-ahead. `residual` starts with the frame.
    pub(super) fn analyze(&mut self, input: &ShapingInput<'_>, residual: &[f32], x: &[f32]) -> Shaping {
        let voiced = input.signal_type == SignalType::Voiced;
        let quality_q15 = &input.activity.quality_q15;
        let speech_q8 = input.activity.speech_q8 as f32;
        let snr_db = input.snr_db_q7 as f32 * (1.0 / 128.0);
        let input_quality = 0.5 * (quality_q15[0] + quality_q15[1]) as f32 * (1.0 / 32768.0);
        let coding_quality = sigmoid(0.25 * (snr_db - 20.0));
        let mut shaping = Shaping {
            input_quality,
            coding_quality,
            high_offset: !voiced && is_steady(input, residual),
            ..Shaping::default()
        };

        let mut adjusted_snr_db = snr_db;
        if !input.constant_bitrate {
            let b = 1.0 - speech_q8 * (1.0 / 256.0);
            adjusted_snr_db -= BACKGROUND_SNR_DECREASE_DB * coding_quality * (0.5 + 0.5 * input_quality) * b * b;
        }
        if voiced {
            adjusted_snr_db += HARMONIC_SNR_INCREASE_DB * input.pitch_correlation;
        } else {
            adjusted_snr_db += (-0.4 * input.snr_db_q7 as f32 * (1.0 / 128.0) + 6.0) * (1.0 - input_quality);
        }

        Self::find_filters(&mut shaping, input, x);
        let factor = power_of_2(-0.16 * adjusted_snr_db) as f32;
        let offset = power_of_2(0.16 * MIN_GAIN_DB) as f32;
        for gain in &mut shaping.gains[..input.subframes] {
            *gain *= factor;
            *gain += offset;
        }

        self.shape_spectrum(&mut shaping, input);
        shaping
    }

    fn find_filters(shaping: &mut Shaping, input: &ShapingInput<'_>, x: &[f32]) {
        let strength = PITCH_WHITE_NOISE * input.prediction_gain;
        let chirp = BANDWIDTH_EXPANSION / (1.0 + strength * strength);
        let warping = if input.warping_q16 > 0 {
            input.warping_q16 as f32 / 65536.0 + 0.01 * shaping.coding_quality
        } else {
            0.0
        };
        let flat = 3 * input.rate_khz;
        let window_length = input.subframe_length + 2 * input.look_ahead;
        let slope = (window_length - flat) / 2;
        let mut windowed = [[0.0; MAX_WINDOW]; MAX_SUBFRAMES];
        for (k, windowed) in windowed.iter_mut().enumerate().take(input.subframes) {
            let x = &x[k * input.subframe_length..][..window_length];
            let windowed = &mut windowed[..window_length];
            apply_sine_window(&mut windowed[..slope], &x[..slope], Slope::Rising);
            windowed[slope..][..flat].copy_from_slice(&x[slope..][..flat]);
            let fall = slope + flat;
            apply_sine_window(&mut windowed[fall..], &x[fall..], Slope::Falling);
        }

        let windowed: [_; MAX_SUBFRAMES] = std::array::from_fn(|k| &windowed[k][..window_length]);
        let windowed = &windowed[..input.subframes];
        let mut correlations = [[0.0; MAX_SHAPING_ORDER + 1]; MAX_SUBFRAMES];
        if warping > 0.0 {
            warped_autocorrelation(&mut correlations, windowed, input.order, warping);
        } else {
            for (correlation, windowed) in correlations.iter_mut().zip(windowed) {
                autocorrelation(&mut correlation[..=input.order], windowed);
            }
        }

        for (k, correlation) in correlations.iter_mut().enumerate().take(input.subframes) {
            let correlation = &mut correlation[..=input.order];
            correlation[0] += correlation[0] * WHITE_NOISE + 1.0;
            let mut reflection = [0.0; MAX_SHAPING_ORDER];
            let reflection = &mut reflection[..input.order];
            let residual_energy = schur(reflection, correlation);
            let filter = &mut shaping.filters[k][..input.order];
            reflection_to_taps(filter, reflection);

            let gain = &mut shaping.gains[k];
            *gain = residual_energy.sqrt();
            if warping > 0.0 {
                *gain *= warped_gain(filter, warping);
            }
            expand_bandwidth(filter, chirp);
            limit_taps(filter, warping);
        }
    }

    fn shape_spectrum(&mut self, shaping: &mut Shaping, input: &ShapingInput<'_>) {
        let speech_q8 = input.activity.speech_q8 as f32;
        let rate_khz = input.rate_khz as f32;
        let low_quality = input.activity.quality_q15[0] as f32 * (1.0 / 32768.0);
        let mut strength = LOW_FREQUENCY_SHAPING * (1.0 + LOW_QUALITY_DECREASE * (low_quality - 1.0));
        strength *= speech_q8 * (1.0 / 256.0);
        let voiced = input.signal_type == SignalType::Voiced;
        for k in 0..input.subframes {
            let (b, low) = if voiced {
                let b = 0.2 / rate_khz + 3.0 / input.lags[k] as f32;
                (b, b * strength)
            } else {
                let b = 1.3 / rate_khz;
                (b, b * strength * 0.6)
            };
            shaping.low_frequency_ma[k] = -1.0 + b;
            shaping.low_frequency_ar[k] = 1.0 - b - low;
        }

        let (tilt, harmonic_gain) = if voiced {
            let tilt =
                -HIGH_PASS_NOISE - (1.0 - HIGH_PASS_NOISE) * HARMONIC_HIGH_PASS_NOISE * speech_q8 * (1.0 / 256.0);
            let mut gain = HARMONIC_SHAPING;
            gain += MORE_HARMONIC_SHAPING * (1.0 - (1.0 - shaping.coding_quality) * shaping.input_quality);
            gain *= input.pitch_correlation.sqrt();
            (tilt, gain)
        } else {
            (-HIGH_PASS_NOISE, 0.0)
        };
        for k in 0..input.subframes {
            self.harmonic_gain += SMOOTHING * (harmonic_gain - self.harmonic_gain);
            shaping.harmonic_gain[k] = self.harmonic_gain;
            self.tilt += SMOOTHING * (tilt - self.tilt);
            shaping.tilt[k] = self.tilt;
        }
    }
}
