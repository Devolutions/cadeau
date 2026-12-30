//! Search of the pitch lags of a frame, first at 4 kHz, then at 8 kHz, then at the internal rate.

use super::signal::{self, cross_correlation, energy, inner_product};
use crate::silk::fixed::rshift_round;
use crate::silk::pitch::{self, MAX_LAG_MS, MIN_LAG_MS};
use crate::silk::resampler::{half_rate, two_thirds_rate};
use crate::silk::tables::{CB_LAGS_STAGE3, LAG_RANGE_STAGE3, LAG_RANGE_STAGE3_10_MS, NB_SEARCHES_STAGE3};
use crate::silk::{LTP_MEMORY_MS, MAX_SUBFRAMES};

const SUBFRAME_MS: usize = 5;
const MAX_LENGTH_MS: usize = LTP_MEMORY_MS + MAX_SUBFRAMES * SUBFRAME_MS;
const MIN_LAG_8_KHZ: usize = MIN_LAG_MS as usize * 8;
const MAX_LAG_8_KHZ: usize = MAX_LAG_MS as usize * 8 - 1;
const MIN_LAG_4_KHZ: usize = MIN_LAG_MS as usize * 4;
const MAX_LAG_4_KHZ: usize = MAX_LAG_MS as usize * 4;
/// Number of contours at 8 kHz that are tried when the best ones will be tried again at the internal rate.
const FEW_CONTOURS: usize = 3;
const MAX_CONTOURS: usize = 34;
const MAX_PEAKS: usize = 8;
/// Number of lags that are tried at the internal rate.
const FINE_LAGS: usize = 5;
const MAX_FINE_LAGS: usize = 22;
const SHORT_LAG_BIAS: f32 = 0.2;
const PREVIOUS_LAG_BIAS: f32 = 0.2;
const FLAT_CONTOUR_BIAS: f32 = 0.05;

/// The pitch of a voiced frame.
#[derive(Clone, Copy, Debug)]
pub(super) struct Pitch {
    pub(super) lag_index: i16,
    pub(super) contour: i8,
    pub(super) correlation: f32,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct PitchSearch {
    pub(super) rate_khz: usize,
    pub(super) subframes: usize,
    /// From 0 to 2.
    pub(super) complexity: usize,
    /// Lags with a correlation below this part of the best one are not tried again.
    pub(super) peak_threshold: f32,
    /// The lowest correlation of a voiced frame.
    pub(super) voiced_threshold: f32,
    /// The lag and the correlation of the previous frame, if it was voiced. Otherwise the lag is 0.
    pub(super) previous_lag: usize,
    pub(super) previous_correlation: f32,
}

/// Puts the largest values at the start, sorted, and gives their positions.
fn sort_largest(values: &mut [f32], count: usize) -> [usize; MAX_PEAKS] {
    let mut positions = [0; MAX_PEAKS];
    for i in 0..values.len() {
        let value = values[i];
        if i >= count && value <= values[count - 1] {
            continue;
        }
        let mut j = i.min(count - 1);
        while j > 0 && value > values[j - 1] {
            values[j] = values[j - 1];
            positions[j] = positions[j - 1];
            j -= 1;
        }
        values[j] = value;
        positions[j] = i;
    }
    positions
}

impl PitchSearch {
    /// Gives `None` if the frame is not voiced. The frame starts after 20 ms of history.
    pub(super) fn run(&self, residual: &[f32]) -> Option<Pitch> {
        let length_ms = LTP_MEMORY_MS + self.subframes * SUBFRAME_MS;
        let residual = &residual[..length_ms * self.rate_khz];
        let mut at_8_khz_i16 = [0; MAX_LENGTH_MS * 8];
        let mut at_8_khz = [0.0; MAX_LENGTH_MS * 8];
        let at_8_khz_i16 = &mut at_8_khz_i16[..length_ms * 8];
        let at_8_khz = &mut at_8_khz[..length_ms * 8];
        if self.rate_khz == 8 {
            signal::to_i16(at_8_khz_i16, residual);
            at_8_khz.copy_from_slice(residual);
        } else {
            let mut full = [0; MAX_LENGTH_MS * 16];
            let full = &mut full[..residual.len()];
            signal::to_i16(full, residual);
            if self.rate_khz == 16 {
                half_rate(at_8_khz_i16, full);
            } else {
                two_thirds_rate(at_8_khz_i16, full);
            }
            signal::to_f32(at_8_khz, at_8_khz_i16);
        }

        let mut peaks = [0; MAX_PEAKS];
        let count = self.coarse_search(at_8_khz_i16, &mut peaks)?;
        let (lag, contour, sum) = self.medium_search(at_8_khz, &peaks[..count])?;
        let correlation = sum / self.subframes as f32;
        let (lag, contour) = if self.rate_khz == 8 {
            (lag, contour)
        } else {
            self.fine_search(residual, lag)
        };
        let min_lag = MIN_LAG_MS as usize * self.rate_khz;
        Some(Pitch {
            lag_index: (lag - min_lag) as i16,
            contour: contour as i8,
            correlation,
        })
    }

