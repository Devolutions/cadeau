//! What the encoder decides from the signal: it is not in the format, but it makes the quality.

use super::bands::{haar, Spectrum};
use super::coder::Spread;
use super::energy::MEANS;
use super::mode::{band_len, band_start, BandValues, BAND_COUNT, MAX_BAND_LEN, MAX_FRAME_LEN, MAX_LOG_BLOCKS, OVERLAP};
use super::tables::{BANDS, LOG_WIDTH};
use super::time_change;
use super::vectors::{absolute_sums, inner_product};
use crate::analysis::Info;
use crate::math::{acos, exp2f, log2f};
use crate::range::{RangeEncoder, BITRES};
use std::f64::consts::PI;

const EPSILON: f32 = 1e-15;

pub(super) fn min(a: f32, b: f32) -> f32 {
    if a < b {
        a
    } else {
        b
    }
}

pub(super) fn max(a: f32, b: f32) -> f32 {
    if a > b {
        a
    } else {
        b
    }
}

/// A nearly pure tone.
#[derive(Clone, Copy, Debug)]
pub(super) struct Tone {
    /// In radians for each sample, or -1.
    pub(super) frequency: f32,
    /// How pure the tone is, up to 1.
    pub(super) purity: f32,
}

/// Predicts the signal with two samples, at the distances `delay` and `2 * delay`.
fn tone_prediction(x: &[f32], delay: usize) -> Option<[f32; 2]> {
    let len = x.len();
    let (mut r00, mut r01, mut r02) = (0.0f32, 0.0f32, 0.0f32);
    for ((a, b), c) in x.iter().zip(&x[delay..]).zip(&x[2 * delay..]) {
        r00 += a * a;
        r01 += a * b;
        r02 += a * c;
    }
    let edges = |last: [usize; 2], first: [usize; 2]| {
        let mut sum = 0.0;
        for i in 0..delay {
            sum += x[last[0] + i] * x[last[1] + i] - x[first[0] + i] * x[first[1] + i];
        }
        sum
    };
    let (last1, last2) = (len - delay, len - 2 * delay);
    let r11 = r00 + edges([last2, last2], [0, 0]);
    let r22 = r11 + edges([last1, last1], [delay, delay]);
    let r12 = r01 + edges([last2, last1], [0, delay]);
    // Forward and backward
    let (r00, r01, r11, r02, r12) = (r00 + r22, r01 + r12, 2.0 * r11, 2.0 * r02, r12 + r01);
    let den = r00 * r11 - r01 * r01;
    if den < 0.001 * (r00 * r11) {
        return None;
    }
    let num1 = r02 * r11 - r01 * r12;
    let second = if num1 >= den {
        1.0
    } else if num1 <= -den {
        -1.0
    } else {
        num1 / den
    };
    let num0 = r00 * r12 - r02 * r01;
    let first = if 0.5 * num0 >= den {
        1.999_999
    } else if 0.5 * num0 <= -den {
        -1.999_999
    } else {
        num0 / den
    };
    Some([first, second])
}

pub(super) fn detect_tone(channels: &[&[f32]]) -> Tone {
    let mut x = [0.0; MAX_FRAME_LEN + OVERLAP];
    let x = &mut x[..channels[0].len()];
    x.copy_from_slice(channels[0]);
    if let [_, right] = channels {
        for (x, right) in x.iter_mut().zip(*right) {
            *x += right;
        }
    }
    let mut delay = 1;
    let mut prediction = tone_prediction(x, delay);
    while delay <= 48_000 / 3000 && prediction.map_or(true, |[a, b]| a > 1.0 && b < 0.0) {
        delay *= 2;
        prediction = tone_prediction(x, delay);
    }
    match prediction {
        // Complex roots
        Some([a, b]) if f64::from(a * a) + 3.999_999 * f64::from(b) < 0.0 => Tone {
            frequency: (acos(f64::from(0.5 * a)) / delay as f64) as f32,
            purity: -b,
        },
        _ => Tone {
            frequency: -1.0,
            purity: 0.0,
        },
    }
}

/// Sudden changes in a frame.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Transients {
    pub(super) transient: bool,
    /// Too weak for short blocks at a low bitrate.
    pub(super) weak: bool,
    /// How much the time resolution matters, from 0 to 1.
    pub(super) estimate: f32,
    /// The channel with the strongest change.
    pub(super) channel: usize,
}

