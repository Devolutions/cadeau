//! Conversion of prediction filters to line spectral frequencies, and their quantization.

use crate::silk::fixed::{div32_var_q, fix, lin2log, rshift_round, smlabb, smlawb, smlaww, smulbb};
use crate::silk::nlsf::{self, Nlsf, NlsfCodebook, NlsfIndices, MAX_AMPLITUDE, VECTORS};
use crate::silk::tables::LSF_COS_Q12;
use crate::silk::{lpc, SignalType, MAX_LPC_ORDER, MAX_SUBFRAMES};

/// The largest index of a residual, with the extension.
const MAX_EXTENDED_AMPLITUDE: i32 = 10;
/// The most vectors of the first stage that are tried.
const MAX_SURVIVORS: usize = 16;

type Polynomial = [i32; MAX_LPC_ORDER / 2 + 1];

/// The polynomials whose roots are the frequencies: P for the even ones, Q for the odd ones.
fn root_polynomials(a_q16: &[i32]) -> [Polynomial; 2] {
    let half = a_q16.len() / 2;
    let mut p = [0i32; MAX_LPC_ORDER / 2 + 1];
    let mut q = p;
    p[half] = 1 << 16;
    q[half] = 1 << 16;
    for k in 0..half {
        let (a, b) = (a_q16[half - k - 1], a_q16[half + k]);
        p[k] = a.wrapping_neg().wrapping_sub(b);
        q[k] = b.wrapping_sub(a);
    }
    // P has a root for z = 1, and Q for z = -1.
    for k in (1..=half).rev() {
        p[k - 1] = p[k - 1].wrapping_sub(p[k]);
        q[k - 1] = q[k - 1].wrapping_add(q[k]);
    }
    // From cos(n * f) to cos(f)^n.
    for p in [&mut p, &mut q] {
        for k in 2..=half {
            for n in (k + 1..=half).rev() {
                p[n - 2] = p[n - 2].wrapping_sub(p[n]);
            }
            p[k - 2] = p[k - 2].wrapping_sub(p[k] << 1);
        }
    }
    [p, q]
}

fn evaluate(polynomial: &[i32], x_q12: i32) -> i32 {
    let x_q16 = x_q12 << 4;
    let mut terms = polynomial.iter().rev();
    let first = terms.next().copied().unwrap_or(0);
    terms.fold(first, |y, &p| smlaww(p, y, x_q16))
}

/// Finds the frequencies of a prediction filter. If that is not possible, the filter is changed.
pub(super) fn from_lpc(a_q16: &mut [i32]) -> Nlsf {
    const BISECTIONS: u32 = 3;
    const MAX_ATTEMPTS: u32 = 16;

    let order = a_q16.len();
    let half = order / 2;
    let cosine = |k: usize| i32::from(LSF_COS_Q12[k]);
    for attempt in 1..=MAX_ATTEMPTS + 1 {
        let polynomials = root_polynomials(a_q16);
        let mut frequencies = [0; MAX_LPC_ORDER];
        let mut root = 0;
        let mut polynomial = &polynomials[0][..=half];
        let mut x_low = cosine(0);
        let mut y_low = evaluate(polynomial, x_low);
        if y_low < 0 {
            // The first root is at 0.
            polynomial = &polynomials[1][..=half];
            y_low = evaluate(polynomial, x_low);
            root = 1;
        }
        let mut k = 1;
        let mut threshold = 0;
        while k < LSF_COS_Q12.len() {
            let mut x_high = cosine(k);
            let mut y_high = evaluate(polynomial, x_high);
            if !(y_low <= 0 && y_high >= threshold || y_low >= 0 && y_high <= -threshold) {
                k += 1;
                x_low = x_high;
                y_low = y_high;
                threshold = 0;
                continue;
            }

            // A root in the interval. If it is at its end, do not find it again.
            threshold = i32::from(y_high == 0);
            let mut fraction = -256;
            for m in 0..BISECTIONS {
                let x = rshift_round(x_low + x_high, 1);
                let y = evaluate(polynomial, x);
                if y_low <= 0 && y >= 0 || y_low >= 0 && y <= 0 {
                    x_high = x;
                    y_high = y;
                } else {
                    x_low = x;
                    y_low = y;
                    fraction += 128 >> m;
                }
            }
            let difference = y_low.wrapping_sub(y_high);
            fraction += if y_low.wrapping_abs() < 65536 {
                let numerator = (y_low << (8 - BISECTIONS)).wrapping_add(difference >> 1);
                numerator.checked_div(difference).unwrap_or(0)
            } else {
                y_low.checked_div(difference >> (8 - BISECTIONS)).unwrap_or(0)
            };
            frequencies[root] = (((k as i32) << 8) + fraction).min(i32::from(i16::MAX)) as i16;
            root += 1;
            if root >= order {
                return frequencies;
            }
            // The roots of both polynomials alternate.
            polynomial = &polynomials[root & 1][..=half];
            x_low = cosine(k - 1);
            y_low = (1 - (root as i32 & 2)) << 12;
        }
        if attempt <= MAX_ATTEMPTS {
            lpc::expand_bandwidth32(a_q16, 65536 - (1 << attempt));
        }
    }

    // A flat spectrum.
    let step = ((1 << 15) / (order + 1)) as i16;
    let mut frequencies = [0; MAX_LPC_ORDER];
    for (k, out) in frequencies[..order].iter_mut().enumerate() {
        *out = step.wrapping_mul(k as i16 + 1);
    }
    frequencies
}

