//! Long-term prediction: the filters that predict a frame from the previous period.

use super::signal::{self, energy, inner_products};
use crate::silk::fixed::{fix, lin2log, log2lin, smlawb, smulbb};
use crate::silk::tables::{LtpCodebook, LTP_CODEBOOKS};
use crate::silk::{LTP_ORDER, MAX_SUBFRAMES};

/// The correlations of the signal around the previous period, and with the signal itself.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Correlations {
    matrix_q17: [[i32; LTP_ORDER]; LTP_ORDER],
    vector_q17: [i32; LTP_ORDER],
}

impl Correlations {
    /// `x` starts at `start`, and has 5 more samples after the subframe.
    pub(super) fn new(signal: &[f32], start: usize, lag: usize, length: usize) -> Self {
        const LAST: usize = LTP_ORDER - 1;
        let x = &signal[start..start + length + LTP_ORDER];
        let past = &signal[start - lag - LTP_ORDER / 2..][..length + LAST];
        // With the past delayed by 4 to 0 samples.
        let products = |x: &[f32]| {
            let mut products = [0.0; LTP_ORDER];
            inner_products(&mut products, x, past);
            products
        };
        let own = products(&past[LAST..][..length]);
        let with_x = products(&x[..length]);

        let mut matrix = [[0.0f32; LTP_ORDER]; LTP_ORDER];
        for delay in 0..LTP_ORDER {
            let mut sum = own[LAST - delay];
            matrix[delay][0] = sum as f32;
            matrix[0][delay] = sum as f32;
            for j in 1..LTP_ORDER - delay {
                // Move both signals by one sample.
                let added = past[LAST - j] * past[LAST - delay - j];
                let removed = past[LAST + length - j] * past[LAST + length - delay - j];
                sum += f64::from(added - removed);
                matrix[delay + j][j] = sum as f32;
                matrix[j][delay + j] = sum as f32;
            }
        }
        let vector: [f32; LTP_ORDER] = std::array::from_fn(|delay| with_x[LAST - delay] as f32);

        let energy = energy(x) as f32;
        let floor = 0.03 * 0.5 * (matrix[0][0] + matrix[LAST][LAST]) + 1.0;
        let scale = 1.0 / if energy > floor { energy } else { floor };
        let quantize = |value: f32| signal::round(value * scale * 131_072.0);
        Self {
            matrix_q17: matrix.map(|row| row.map(quantize)),
            vector_q17: vector.map(quantize),
        }
    }
}

/// The best filter of a codebook.
#[derive(Clone, Copy, Debug)]
struct Choice {
    index: i8,
    gain_q7: i32,
    residual_q15: i32,
    cost_q8: i32,
}

/// Finds the filter with the lowest cost. If there is none, `gain_q7` stays the same.
fn search(
    codebook: &LtpCodebook,
    correlations: &Correlations,
    length: usize,
    max_gain_q7: i32,
    gain_q7: i32,
) -> Choice {
    let mut best = Choice {
        index: 0,
        gain_q7,
        residual_q15: i32::MAX,
        cost_q8: i32::MAX,
    };
    let matrix_q17 = &correlations.matrix_q17;
    let vector_q24 = correlations.vector_q17.map(|x| (x << 7).wrapping_neg());
    let entries = codebook
        .vectors_q7
        .iter()
        .zip(codebook.gains_q7)
        .zip(codebook.gain_bits_q5);
    for (k, ((filter_q7, &gain_q7), &bits_q5)) in entries.enumerate() {
        let gain_q7 = i32::from(gain_q7);
        let filter_q7 = filter_q7.map(i32::from);
        let penalty = gain_q7.wrapping_sub(max_gain_q7).max(0) << 11;
        let mut residual_q15 = fix(1.001, 15);
        for i in 0..LTP_ORDER {
            let mut sum_q24 = vector_q24[i];
            for j in i + 1..LTP_ORDER {
                sum_q24 = sum_q24.wrapping_add(matrix_q17[i][j].wrapping_mul(filter_q7[j]));
            }
            let sum_q24 = (sum_q24 << 1).wrapping_add(matrix_q17[i][i].wrapping_mul(filter_q7[i]));
            residual_q15 = smlawb(residual_q15, sum_q24, filter_q7[i]);
        }
        if residual_q15 >= 0 {
            let residual_q15 = residual_q15.wrapping_add(penalty);
            let bits_q8 = smulbb(length as i32, lin2log(residual_q15) - (15 << 7));
            let cost_q8 = bits_q8.wrapping_add(i32::from(bits_q5) << 2);
            if cost_q8 <= best.cost_q8 {
                best = Choice {
                    index: k as i8,
                    gain_q7,
                    residual_q15,
                    cost_q8,
                };
            }
        }
    }
    best
}