    /// Finds lags at 4 kHz, and gives their number. They are written as lags at 8 kHz.
    fn coarse_search(&self, at_8_khz: &[i16], peaks: &mut [usize; MAX_PEAKS]) -> Option<usize> {
        const LAGS: usize = MAX_LAG_4_KHZ - MIN_LAG_4_KHZ + 1;
        const WINDOW: usize = 2 * SUBFRAME_MS * 4;

        let length = at_8_khz.len() / 2;
        let mut low = [0; MAX_LENGTH_MS * 4];
        half_rate(&mut low[..length], at_8_khz);
        for i in (1..length).rev() {
            low[i] = low[i].saturating_add(low[i - 1]);
        }
        let mut frame = [0.0; MAX_LENGTH_MS * 4];
        signal::to_f32(&mut frame[..length], &low);

        let mut scores = [0.0f32; LAGS];
        for start in (LTP_MEMORY_MS * 4..length).step_by(WINDOW) {
            let target = &frame[start..][..WINDOW];
            let mut products = [0.0; LAGS];
            cross_correlation(&mut products, target, &frame[start - MAX_LAG_4_KHZ..]);
            let mut first = start - MIN_LAG_4_KHZ;
            let mut normalizer = energy(target) + energy(&frame[first..][..WINDOW]) + f64::from(WINDOW as f32 * 4000.0);
            for (k, (score, &product)) in scores.iter_mut().zip(products.iter().rev()).enumerate() {
                if k > 0 {
                    first -= 1;
                    let (added, removed) = (f64::from(frame[first]), f64::from(frame[first + WINDOW]));
                    normalizer += added * added - removed * removed;
                }
                *score += (2.0 * f64::from(product) / normalizer) as f32;
            }
        }
        // Prefer short lags a little.
        for (k, score) in scores.iter_mut().enumerate() {
            *score -= *score * (k + MIN_LAG_4_KHZ) as f32 / 4096.0;
        }

        let count = 4 + 2 * self.complexity;
        let positions = sort_largest(&mut scores, count);
        if scores[0] < 0.2 {
            return None;
        }
        let threshold = self.peak_threshold * scores[0];
        let count = scores[..count].iter().take_while(|&&score| score > threshold).count();
        for (peak, position) in peaks[..count].iter_mut().zip(positions) {
            *peak = (position + MIN_LAG_4_KHZ) << 1;
        }
        Some(count)
    }

    /// Finds the best lag and contour near the peaks, and the sum of the correlations of the subframes.
    fn medium_search(&self, frame: &[f32], peaks: &[usize]) -> Option<(usize, usize, f32)> {
        const LENGTH: usize = SUBFRAME_MS * 8;
        const SIZE: usize = MAX_LAG_8_KHZ + 6;

        let mut tried = [false; SIZE];
        let mut needed = [false; SIZE];
        for &peak in peaks {
            tried[peak - 1..=peak + 1].fill(true);
            needed[peak - 2..=peak + 3].fill(true);
        }
        let mut scores = [[0.0f32; SIZE]; MAX_SUBFRAMES];
        for (k, scores) in scores[..self.subframes].iter_mut().enumerate() {
            let start = LTP_MEMORY_MS * 8 + k * LENGTH;
            let target = &frame[start..][..LENGTH];
            let target_energy = energy(target) + 1.0;
            for lag in MIN_LAG_8_KHZ - 2..=MAX_LAG_8_KHZ + 1 {
                if needed[lag] {
                    let past = &frame[start - lag..][..LENGTH];
                    let product = inner_product(past, target);
                    if product > 0.0 {
                        scores[lag] = (2.0 * product / (energy(past) + target_energy)) as f32;
                    }
                }
            }
        }

        let subframes = self.subframes as f32;
        let previous_lag = match self.rate_khz {
            12 => (self.previous_lag << 1) / 3,
            16 => self.previous_lag >> 1,
            _ => self.previous_lag,
        };
        let previous_log2 = if previous_lag > 0 {
            signal::log2(previous_lag as f32)
        } else {
            0.0
        };
        let contours: [&[i8]; MAX_SUBFRAMES] =
            std::array::from_fn(|k| pitch::contours(8, self.subframes, k.min(self.subframes - 1)));
        let count = if self.rate_khz == 8 && self.complexity > 0 {
            contours[0].len()
        } else {
            FEW_CONTOURS
        };

        let mut best = None;
        let mut best_biased = -1000.0f32;
        for lag in MIN_LAG_8_KHZ..=MAX_LAG_8_KHZ {
            if !tried[lag] {
                continue;
            }
            let mut sum = -1000.0f32;
            let mut contour = 0;
            for j in 0..count {
                let mut new_sum = 0.0;
                for (scores, contours) in scores[..self.subframes].iter().zip(&contours) {
                    new_sum += scores[(lag as i32 + i32::from(contours[j])) as usize];
                }
                if new_sum > sum {
                    sum = new_sum;
                    contour = j;
                }
            }
            let log2 = signal::log2(lag as f32);
            let mut biased = sum - SHORT_LAG_BIAS * subframes * log2;
            if previous_lag > 0 {
                let change = log2 - previous_log2;
                let change = change * change;
                biased -= PREVIOUS_LAG_BIAS * subframes * self.previous_correlation * change / (change + 0.5);
            }
            if biased > best_biased && sum > subframes * self.voiced_threshold {
                best_biased = biased;
                best = Some((lag, contour, sum));
            }
        }
        best
    }