/// Finds what hides each pair of samples: the energy of the sounds before it, and of those just after.
///
/// Returns the geometric mean for each channel. Each step waits for the one before, so it is faster to do both channels
/// together.
fn mask<const CHANNELS: usize>(
    channels: [&[f32]; CHANNELS],
    forward_decay: f32,
    masks: &mut [[f32; (MAX_FRAME_LEN + OVERLAP) / 2]; 2],
) -> [f32; 2] {
    let half = channels[0].len() / 2;
    let channels = channels.map(|x| &x[..2 * half]);
    let mut forward = [[0.0f32; CHANNELS]; (MAX_FRAME_LEN + OVERLAP) / 2];
    let forward = &mut forward[..half];
    let mut filters = [(0.0f32, 0.0f32); CHANNELS];
    let mut sums = [0.0f32; CHANNELS];
    let mut m = [0.0f32; CHANNELS];
    for (i, forward) in forward.iter_mut().enumerate() {
        for c in 0..CHANNELS {
            // High-pass filter
            let (m0, m1) = &mut filters[c];
            let mut filter = |x: f32| {
                let y = *m0 + x;
                let old = *m0;
                *m0 = *m0 - x + 0.5 * *m1;
                *m1 = x - old;
                y
            };
            let mut pair = [filter(channels[c][2 * i]), filter(channels[c][2 * i + 1])];
            if i < 6 {
                pair = [0.0; 2];
            }
            // Masking after a sound
            let energy = pair[0] * pair[0] + pair[1] * pair[1];
            sums[c] += energy;
            m[c] = energy + (1.0 - forward_decay) * m[c];
            forward[c] = forward_decay * m[c];
        }
    }
    // Masking before it
    let mut m = [0.0f32; CHANNELS];
    let mut loudest = [0.0f32; CHANNELS];
    for (i, forward) in forward.iter().enumerate().rev() {
        for c in 0..CHANNELS {
            m[c] = forward[c] + 0.875 * m[c];
            masks[c][i] = 0.125 * m[c];
            loudest[c] = max(loudest[c], 0.125 * m[c]);
        }
    }
    let mut means = [0.0; 2];
    for ((mean, sum), loudest) in means.iter_mut().zip(sums).zip(loudest) {
        *mean = (f64::from(sum * loudest) * 0.5 * half as f64).sqrt() as f32;
    }
    means
}

pub(super) fn find_transients(channels: &[&[f32]], allow_weak: bool, tone: Tone) -> Transients {
    /// `6 * 64 / i`
    const INVERSE: [u8; 128] = [
        255, 255, 156, 110, 86, 70, 59, 51, 45, 40, 37, 33, 31, 28, 26, 25, 23, 22, 21, 20, 19, 18, 17, 16, 16, 15, 15,
        14, 13, 13, 12, 12, 12, 12, 11, 11, 11, 10, 10, 10, 9, 9, 9, 9, 9, 9, 8, 8, 8, 8, 8, 7, 7, 7, 7, 7, 7, 6, 6, 6,
        6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4,
        4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 2,
    ];
    let mut result = Transients::default();
    let forward_decay: f32 = if allow_weak { 0.03125 } else { 0.0625 };
    let mut strongest = 0;
    let mut masks = [[0.0f32; (MAX_FRAME_LEN + OVERLAP) / 2]; 2];
    let half = channels[0].len() / 2;
    let means = match *channels {
        [left, right] => mask([left, right], forward_decay, &mut masks),
        [x, ..] => mask([x], forward_decay, &mut masks),
        [] => [0.0; 2],
    };
    for (channel, (mask, mean)) in masks.iter().zip(means).enumerate().take(channels.len()) {
        // The harmonic mean of the energy, against the geometric mean above
        let norm = half as f32 / (EPSILON + mean);
        let mut unmasked = 0;
        for x in mask[12..half - 5].iter().step_by(4) {
            let index = (64.0 * norm * (x + EPSILON)) as usize;
            unmasked += i32::from(INVERSE[index.min(127)]);
        }
        let unmasked = 64 * unmasked * 4 / (6 * (half as i32 - 17));
        if unmasked > strongest {
            result.channel = channel;
            strongest = unmasked;
        }
    }
    result.transient = strongest > 200;
    // Low tones look like transients.
    if tone.purity > 0.98 && tone.frequency < 0.026 {
        result.transient = false;
        strongest = 0;
    }
    if allow_weak && result.transient && strongest < 600 {
        result.transient = false;
        result.weak = true;
    }
    let level = max(0.0, f64::from(27 * strongest).sqrt() as f32 - 42.0);
    let estimate = f64::from(0.0069 * min(163.0, level)) - 0.139;
    result.estimate = if estimate > 0.0 { estimate.sqrt() as f32 } else { 0.0 };
    result
}