/// The filters of a frame.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct LongTermFilters {
    pub(super) codebook: i8,
    pub(super) indices: [i8; MAX_SUBFRAMES],
    pub(super) taps_q14: [[i16; LTP_ORDER]; MAX_SUBFRAMES],
    /// By how much the prediction reduces the energy, in dB.
    pub(super) gain_db: f32,
}

/// Chooses the codebook and the filters. `sum_log_gain_q7` limits the total gain of several frames.
pub(super) fn quantize(
    correlations: &[Correlations],
    subframe_length: usize,
    sum_log_gain_q7: &mut i32,
) -> LongTermFilters {
    let gain_safety_q7 = fix(0.4, 7);
    let max_sum_q7 = fix(250.0 / 6.0, 7);
    let one_q7 = fix(7.0, 7);

    let mut filters = LongTermFilters::default();
    let mut min_cost = i32::MAX;
    let mut best_sum_q7 = 0;
    let mut last_residual_q15 = 0;
    let mut gain_q7 = 0;
    for (k, codebook) in LTP_CODEBOOKS.iter().enumerate() {
        let mut indices = [0; MAX_SUBFRAMES];
        let mut sum_q7 = *sum_log_gain_q7;
        let (mut residual_q15, mut cost) = (0i32, 0i32);
        for (correlations, index) in correlations.iter().zip(&mut indices) {
            let max_gain_q7 = log2lin(max_sum_q7 - sum_q7 + one_q7) - gain_safety_q7;
            let choice = search(codebook, correlations, subframe_length, max_gain_q7, gain_q7);
            *index = choice.index;
            gain_q7 = choice.gain_q7;
            residual_q15 = residual_q15.saturating_add(choice.residual_q15);
            cost = add_positive(cost, choice.cost_q8);
            sum_q7 = (sum_q7 + lin2log(gain_safety_q7 + gain_q7) - one_q7).max(0);
        }
        last_residual_q15 = residual_q15;
        if cost <= min_cost {
            min_cost = cost;
            filters.codebook = k as i8;
            filters.indices = indices;
            best_sum_q7 = sum_q7;
        }
    }
    let vectors_q7 = LTP_CODEBOOKS[filters.codebook as usize].vectors_q7;
    for (taps, &index) in filters.taps_q14.iter_mut().zip(&filters.indices[..correlations.len()]) {
        *taps = vectors_q7[index as usize].map(|tap| i16::from(tap) << 7);
    }
    let residual_q15 = last_residual_q15 >> if correlations.len() == 2 { 1 } else { 2 };
    *sum_log_gain_q7 = best_sum_q7;
    let gain_db_q7 = smulbb(-3, lin2log(residual_q15) - (15 << 7));
    filters.gain_db = gain_db_q7 as f32 * (1.0 / 128.0);
    filters
}

/// Adds two costs. The sum of two positive costs that is too large, or a negative sum, is the largest number.
fn add_positive(a: i32, b: i32) -> i32 {
    let sum = a.wrapping_add(b);
    if sum < 0 {
        i32::MAX
    } else {
        sum
    }
}

/// The input minus its long-term prediction, multiplied by the inverse of the gain.
///
/// `start` is the position of the first sample in `signal`.
pub(super) fn residual(
    out: &mut [f32],
    signal: &[f32],
    start: usize,
    lag: usize,
    taps_q14: &[i16; LTP_ORDER],
    inverse_gain: f32,
) {
    let taps = taps_q14.map(|tap| f32::from(tap) * (1.0 / 16384.0));
    let input = &signal[start..][..out.len()];
    let past = signal[start - lag - LTP_ORDER / 2..].windows(LTP_ORDER);
    for ((out, &x), past) in out.iter_mut().zip(input).zip(past) {
        let mut sum = x;
        for (tap, past) in taps.iter().zip(past.iter().rev()) {
            sum -= tap * past;
        }
        *out = sum * inverse_gain;
    }
}
