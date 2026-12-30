//! Normalized line spectral frequencies, the form in which prediction filters are sent.

use super::fixed::{fix, limit, rshift_round, rshift_round64, smlawb, smulbb};
use super::lpc;
use super::tables::LSF_COS_Q12;
use super::MAX_LPC_ORDER;

/// The largest index of a residual without the extension.
pub(super) const MAX_AMPLITUDE: i32 = 4;
/// Number of symbols of a residual.
pub(super) const SYMBOLS: usize = 2 * MAX_AMPLITUDE as usize + 1;
/// Number of vectors of the first stage.
pub(super) const VECTORS: usize = 32;

/// Indices of both stages. Only the first `order + 1` are used.
pub(super) type NlsfIndices = [i8; MAX_LPC_ORDER + 1];
pub(super) type Nlsf = [i16; MAX_LPC_ORDER];

/// A codebook of two stages.
#[derive(Debug)]
pub(super) struct NlsfCodebook {
    pub(super) order: usize,
    pub(super) quant_step_q16: i32,
    pub(super) inv_quant_step_q6: i32,
    pub(super) cb1_nlsf_q8: &'static [u8],
    pub(super) cb1_weight_q9: &'static [i16],
    pub(super) cb1_icdf: &'static [u8],
    pub(super) pred_q8: &'static [u8],
    pub(super) ec_select: &'static [u8],
    pub(super) ec_icdf: &'static [u8],
    pub(super) ec_rates_q5: &'static [u8],
    pub(super) delta_min_q15: &'static [i16],
}

impl NlsfCodebook {
    /// Gives the position of the entropy table and the predictor of each residual, for a vector of the first stage.
    pub(super) fn unpack(&self, index: usize) -> ([usize; MAX_LPC_ORDER], [u8; MAX_LPC_ORDER]) {
        let mut tables = [0; MAX_LPC_ORDER];
        let mut predictors_q8 = [0; MAX_LPC_ORDER];
        let select = &self.ec_select[index * self.order / 2..][..self.order / 2];
        for (i, &entry) in select.iter().enumerate() {
            for (j, entry) in [(2 * i, entry), (2 * i + 1, entry >> 4)] {
                tables[j] = usize::from(entry >> 1 & 7) * SYMBOLS;
                predictors_q8[j] = self.pred_q8[j + usize::from(entry & 1) * (self.order - 1)];
            }
        }
        (tables, predictors_q8)
    }

    /// The vector of the first stage, and its weights.
    pub(super) fn first_stage(&self, index: usize) -> (&'static [u8], &'static [i16]) {
        let start = index * self.order;
        (
            &self.cb1_nlsf_q8[start..start + self.order],
            &self.cb1_weight_q9[start..start + self.order],
        )
    }

    pub(super) fn decode(&self, indices: &NlsfIndices) -> Nlsf {
        let index = indices[0] as usize;
        let (_, predictors_q8) = self.unpack(index);
        let (vector_q8, weights_q9) = self.first_stage(index);
        let adjust_q10 = fix(0.1, 10);
        let mut nlsf_q15 = [0; MAX_LPC_ORDER];
        let mut out_q10 = 0;
        for i in (0..self.order).rev() {
            let prediction_q10 = smulbb(out_q10, i32::from(predictors_q8[i])) >> 8;
            let residual_q10 = i32::from(indices[i + 1]) << 10;
            out_q10 = smlawb(
                prediction_q10,
                residual_q10 - residual_q10.signum() * adjust_q10,
                self.quant_step_q16,
            );
            let offset = (i32::from(out_q10 as i16) << 14) / i32::from(weights_q9[i]);
            nlsf_q15[i] = (offset + (i32::from(vector_q8[i]) << 7)).clamp(0, 32767) as i16;
        }
        stabilize(&mut nlsf_q15[..self.order], self.delta_min_q15);
        nlsf_q15
    }
}