/// Whether the energies went up so much that the frame needs short blocks after all.
pub(super) fn energy_jumped(new: &BandValues, old: &BandValues, start: usize, end: usize, channels: usize) -> bool {
    let mut spread = [0.0f32; BAND_COUNT];
    let loudest = |band: usize| {
        if channels == 1 {
            old[0][band]
        } else {
            max(old[0][band], old[1][band])
        }
    };
    spread[start] = loudest(start);
    for band in start + 1..end {
        spread[band] = max(spread[band - 1] - 1.0, loudest(band));
    }
    for band in (start..end - 1).rev() {
        spread[band] = max(spread[band], spread[band + 1] - 1.0);
    }
    let first = start.max(2);
    let mut difference = 0.0;
    for new in &new[..channels] {
        for band in first..end - 1 {
            difference += max(0.0, max(0.0, new[band]) - max(0.0, spread[band]));
        }
    }
    difference / (channels * (end - 1 - first)) as f32 > 1.0
}

/// The time resolution of each band.
#[derive(Clone, Copy, Debug)]
pub(super) struct TimeResolution {
    pub(super) flags: [bool; BAND_COUNT],
    pub(super) select: bool,
}

impl TimeResolution {
    /// Looks for the resolution where the coefficients are the most sparse, with a cost for each change.
    pub(super) fn find(
        x: &[f32; MAX_FRAME_LEN],
        end: usize,
        transients: &Transients,
        cost: i32,
        log_blocks: usize,
        importance: &[i32; BAND_COUNT],
    ) -> Self {
        let transient = transients.transient;
        let bias = 0.04 * max(-0.25, 0.5 - transients.estimate);
        let mut metrics = [0i32; BAND_COUNT];
        // The coefficients at each resolution
        let mut candidates = [[0.0; MAX_BAND_LEN]; MAX_LOG_BLOCKS + 2];
        for (band, metric) in metrics.iter_mut().enumerate().take(end) {
            let len = band_len(band, log_blocks);
            let narrow = band_len(band, 0) == 1;
            candidates[0][..len].copy_from_slice(&x[band_start(band, log_blocks)..][..len]);
            let steps = log_blocks + usize::from(!(transient || narrow));
            for k in 0..steps {
                let (done, next) = candidates.split_at_mut(k + 1);
                next[0][..len].copy_from_slice(&done[k][..len]);
                haar(&mut next[0][..len], 1 << k);
            }
            let mut count = steps + 1;
            if transient && !narrow {
                let (first, rest) = candidates.split_at_mut(count);
                rest[0][..len].copy_from_slice(&first[0][..len]);
                haar(&mut rest[0][..len], 1 << log_blocks);
                count += 1;
            }

            let mut sums = [0.0; MAX_LOG_BLOCKS + 2];
            for (sums, candidates) in sums.chunks_mut(4).zip(candidates[..count].chunks(4)) {
                let four = std::array::from_fn(|i| &candidates[i.min(candidates.len() - 1)][..len]);
                let absolute = absolute_sums(four);
                sums.copy_from_slice(&absolute[..sums.len()]);
            }
            let sparsity = |candidate: usize, level: usize| sums[candidate] + level as f32 * bias * sums[candidate];
            let mut best = sparsity(0, if transient { log_blocks } else { 0 });
            let mut best_level = 0;
            if transient && !narrow {
                let sum = sparsity(steps + 1, log_blocks + 1);
                if sum < best {
                    best = sum;
                    best_level = -1;
                }
            }
            for k in 0..steps {
                let sum = sparsity(k + 1, if transient { log_blocks - k - 1 } else { k + 1 });
                if sum < best {
                    best = sum;
                    best_level = k as i32 + 1;
                }
            }
            *metric = if transient { 2 * best_level } else { -2 * best_level };
            if narrow && (*metric == 0 || *metric == -2 * log_blocks as i32) {
                *metric -= 1;
            }
        }

        let band_cost = |band: usize, select: bool, flag: bool| {
            importance[band] * (metrics[band] - 2 * time_change(log_blocks, transient, select, flag)).abs()
        };
        // The best path through the bands, and what the previous band was
        let search = |select: bool| {
            let mut costs = [
                band_cost(0, select, false),
                band_cost(0, select, true) + if transient { 0 } else { cost },
            ];
            let mut paths = [[false; 2]; BAND_COUNT];
            for band in 1..end {
                let from = [[costs[0], costs[1] + cost], [costs[0] + cost, costs[1]]];
                for flag in 0..2 {
                    let changed = from[flag][0] >= from[flag][1];
                    paths[band][flag] = changed;
                    costs[flag] = from[flag][usize::from(changed)] + band_cost(band, select, flag == 1);
                }
            }
            (costs, paths)
        };
        let normal = search(false);
        let other = search(true);
        let total = |costs: [i32; 2]| costs[0].min(costs[1]);
        let select = transient && total(other.0) < total(normal.0);
        let (costs, paths) = if select { other } else { normal };
        let mut flags = [false; BAND_COUNT];
        flags[end - 1] = costs[0] >= costs[1];
        for band in (0..end - 1).rev() {
            flags[band] = paths[band + 1][usize::from(flags[band + 1])];
        }
        Self { flags, select }
    }