/// Weights that are larger for frequencies that are close to each other.
fn weights_q2(nlsf_q15: &[i16]) -> Nlsf {
    let inverse = |from: i32, to: i32| (1 << 17) / (to - from).max(1);
    let mut weights = [0; MAX_LPC_ORDER];
    let mut before = inverse(0, i32::from(nlsf_q15[0]));
    for (k, out) in weights[..nlsf_q15.len()].iter_mut().enumerate() {
        let next = nlsf_q15.get(k + 1).map_or(1 << 15, |&next| i32::from(next));
        let after = inverse(i32::from(nlsf_q15[k]), next);
        *out = (before + after).min(i32::from(i16::MAX)) as i16;
        before = after;
    }
    weights
}

/// Puts the smallest values at the start of `values`, sorted, and gives their positions.
fn sort_smallest<const N: usize>(values: &mut [i32], count: usize) -> [usize; N] {
    let mut positions = [0; N];
    for i in 0..values.len() {
        let value = values[i];
        if i >= count && value >= values[count - 1] {
            continue;
        }
        let mut j = i.min(count - 1);
        while j > 0 && value < values[j - 1] {
            values[j] = values[j - 1];
            positions[j] = positions[j - 1];
            j -= 1;
        }
        values[j] = value;
        positions[j] = i;
    }
    positions
}

/// The errors of all the vectors of the first stage.
fn first_stage_errors(codebook: &NlsfCodebook, nlsf_q15: &[i16]) -> [i32; VECTORS] {
    let mut errors_q24 = [0i32; VECTORS];
    for (index, error) in errors_q24.iter_mut().enumerate() {
        let (vector_q8, weights_q9) = codebook.first_stage(index);
        let mut prediction_q24 = 0;
        for m in (0..codebook.order).rev() {
            let difference_q15 = i32::from(nlsf_q15[m]) - (i32::from(vector_q8[m]) << 7);
            let weighted_q24 = smulbb(difference_q15, i32::from(weights_q9[m]));
            *error = error.wrapping_add((weighted_q24 - (prediction_q24 >> 1)).abs());
            prediction_q24 = weighted_q24;
        }
    }
    errors_q24
}

/// The value of an index of the second stage, and the one of the next index.
fn residual_values(index: i32, step_q16: i32) -> (i32, i32) {
    let adjust_q10 = fix(0.1, 10);
    let value = |index: i32| smulbb((index << 10) - index.signum() * adjust_q10, step_q16) >> 16;
    (value(index), value(index + 1))
}