/// Keeps a minimum distance between the frequencies. `delta_min_q15` has one more value than `nlsf_q15`.
pub(super) fn stabilize(nlsf_q15: &mut [i16], delta_min_q15: &[i16]) {
    let count = nlsf_q15.len();
    let delta = |i: usize| i32::from(delta_min_q15[i]);
    for _ in 0..20 {
        let mut worst = 0;
        let mut min_difference = i32::from(nlsf_q15[0]) - delta(0);
        for i in 1..=count {
            let next = if i < count { i32::from(nlsf_q15[i]) } else { 1 << 15 };
            let difference = next - (i32::from(nlsf_q15[i - 1]) + delta(i));
            if difference < min_difference {
                min_difference = difference;
                worst = i;
            }
        }
        if min_difference >= 0 {
            return;
        }
        if worst == 0 {
            nlsf_q15[0] = delta_min_q15[0];
        } else if worst == count {
            nlsf_q15[count - 1] = ((1 << 15) - delta(count)) as i16;
        } else {
            let half = delta(worst) >> 1;
            let min_center = (0..worst).map(delta).sum::<i32>() + half;
            let max_center = (1 << 15) - (worst + 1..=count).map(delta).sum::<i32>() - half;
            let center = rshift_round(i32::from(nlsf_q15[worst - 1]) + i32::from(nlsf_q15[worst]), 1);
            let center = limit(center, min_center, max_center);
            nlsf_q15[worst - 1] = (center - half) as i16;
            nlsf_q15[worst] = nlsf_q15[worst - 1].wrapping_add(delta_min_q15[worst]);
        }
    }

    // It does not converge, which is rare. Use a simpler method.
    nlsf_q15.sort_unstable();
    nlsf_q15[0] = nlsf_q15[0].max(delta_min_q15[0]);
    for i in 1..count {
        nlsf_q15[i] = nlsf_q15[i].max(nlsf_q15[i - 1].saturating_add(delta_min_q15[i]));
    }
    nlsf_q15[count - 1] = i32::from(nlsf_q15[count - 1]).min((1 << 15) - delta(count)) as i16;
    for i in (0..count - 1).rev() {
        nlsf_q15[i] = i32::from(nlsf_q15[i]).min(i32::from(nlsf_q15[i + 1]) - delta(i + 1)) as i16;
    }
}

/// `(1 - q) * from + q * to`, for `q` in quarters.
pub(super) fn interpolate(from: &[i16], to: &[i16], q2: i32) -> Nlsf {
    let mut out = [0; MAX_LPC_ORDER];
    for ((out, &from), &to) in out.iter_mut().zip(from).zip(to) {
        *out = (i32::from(from) + (smulbb(i32::from(to) - i32::from(from), q2) >> 2)) as i16;
    }
    out
}

/// Computes a polynomial from the cosines of its roots. Every other value of `cosines` is used.
fn polynomial(cosines_q16: &[i32], half_order: usize) -> [i32; MAX_LPC_ORDER / 2 + 1] {
    let multiply = |a: i32, b: i32| rshift_round64(i64::from(a) * i64::from(b), 16) as i32;
    let mut out = [0i32; MAX_LPC_ORDER / 2 + 1];
    out[0] = 1 << 16;
    out[1] = -cosines_q16[0];
    for k in 1..half_order {
        let cosine = cosines_q16[2 * k];
        out[k + 1] = (out[k - 1] << 1).wrapping_sub(multiply(cosine, out[k]));
        for n in (2..=k).rev() {
            out[n] = out[n].wrapping_add(out[n - 2].wrapping_sub(multiply(cosine, out[n - 1])));
        }
        out[1] = out[1].wrapping_sub(cosine);
    }
    out
}

/// Computes a stable prediction filter.
pub(super) fn to_lpc(nlsf_q15: &[i16]) -> [i16; MAX_LPC_ORDER] {
    // The order of the roots that gives the best precision.
    const ORDERING_16: [u8; 16] = [0, 15, 8, 7, 4, 11, 12, 3, 2, 13, 10, 5, 6, 9, 14, 1];
    const ORDERING_10: [u8; 10] = [0, 9, 6, 3, 4, 5, 8, 1, 2, 7];

    let order = nlsf_q15.len();
    let ordering: &[u8] = if order == 16 { &ORDERING_16 } else { &ORDERING_10 };
    let mut cosines_q16 = [0; MAX_LPC_ORDER];
    for (&nlsf, &position) in nlsf_q15.iter().zip(ordering) {
        let nlsf = i32::from(nlsf);
        let index = (nlsf >> 8) as usize;
        let cosine = i32::from(LSF_COS_Q12[index]);
        let delta = i32::from(LSF_COS_Q12[index + 1]) - cosine;
        cosines_q16[usize::from(position)] = rshift_round((cosine << 8) + delta * (nlsf & 0xFF), 4);
    }

    let half = order / 2;
    let p = polynomial(&cosines_q16, half);
    let q = polynomial(&cosines_q16[1..], half);
    let mut a_q17 = [0; MAX_LPC_ORDER];
    let a_q17 = &mut a_q17[..order];
    for k in 0..half {
        let p_sum = p[k + 1].wrapping_add(p[k]);
        let q_difference = q[k + 1].wrapping_sub(q[k]);
        a_q17[k] = q_difference.wrapping_neg().wrapping_sub(p_sum);
        a_q17[order - k - 1] = q_difference.wrapping_sub(p_sum);
    }

    let mut a_q12 = [0; MAX_LPC_ORDER];
    lpc::fit(&mut a_q12[..order], a_q17, 12, 17);
    for i in 0..16 {
        if lpc::inverse_prediction_gain_q30(&a_q12[..order]) != 0 {
            break;
        }
        lpc::expand_bandwidth32(a_q17, 65536 - (2 << i));
        for (out, &a) in a_q12.iter_mut().zip(&*a_q17) {
            *out = rshift_round(a, 5) as i16;
        }
    }
    a_q12
}