    /// Writes the choices that fit, and returns the changes of the bands.
    pub(super) fn encode(
        mut self,
        start: usize,
        end: usize,
        transient: bool,
        log_blocks: usize,
        range: &mut RangeEncoder,
    ) -> [i32; BAND_COUNT] {
        let mut budget = range.len() as i32 * 8;
        let mut tell = range.tell();
        let mut logp = if transient { 2 } else { 4 };
        let select_bit = log_blocks > 0 && tell + logp < budget;
        budget -= i32::from(select_bit);
        let mut current = false;
        let mut changed = false;
        for flag in &mut self.flags[start..end] {
            if tell + logp <= budget {
                range.bit_logp(*flag != current, logp as u32);
                tell = range.tell();
                current = *flag;
                changed |= current;
            } else {
                *flag = current;
            }
            logp = if transient { 4 } else { 5 };
        }
        let change = |select: bool, flag: bool| time_change(log_blocks, transient, select, flag);
        if select_bit && change(false, changed) != change(true, changed) {
            range.bit_logp(self.select, 1);
        } else {
            self.select = false;
        }
        let mut changes = [0; BAND_COUNT];
        for band in start..end {
            changes[band] = change(self.select, self.flags[band]);
        }
        changes
    }
}

fn median5(x: &[f32]) -> f32 {
    let order = |a: f32, b: f32| if a > b { (b, a) } else { (a, b) };
    let (mut t0, mut t1) = order(x[0], x[1]);
    let (mut t3, mut t4) = order(x[3], x[4]);
    let t2 = x[2];
    if t0 > t3 {
        std::mem::swap(&mut t0, &mut t3);
        std::mem::swap(&mut t1, &mut t4);
    }
    if t2 > t1 {
        if t1 < t3 {
            min(t2, t3)
        } else {
            min(t4, t1)
        }
    } else if t2 < t3 {
        min(t1, t3)
    } else {
        min(t2, t4)
    }
}

fn median3(x: &[f32]) -> f32 {
    let (t0, t1) = if x[0] > x[1] { (x[1], x[0]) } else { (x[0], x[1]) };
    if t1 < x[2] {
        t1
    } else if t0 < x[2] {
        x[2]
    } else {
        t0
    }
}

/// What [`Boosts::find`] needs to know about the frame.
#[derive(Clone, Copy, Debug)]
pub(super) struct BoostSettings<'a> {
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) channels: usize,
    pub(super) log_blocks: usize,
    pub(super) transient: bool,
    /// Bits of precision of the input.
    pub(super) depth: i32,
    pub(super) vbr: bool,
    pub(super) constrained_vbr: bool,
    pub(super) effective_bytes: i32,
    pub(super) analysis: Option<&'a Info>,
    pub(super) tone: Tone,
}