/// Quantizes the residual of the first stage. It follows several paths, from the last frequency to the first one.
fn quantize_residual(
    codebook: &NlsfCodebook,
    vector: usize,
    residual_q10: &[i16],
    weights_q5: &[i16],
    mu_q20: i32,
) -> ([i8; MAX_LPC_ORDER], i32) {
    const STATES: usize = 4;
    const MAX: i32 = MAX_AMPLITUDE;

    let (tables, predictors_q8) = codebook.unpack(vector);
    let mut paths = [[0i8; MAX_LPC_ORDER]; STATES];
    let mut costs_q25 = [0i32; 2 * STATES];
    let mut outputs_q10 = [0i16; 2 * STATES];
    let mut states = 1;
    for i in (0..codebook.order).rev() {
        let rates_q5 = &codebook.ec_rates_q5[tables[i]..];
        let rate = |index: i32| i32::from(rates_q5[(index + MAX) as usize]);
        let input_q10 = i32::from(residual_q10[i]);
        for j in 0..states {
            let prediction_q10 = smulbb(i32::from(predictors_q8[i]), i32::from(outputs_q10[j])) >> 8;
            let rest_q10 = i32::from((input_q10 - prediction_q10) as i16);
            let index = smulbb(codebook.inv_quant_step_q6, rest_q10) >> 16;
            let index = index.clamp(-MAX_EXTENDED_AMPLITUDE, MAX_EXTENDED_AMPLITUDE - 1);
            paths[j][i] = index as i8;
            let (value0, value1) = residual_values(index, codebook.quant_step_q16);
            let output0 = (value0 + prediction_q10) as i16;
            let output1 = (value1 + prediction_q10) as i16;
            outputs_q10[j] = output0;
            outputs_q10[j + states] = output1;

            let (rate0_q5, rate1_q5) = if index + 1 > MAX {
                let rate0 = 280 - 43 * MAX + 43 * index;
                (rate0, rate0 + 43)
            } else if index + 1 == MAX {
                (rate(index), 280)
            } else if index < -MAX {
                let rate0 = 280 - 43 * MAX - 43 * index;
                (rate0, rate0 - 43)
            } else if index == -MAX {
                (280, rate(index + 1))
            } else {
                (rate(index), rate(index + 1))
            };
            let start_q25 = costs_q25[j];
            let cost = |output: i16, rate_q5: i32| {
                let difference = i32::from((input_q10 - i32::from(output)) as i16);
                let error = (difference * difference).wrapping_mul(i32::from(weights_q5[i]));
                smlabb(start_q25.wrapping_add(error), mu_q20, rate_q5)
            };
            costs_q25[j] = cost(output0, rate0_q5);
            costs_q25[j + states] = cost(output1, rate1_q5);
        }

        if states <= STATES / 2 {
            // Keep all the paths.
            for j in 0..states {
                paths[j + states][i] = paths[j][i] + 1;
            }
            states *= 2;
            for j in states..STATES {
                paths[j][i] = paths[j - states][i];
            }
            continue;
        }

        // Sort both ends of each path.
        let mut costs_min = [0; STATES];
        let mut costs_max = [0; STATES];
        let mut chosen = [0; STATES];
        for j in 0..STATES {
            if costs_q25[j] > costs_q25[j + STATES] {
                costs_q25.swap(j, j + STATES);
                outputs_q10.swap(j, j + STATES);
                chosen[j] = j + STATES;
            } else {
                chosen[j] = j;
            }
            costs_min[j] = costs_q25[j];
            costs_max[j] = costs_q25[j + STATES];
        }
        // Replace the worst of the best ends by the best of the worst ends, while that is better.
        loop {
            let (mut min_max, mut max_min) = (i32::MAX, 0);
            let (mut from, mut to) = (0, 0);
            for j in 0..STATES {
                if min_max > costs_max[j] {
                    min_max = costs_max[j];
                    from = j;
                }
                if max_min < costs_min[j] {
                    max_min = costs_min[j];
                    to = j;
                }
            }
            if min_max >= max_min {
                break;
            }
            chosen[to] = chosen[from] ^ STATES;
            costs_q25[to] = costs_q25[from + STATES];
            outputs_q10[to] = outputs_q10[from + STATES];
            costs_min[to] = 0;
            costs_max[from] = i32::MAX;
            paths[to] = paths[from];
        }
        for j in 0..STATES {
            paths[j][i] += i8::from(chosen[j] >= STATES);
        }
    }

    let (mut best, mut min_cost) = (0, i32::MAX);
    for (j, &cost) in costs_q25.iter().enumerate() {
        if min_cost > cost {
            min_cost = cost;
            best = j;
        }
    }
    let mut indices = paths[best % STATES];
    indices[0] += i8::from(best >= STATES);
    (indices, min_cost)
}