    /// Finds the best lag and contour near a lag that was found at 8 kHz.
    fn fine_search(&self, residual: &[f32], lag_8_khz: usize) -> (usize, usize) {
        let length = SUBFRAME_MS * self.rate_khz;
        let min_lag = MIN_LAG_MS as usize * self.rate_khz;
        let max_lag = MAX_LAG_MS as usize * self.rate_khz - 1;
        let lag = if self.rate_khz == 12 {
            rshift_round(lag_8_khz as i32 * 3, 1) as usize
        } else {
            lag_8_khz << 1
        };
        let lag = lag.clamp(min_lag, max_lag);
        let start_lag = (lag - 2).max(min_lag);
        let end_lag = (lag + 2).min(max_lag);
        let (ranges, count): (&[[i8; 2]], usize) = if self.subframes == MAX_SUBFRAMES {
            (
                &LAG_RANGE_STAGE3[self.complexity],
                NB_SEARCHES_STAGE3[self.complexity] as usize,
            )
        } else {
            (
                &LAG_RANGE_STAGE3_10_MS,
                pitch::contours(self.rate_khz, self.subframes, 0).len(),
            )
        };

        // The products and the energies of all the contours, for each start lag.
        let mut products = [[0.0f64; MAX_CONTOURS]; FINE_LAGS];
        let start = LTP_MEMORY_MS * self.rate_khz;
        let mut energies = [[energy(&residual[start..][..self.subframes * length]) + 1.0; MAX_CONTOURS]; FINE_LAGS];
        for (k, &[low, high]) in ranges.iter().enumerate() {
            let (low, high) = (i32::from(low), i32::from(high));
            let lags = (high - low + 1) as usize;
            let start = start + k * length;
            let target = &residual[start..][..length];
            let mut product = [0.0; MAX_FINE_LAGS];
            let last = start - (start_lag as i32 + high) as usize;
            cross_correlation(&mut product[..lags], target, &residual[last..]);
            product[..lags].reverse();

            let mut past_energy = [0.0; MAX_FINE_LAGS];
            let first = start - (start_lag as i32 + low) as usize;
            let mut sum = energy(&residual[first..][..length]) + 1e-3;
            past_energy[0] = sum as f32;
            for (i, out) in past_energy[..lags].iter_mut().enumerate().skip(1) {
                let (added, removed) = (f64::from(residual[first - i]), f64::from(residual[first + length - i]));
                sum -= removed * removed;
                sum += added * added;
                *out = sum as f32;
            }

            let contours = pitch::contours(self.rate_khz, self.subframes, k);
            for (d, (products, energies)) in products.iter_mut().zip(&mut energies).enumerate() {
                for (j, &contour) in contours[..count].iter().enumerate() {
                    let index = (i32::from(contour) - low) as usize + d;
                    products[j] += f64::from(product[index]);
                    energies[j] += f64::from(past_energy[index]);
                }
            }
        }

        let mut best = (lag, 0);
        let mut best_score = -1000.0f32;
        let contour_bias = FLAT_CONTOUR_BIAS / lag as f32;
        for (d, new_lag) in (start_lag..=end_lag).enumerate() {
            for j in 0..count {
                let mut score = 0.0;
                if products[d][j] > 0.0 {
                    score = (2.0 * products[d][j] / energies[d][j]) as f32;
                    score *= 1.0 - contour_bias * j as f32;
                }
                if score > best_score && new_lag as i32 + i32::from(CB_LAGS_STAGE3[0][j]) <= max_lag as i32 {
                    best_score = score;
                    best = (new_lag, j);
                }
            }
        }
        best
    }
}