/// Bands that need more bits, because they are much louder than their neighbors.
#[derive(Clone, Copy, Debug)]
pub(super) struct Boosts {
    /// For each band, in steps.
    pub(super) steps: [i32; BAND_COUNT],
    /// In 1/8 of a bit.
    pub(super) total: i32,
    /// For the search of the time resolution.
    pub(super) importance: [i32; BAND_COUNT],
    /// For the choice of the spreading.
    pub(super) spread_weights: [i32; BAND_COUNT],
    /// The loudest band, above the noise of the input.
    pub(super) max_depth: f32,
}

impl Boosts {
    /// `long_energies` have the best resolution in frequency.
    pub(super) fn find(
        energies: &BandValues,
        long_energies: &BandValues,
        old: &BandValues,
        settings: &BoostSettings<'_>,
    ) -> Self {
        let &BoostSettings {
            start,
            end,
            channels,
            log_blocks,
            transient,
            effective_bytes,
            ..
        } = settings;
        let mut result = Self {
            steps: [0; BAND_COUNT],
            total: 0,
            importance: [13; BAND_COUNT],
            spread_weights: [0; BAND_COUNT],
            max_depth: -31.9,
        };
        let mut noise = [0.0f32; BAND_COUNT];
        for (band, noise) in noise.iter_mut().enumerate().take(end) {
            let position = (band + 5) as f32;
            *noise = 0.0625 * f32::from(LOG_WIDTH[band]) + 0.5 + (9 - settings.depth) as f32 - MEANS[band]
                + 0.0062 * position * position;
        }
        for energies in &energies[..channels] {
            for band in 0..end {
                result.max_depth = max(result.max_depth, energies[band] - noise[band]);
            }
        }
        let mut signal = [0.0f32; BAND_COUNT];
        for band in 0..end {
            signal[band] = energies[0][band] - noise[band];
            if channels == 2 {
                signal[band] = max(signal[band], energies[1][band] - noise[band]);
            }
        }
        let mut mask = signal;
        for band in 1..end {
            mask[band] = max(mask[band], mask[band - 1] - 2.0);
        }
        for band in (0..end - 1).rev() {
            mask[band] = max(mask[band], mask[band + 1] - 3.0);
        }
        for band in 0..end {
            let ratio = signal[band] - max(max(0.0, result.max_depth - 12.0), mask[band]);
            let shift = -((0.5 + ratio).floor() as i32);
            result.spread_weights[band] = 32 >> shift.clamp(0, 5);
        }
        if effective_bytes < 30 + 5 * log_blocks as i32 {
            return result;
        }

        // A smooth curve under the energies
        let mut followers = [[0.0f32; BAND_COUNT]; 2];
        let mut last = 0;
        for (channel, f) in followers.iter_mut().enumerate().take(channels) {
            let mut e = long_energies[channel];
            if log_blocks == 0 {
                // Short frames have a poor resolution, and need the previous one.
                for band in 0..end.min(8) {
                    e[band] = max(e[band], old[channel][band]);
                }
            }
            f[0] = e[0];
            for band in 1..end {
                if e[band] > e[band - 1] + 0.5 {
                    last = band;
                }
                f[band] = min(f[band - 1] + 1.5, e[band]);
            }
            for band in (0..last).rev() {
                f[band] = min(f[band], min(f[band + 1] + 2.0, e[band]));
            }
            for band in 2..end - 2 {
                f[band] = max(f[band], median5(&e[band - 2..]) - 1.0);
            }
            let low = median3(&e[..]) - 1.0;
            f[0] = max(f[0], low);
            f[1] = max(f[1], low);
            let high = median3(&e[end - 3..]) - 1.0;
            f[end - 2] = max(f[end - 2], high);
            f[end - 1] = max(f[end - 1], high);
            for band in 0..end {
                f[band] = max(f[band], noise[band]);
            }
        }
        let [mut boosts, mut right] = followers;
        for band in start..end {
            if channels == 2 {
                right[band] = max(right[band], boosts[band] - 4.0);
                boosts[band] = max(boosts[band], right[band] - 4.0);
                boosts[band] =
                    0.5 * (max(0.0, energies[0][band] - boosts[band]) + max(0.0, energies[1][band] - right[band]));
            } else {
                boosts[band] = max(0.0, energies[0][band] - boosts[band]);
            }
            result.importance[band] = (0.5 + 13.0 * exp2f(min(boosts[band], 4.0))).floor() as i32;
            if (!settings.vbr || settings.constrained_vbr) && !transient {
                boosts[band] *= 0.5;
            }
            if band < 8 {
                boosts[band] *= 2.0;
            }
            if band >= 12 {
                boosts[band] *= 0.5;
            }
        }
        let tone = settings.tone;
        if tone.purity > 0.98 {
            let bin = (0.5 + f64::from(tone.frequency * 120.0) / PI).floor() as i32;
            for band in start..end {
                let (low, high) = (i32::from(BANDS[band]), i32::from(BANDS[band + 1]));
                for (distance, boost) in [(0, 2.0), (1, 1.0), (2, 1.0), (3, 0.5)] {
                    if bin >= low - distance && bin <= high + distance {
                        boosts[band] += boost;
                    }
                }
            }
            if bin >= i32::from(BANDS[end]) {
                boosts[end - 1] += 2.0;
                boosts[end - 2] += 1.0;
            }
        }
        if let Some(analysis) = settings.analysis {
            for (boost, leak) in boosts[..end].iter_mut().zip(&analysis.leak_boosts).skip(start) {
                *boost += (1.0 / 64.0) * f32::from(*leak);
            }
        }
        for band in start..end {
            let boost = min(boosts[band], 4.0);
            let width = (channels * band_len(band, log_blocks)) as i32;
            let (steps, bits) = if width < 6 {
                let steps = boost as i32;
                (steps, (steps * width) << BITRES)
            } else if width > 48 {
                let steps = (boost * 8.0) as i32;
                (steps, ((steps * width) << BITRES) / 8)
            } else {
                let steps = (boost * width as f32 / 6.0) as i32;
                (steps, (steps * 6) << BITRES)
            };
            let most = 2 * effective_bytes / 3;
            if (!settings.vbr || (settings.constrained_vbr && !transient))
                && (result.total + bits) >> BITRES >> 3 > most
            {
                let cap = most << BITRES << 3;
                result.steps[band] = cap - result.total;
                result.total = cap;
                break;
            }
            result.steps[band] = steps;
            result.total += bits;
        }
        result
    }
}

