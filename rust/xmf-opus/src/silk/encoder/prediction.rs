//! Search of the prediction filters of a frame.

use super::nlsf as encoder_nlsf;
use super::shaping::PITCH_WHITE_NOISE;
use super::signal::{
    apply_sine_window, autocorrelation, burg, energy, expand_bandwidth, prediction_residual, reflection_to_taps, round,
    schur, Slope,
};
use crate::silk::nlsf::{self, Nlsf};
use crate::silk::{MAX_FRAME_LENGTH, MAX_LPC_ORDER, MAX_SUBFRAMES};

const PITCH_BANDWIDTH_EXPANSION: f32 = 0.99;
/// 24 ms at 16 kHz.
const MAX_PITCH_WINDOW: usize = 384;
/// The subframes of a frame, each one after the past that prediction needs.
pub(super) const MAX_BLOCKS_LENGTH: usize = MAX_FRAME_LENGTH + MAX_SUBFRAMES * MAX_LPC_ORDER;

/// Computes the residual of a simple prediction filter, for pitch analysis. Gives the gain of the prediction.
///
/// The filter is optimized for the last `window` samples. `slope` is the length of the slopes of the window.
pub(super) fn pitch_residual(residual: &mut [f32], x: &[f32], order: usize, window: usize, slope: usize) -> f32 {
    let recent = &x[x.len() - window..];
    let mut windowed = [0.0; MAX_PITCH_WINDOW];
    let windowed = &mut windowed[..window];
    let fall = window - slope;
    apply_sine_window(&mut windowed[..slope], &recent[..slope], Slope::Rising);
    windowed[slope..fall].copy_from_slice(&recent[slope..fall]);
    apply_sine_window(&mut windowed[fall..], &recent[fall..], Slope::Falling);

    let mut correlation = [0.0; MAX_LPC_ORDER + 1];
    let correlation = &mut correlation[..=order];
    autocorrelation(correlation, windowed);
    correlation[0] += correlation[0] * PITCH_WHITE_NOISE + 1.0;
    let mut reflection = [0.0; MAX_LPC_ORDER];
    let reflection = &mut reflection[..order];
    let residual_energy = schur(reflection, correlation);
    let gain = correlation[0] / if residual_energy > 1.0 { residual_energy } else { 1.0 };

    let mut filter = [0.0; MAX_LPC_ORDER];
    let filter = &mut filter[..order];
    reflection_to_taps(filter, reflection);
    expand_bandwidth(filter, PITCH_BANDWIDTH_EXPANSION);
    prediction_residual(residual, x, filter);
    gain
}

/// The short-term prediction of a frame.
#[derive(Clone, Copy, Debug)]
pub(super) struct ShortTerm {
    /// The frequencies that describe the filter of the end of the frame, and how much the start of the frame has of
    /// them.
    pub(super) nlsf_q15: Nlsf,
    pub(super) interpolation_q2: i32,
}

fn nlsf_from_lpc(a: &[f32]) -> Nlsf {
    let mut a_q16 = [0; MAX_LPC_ORDER];
    let a_q16 = &mut a_q16[..a.len()];
    for (out, a) in a_q16.iter_mut().zip(a) {
        *out = round(a * 65536.0);
    }
    encoder_nlsf::from_lpc(a_q16)
}

fn to_f32(a_q12: &[i16; MAX_LPC_ORDER]) -> [f32; MAX_LPC_ORDER] {
    a_q12.map(|a| f32::from(a) * (1.0 / 4096.0))
}

/// Finds the prediction filter of a frame. With `previous_q15`, also tries to interpolate for the first half.
pub(super) fn find_short_term(
    blocks: &[f32],
    block_length: usize,
    order: usize,
    min_inverse_gain: f32,
    previous_q15: Option<&Nlsf>,
) -> ShortTerm {
    let mut filter = [0.0; MAX_LPC_ORDER];
    let filter = &mut filter[..order];
    let mut residual_energy = burg(filter, blocks, block_length, min_inverse_gain);
    let mut interpolation_q2 = 4;
    let mut second_q15 = [0; MAX_LPC_ORDER];
    if let Some(previous_q15) = previous_q15 {
        let (first_half, second_half) = blocks.split_at(MAX_SUBFRAMES / 2 * block_length);
        let mut second = [0.0; MAX_LPC_ORDER];
        let second = &mut second[..order];
        residual_energy -= burg(second, second_half, block_length, min_inverse_gain);
        second_q15 = nlsf_from_lpc(second);

        let mut last = f32::MAX;
        for k in (0..=3).rev() {
            let interpolated_q15 = nlsf::interpolate(previous_q15, &second_q15, k);
            let candidate = to_f32(&nlsf::to_lpc(&interpolated_q15[..order]));
            let mut residual = [0.0; MAX_BLOCKS_LENGTH / 2];
            let residual = &mut residual[..first_half.len()];
            prediction_residual(residual, first_half, &candidate[..order]);
            let (block0, block1) = residual.split_at(block_length);
            let interpolated_energy = (energy(&block0[order..]) + energy(&block1[order..])) as f32;
            if interpolated_energy < residual_energy {
                residual_energy = interpolated_energy;
                interpolation_q2 = k;
            } else if interpolated_energy > last {
                break;
            }
            last = interpolated_energy;
        }
    }
    ShortTerm {
        nlsf_q15: if interpolation_q2 == 4 {
            nlsf_from_lpc(filter)
        } else {
            second_q15
        },
        interpolation_q2,
    }
}

/// The energy of the residual of each subframe, with the final filters.
pub(super) fn residual_energies(
    blocks: &[f32],
    block_length: usize,
    order: usize,
    filters_q12: &[[i16; MAX_LPC_ORDER]; 2],
    gains: &[f32; MAX_SUBFRAMES],
) -> [f32; MAX_SUBFRAMES] {
    let mut energies = [0.0; MAX_SUBFRAMES];
    let halves = blocks.chunks_exact(2 * block_length).zip(filters_q12);
    for ((half, filter), (energies, gains)) in halves.zip(energies.chunks_exact_mut(2).zip(gains.chunks_exact(2))) {
        let mut residual = [0.0; MAX_BLOCKS_LENGTH / 2];
        let residual = &mut residual[..half.len()];
        prediction_residual(residual, half, &to_f32(filter)[..order]);
        for ((out, gain), residual) in energies.iter_mut().zip(gains).zip(residual.chunks_exact(block_length)) {
            *out = (f64::from(gain * gain) * energy(&residual[order..])) as f32;
        }
    }
    energies
}