/// Quantizes frequencies, and replaces them by the result.
fn encode(
    codebook: &NlsfCodebook,
    nlsf_q15: &mut Nlsf,
    weights_q2: &Nlsf,
    mu_q20: i32,
    survivors: usize,
    signal_type: SignalType,
) -> NlsfIndices {
    let order = codebook.order;
    nlsf::stabilize(&mut nlsf_q15[..order], codebook.delta_min_q15);
    let mut errors_q24 = first_stage_errors(codebook, &nlsf_q15[..order]);
    let vectors: [usize; MAX_SURVIVORS] = sort_smallest(&mut errors_q24, survivors);
    let icdf = &codebook.cb1_icdf[(signal_type as usize >> 1) * VECTORS..][..VECTORS];

    let mut costs_q25 = [0; MAX_SURVIVORS];
    let mut residuals = [[0; MAX_LPC_ORDER]; MAX_SURVIVORS];
    for (s, &vector) in vectors[..survivors].iter().enumerate() {
        let (vector_q8, vector_weights_q9) = codebook.first_stage(vector);
        let mut residual_q10 = [0; MAX_LPC_ORDER];
        let mut weights_q5 = [0; MAX_LPC_ORDER];
        for i in 0..order {
            let weight_q9 = i32::from(vector_weights_q9[i]);
            let difference_q15 = i32::from(nlsf_q15[i]) - (i32::from(vector_q8[i]) << 7);
            residual_q10[i] = (smulbb(difference_q15, weight_q9) >> 14) as i16;
            weights_q5[i] = div32_var_q(i32::from(weights_q2[i]), weight_q9 * weight_q9, 21) as i16;
        }
        let (indices, cost_q25) = quantize_residual(codebook, vector, &residual_q10, &weights_q5, mu_q20);
        residuals[s] = indices;

        let above = if vector == 0 { 256 } else { i32::from(icdf[vector - 1]) };
        let probability_q8 = above - i32::from(icdf[vector]);
        let bits_q7 = (8 << 7) - lin2log(probability_q8);
        costs_q25[s] = smlabb(cost_q25, bits_q7, mu_q20 >> 2);
    }
    let [best] = sort_smallest(&mut costs_q25[..survivors], 1);

    let mut indices = [0; MAX_LPC_ORDER + 1];
    indices[0] = vectors[best] as i8;
    indices[1..=order].copy_from_slice(&residuals[best][..order]);
    *nlsf_q15 = codebook.decode(&indices);
    indices
}

/// How to quantize the frequencies of a frame.
#[derive(Clone, Copy, Debug)]
pub(super) struct NlsfQuantizer {
    pub(super) codebook: &'static NlsfCodebook,
    pub(super) survivors: usize,
    pub(super) subframes: usize,
    pub(super) speech_q8: i32,
    pub(super) signal_type: SignalType,
}

impl NlsfQuantizer {
    /// Quantizes the frequencies, replaces them by the result, and computes the filters of both halves of the frame.
    ///
    /// For an `interpolation_q2` below 4, the filter of the first half is between the previous frequencies and the new
    /// ones.
    pub(super) fn quantize(
        &self,
        nlsf_q15: &mut Nlsf,
        previous_q15: &Nlsf,
        interpolation_q2: i32,
    ) -> (NlsfIndices, [[i16; MAX_LPC_ORDER]; 2]) {
        let order = self.codebook.order;
        let mut mu_q20 = smlawb(fix(0.003, 20), fix(-0.001, 28), self.speech_q8);
        if self.subframes < MAX_SUBFRAMES {
            mu_q20 += mu_q20 >> 1;
        }
        let interpolated = interpolation_q2 < 4;
        let mut weights = weights_q2(&nlsf_q15[..order]);
        if interpolated {
            let first = nlsf::interpolate(previous_q15, nlsf_q15, interpolation_q2);
            let first_weights = weights_q2(&first[..order]);
            let square_q15 = (interpolation_q2 * interpolation_q2) << 11;
            for (weight, first) in weights[..order].iter_mut().zip(first_weights) {
                *weight = (*weight >> 1) + (smulbb(i32::from(first), square_q15) >> 16) as i16;
            }
        }
        let indices = encode(
            self.codebook,
            nlsf_q15,
            &weights,
            mu_q20,
            self.survivors,
            self.signal_type,
        );
        let second = nlsf::to_lpc(&nlsf_q15[..order]);
        let first = if interpolated {
            nlsf::to_lpc(&nlsf::interpolate(previous_q15, nlsf_q15, interpolation_q2)[..order])
        } else {
            second
        };
        (indices, [first, second])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conversion_to_frequencies_is_reversible() {
        let nlsf_q15 = [2000, 3500, 6000, 9000, 11000, 15000, 18000, 21000, 26000, 30000];
        let a_q12 = nlsf::to_lpc(&nlsf_q15);
        let mut a_q16 = [0; 10];
        for (out, a) in a_q16.iter_mut().zip(a_q12) {
            *out = i32::from(a) << 4;
        }
        let result = from_lpc(&mut a_q16);
        for (&expected, &result) in nlsf_q15.iter().zip(&result) {
            assert!((expected - result).abs() < 40, "{expected} {result}");
        }
    }

    #[test]
    fn sorting() {
        let mut values = [5, 3, 9, 1, 3, 7];
        assert_eq!(sort_smallest::<3>(&mut values, 3), [3, 1, 4]);
        assert_eq!(values[..3], [1, 3, 3]);
    }
}