/// Whether to code left and right apart, instead of their sum and difference.
pub(super) fn prefers_dual_stereo(x: &Spectrum, log_blocks: usize) -> bool {
    let (mut left_right, mut mid_side) = (EPSILON, EPSILON);
    let end = band_start(13, log_blocks);
    for (l, r) in x[0][..end].iter().zip(&x[1][..end]) {
        left_right += l.abs() + r.abs();
        mid_side += (l + r).abs() + (l - r).abs();
    }
    mid_side *= 0.707_107;
    let angles = if log_blocks <= 1 { 5 } else { 13 };
    let bins = 2 * end;
    (bins + angles) as f32 * mid_side > bins as f32 * left_right
}

/// The index of the level of `value`, which only changes if it goes far enough.
pub(super) fn intensity_level(value: f32, previous: usize) -> usize {
    const THRESHOLDS: [f32; BAND_COUNT] = [
        1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 16.0, 24.0, 36.0, 44.0, 50.0, 56.0, 62.0, 67.0, 72.0, 79.0, 88.0,
        106.0, 134.0,
    ];
    const MARGINS: [f32; BAND_COUNT] = [
        1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 2.0, 2.0, 2.0, 2.0, 2.0, 2.0, 2.0, 3.0, 3.0, 4.0, 5.0, 6.0, 8.0, 8.0,
    ];
    let level = THRESHOLDS.iter().position(|&t| value < t).unwrap_or(BAND_COUNT);
    let kept = (level > previous && value < THRESHOLDS[previous] + MARGINS[previous])
        || (level < previous && value > THRESHOLDS[previous - 1] - MARGINS[previous - 1]);
    if kept {
        previous
    } else {
        level
    }
}

/// How the bits are shared between low and high frequencies.
///
/// `stereo_saving` becomes what similar channels save.
#[allow(clippy::too_many_arguments)]
pub(super) fn find_trim(
    x: &Spectrum,
    energies: &BandValues,
    end: usize,
    log_blocks: usize,
    channels: usize,
    analysis: Option<&Info>,
    stereo_saving: &mut f32,
    transient_estimate: f32,
    intensity: usize,
    equivalent_rate: i32,
) -> i32 {
    let mut trim = if equivalent_rate < 64_000 {
        4.0
    } else if equivalent_rate < 80_000 {
        4.0 + 1.0 / 16.0 * ((equivalent_rate - 64_000) >> 10) as f32
    } else {
        5.0
    };
    if channels == 2 {
        let correlation = |band: usize| {
            let bins = band_start(band, log_blocks)..band_start(band + 1, log_blocks);
            inner_product(&x[0][bins.clone()], &x[1][bins])
        };
        let mut sum = 0.0;
        for band in 0..8 {
            sum += correlation(band);
        }
        let sum = min(1.0, (1.0 / 8.0 * sum).abs());
        let mut smallest = sum;
        for band in 8..intensity {
            smallest = min(smallest, correlation(band).abs());
        }
        let smallest = min(1.0, smallest.abs());
        let log = log2f(1.001 - sum * sum);
        let log2 = max(0.5 * log, log2f(1.001 - smallest * smallest));
        trim += max(-4.0, 0.75 * log);
        *stereo_saving = min(*stereo_saving + 0.25, -(0.5 * log2));
    }
    let mut tilt = 0.0;
    for energies in &energies[..channels] {
        for (band, energy) in energies.iter().enumerate().take(end - 1) {
            tilt += energy * (2 + 2 * band as i32 - end as i32) as f32;
        }
    }
    tilt /= (channels * (end - 1)) as f32;
    trim -= max(-2.0, min(2.0, (tilt + 1.0) / 6.0));
    trim -= 2.0 * transient_estimate;
    if let Some(analysis) = analysis {
        trim -= max(-2.0, min(2.0, 2.0 * (analysis.tonality_slope + 0.05)));
    }
    ((0.5 + trim).floor() as i32).clamp(0, 10)
}

/// Chooses how much to spread the coefficients, from how sparse they are.
#[derive(Clone, Copy, Debug)]
pub(super) struct SpreadChooser {
    pub(super) spread: Spread,
    pub(super) tapset: usize,
    average: i32,
    high_average: i32,
}

impl SpreadChooser {
    pub(super) fn new() -> Self {
        Self {
            spread: Spread::Normal,
            tapset: 0,
            average: 256,
            high_average: 0,
        }
    }

    pub(super) fn update(
        &mut self,
        x: &Spectrum,
        update_tapset: bool,
        end: usize,
        channels: usize,
        log_blocks: usize,
        weights: &[i32; BAND_COUNT],
    ) {
        if band_len(end - 1, log_blocks) <= 8 {
            self.spread = Spread::None;
            return;
        }
        let (mut sum, mut total) = (0, 0);
        let mut high_sum = 0;
        for x in &x[..channels] {
            for band in 0..end {
                let len = band_len(band, log_blocks);
                if len <= 8 {
                    continue;
                }
                // The coefficients that are much smaller than the average
                let mut counts = [0i32; 3];
                for x in &x[band_start(band, log_blocks)..][..len] {
                    let energy = x * x * len as f32;
                    counts[0] += i32::from(energy < 0.25);
                    counts[1] += i32::from(energy < 0.0625);
                    counts[2] += i32::from(energy < 0.015_625);
                }
                let len = len as i32;
                if band > BAND_COUNT - 4 {
                    high_sum += 32 * (counts[1] + counts[0]) / len;
                }
                sum += counts.iter().filter(|&&count| 2 * count >= len).count() as i32 * weights[band];
                total += weights[band];
            }
        }
        if update_tapset {
            if high_sum != 0 {
                high_sum /= (channels * (4 + end - BAND_COUNT)) as i32;
            }
            self.high_average = (self.high_average + high_sum) >> 1;
            let high = self.high_average
                + match self.tapset {
                    0 => -4,
                    1 => 0,
                    _ => 4,
                };
            self.tapset = if high > 22 {
                2
            } else if high > 18 {
                1
            } else {
                0
            };
        }
        let sum = ((sum << 8) / total + self.average) >> 1;
        self.average = sum;
        let sum = (3 * sum + (((3 - self.spread as i32) << 7) + 64) + 2) >> 2;
        self.spread = if sum < 80 {
            Spread::Aggressive
        } else if sum < 256 {
            Spread::Normal
        } else if sum < 384 {
            Spread::Light
        } else {
            Spread::None
        };
    }
}
