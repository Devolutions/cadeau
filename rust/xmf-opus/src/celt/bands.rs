//! Coding of the shapes of the bands.

use super::coder::{Coder, Spread};
use super::mode::{band_len, band_start, BandValues, BANDS, BAND_COUNT, MAX_BAND_LEN, MAX_FRAME_LEN};
use super::rate::{bits_for_index, index_for_bits, pulse_costs, pulse_count, BIT};
use super::tables::LOG_WIDTH;
use super::vectors::inner_product;
use super::vq::{energy_angle, renormalize};
use crate::math::exp2f;
use crate::range::{ilog, MAX_FRAME_BYTES};

/// The coefficients of a frame, for two channels.
pub(super) type Spectrum = [[f32; MAX_FRAME_LEN]; 2];
/// Which short blocks have something, for each band and channel.
pub(super) type CollapseMasks = [[u8; 2]; BAND_COUNT];

const HALF_SQRT: f32 = std::f32::consts::FRAC_1_SQRT_2;
/// Length of all the bands but the last.
const FOLD_LEN: usize = 78 << 3;

#[inline(always)]
pub(super) fn next_random(seed: u32) -> u32 {
    seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223)
}

#[inline(always)]
fn mul16(a: i32, b: i32) -> i32 {
    (16384 + i32::from(a as i16) * i32::from(b as i16)) >> 15
}

/// Cosine with integers, so that the encoder and the decoder agree.
fn exact_cos(x: i32) -> i32 {
    let x2 = (4096 + x * x) >> 13;
    1 + (32767 - x2) + mul16(x2, -7651 + mul16(x2, 8277 + mul16(-626, x2)))
}

fn exact_log2_tan(sin: i32, cos: i32) -> i32 {
    let log_cos = ilog(cos as u32);
    let log_sin = ilog(sin as u32);
    let cos = cos << (15 - log_cos);
    let sin = sin << (15 - log_sin);
    (log_sin - log_cos) * (1 << 11) + mul16(sin, mul16(sin, -2597) + 7932) - mul16(cos, mul16(cos, -2597) + 7932)
}

/// Integer square root.
fn sqrt(value: u32) -> u32 {
    let root = f64::from(value).sqrt() as u32;
    debug_assert!(root * root <= value);
    root
}

/// Gives the bands their energies.
pub(super) fn denormalize(
    x: &[f32; MAX_FRAME_LEN],
    out: &mut [f32],
    energies: &[f32; BAND_COUNT],
    start: usize,
    end: usize,
    log_blocks: usize,
    downsample: usize,
) {
    let from = band_start(start, log_blocks);
    out[..from].fill(0.0);
    for band in start..end {
        let energy = energies[band] + super::energy::MEANS[band];
        let gain = exp2f(if energy < 32.0 { energy } else { 32.0 });
        let coefficients = band_start(band, log_blocks)..band_start(band + 1, log_blocks);
        for (out, x) in out[coefficients.clone()].iter_mut().zip(&x[coefficients]) {
            *out = x * gain;
        }
    }
    let mut bound = band_start(end, log_blocks);
    if downsample != 1 {
        bound = bound.min(out.len() / downsample);
    }
    out[bound..].fill(0.0);
}

/// Puts noise in the short blocks that have nothing, if they had something in the previous frames.
pub(super) fn anti_collapse(
    x: &mut Spectrum,
    masks: &CollapseMasks,
    log_blocks: usize,
    channels: usize,
    bands: std::ops::Range<usize>,
    energies: &BandValues,
    previous: [&BandValues; 2],
    pulses: &[i32; BAND_COUNT],
    mut seed: u32,
    encode: bool,
) {
    let max = |a: f32, b: f32| if a > b { a } else { b };
    let min = |a: f32, b: f32| if a < b { a } else { b };
    for band in bands {
        let width = usize::from(BANDS[band + 1] - BANDS[band]);
        let depth = ((1 + pulses[band]) as u32 / width as u32) >> log_blocks;
        let threshold = 0.5 * exp2f(-0.125 * depth as f32);
        let scale = 1.0 / ((width << log_blocks) as f32).sqrt();
        for channel in 0..channels {
            let previous = previous.map(|energies| {
                if !encode && channels == 1 {
                    max(energies[0][band], energies[1][band])
                } else {
                    energies[channel][band]
                }
            });
            let difference = max(0.0, energies[channel][band] - min(previous[0], previous[1]));
            let mut r = 2.0 * exp2f(-difference);
            if log_blocks == 3 {
                r *= std::f32::consts::SQRT_2;
            }
            let r = min(threshold, r) * scale;
            let x = &mut x[channel][band_start(band, log_blocks)..band_start(band + 1, log_blocks)];
            let mut changed = false;
            for block in 0..1 << log_blocks {
                if masks[band][channel] & (1 << block) == 0 {
                    for x in x[block..].iter_mut().step_by(1 << log_blocks) {
                        seed = next_random(seed);
                        *x = if seed & 0x8000 != 0 { r } else { -r };
                    }
                    changed = true;
                }
            }
            if changed {
                renormalize(x, 1.0);
            }
        }
    }
}

/// Mixes both channels in `x`, for a decoder that gives them the same shape.
fn intensity_stereo(x: &mut [f32], y: &[f32], left: f32, right: f32) {
    const EPSILON: f32 = 1e-15;
    let norm = EPSILON + (EPSILON + left * left + right * right).sqrt();
    let (left, right) = (left / norm, right / norm);
    for (x, y) in x.iter_mut().zip(y) {
        *x = left * *x + right * y;
    }
}

/// Changes left and right to middle and side.
fn stereo_split(x: &mut [f32], y: &mut [f32]) {
    for (x, y) in x.iter_mut().zip(y) {
        let (left, right) = (HALF_SQRT * *x, HALF_SQRT * *y);
        *x = left + right;
        *y = right - left;
    }
}

/// Changes middle and side to left and right.
fn stereo_merge(x: &mut [f32], y: &mut [f32], middle: f32) {
    let product = middle * inner_product(y, x);
    let side = inner_product(y, y);
    let left_energy = middle * middle + side - 2.0 * product;
    let right_energy = middle * middle + side + 2.0 * product;
    if right_energy < 6e-4 || left_energy < 6e-4 {
        y.copy_from_slice(x);
        return;
    }
    let left_gain = 1.0 / left_energy.sqrt();
    let right_gain = 1.0 / right_energy.sqrt();
    for (x, y) in x.iter_mut().zip(y) {
        let (m, s) = (middle * *x, *y);
        *x = left_gain * (m - s);
        *y = right_gain * (m + s);
    }
}

/// Order of the blocks after a Hadamard transform, from the lowest frequency.
fn hadamard_order(stride: usize) -> &'static [usize] {
    match stride {
        2 => &[1, 0],
        4 => &[3, 0, 2, 1],
        8 => &[7, 0, 4, 3, 6, 1, 5, 2],
        16 => &[15, 0, 8, 7, 12, 3, 11, 4, 14, 1, 9, 6, 13, 2, 10, 5],
        _ => &[0],
    }
}

/// Puts together the coefficients of each block.
fn deinterleave(x: &mut [f32], stride: usize, hadamard: bool) {
    let mut copy = [0.0; MAX_BAND_LEN];
    let copy = &mut copy[..x.len()];
    copy.copy_from_slice(x);
    let block_len = x.len() / stride;
    for block in 0..stride {
        let to = if hadamard { hadamard_order(stride)[block] } else { block };
        for (x, copy) in x[to * block_len..][..block_len]
            .iter_mut()
            .zip(copy[block..].iter().step_by(stride))
        {
            *x = *copy;
        }
    }
}

fn interleave(x: &mut [f32], stride: usize, hadamard: bool) {
    let mut copy = [0.0; MAX_BAND_LEN];
    let copy = &mut copy[..x.len()];
    copy.copy_from_slice(x);
    let block_len = x.len() / stride;
    for block in 0..stride {
        let from = if hadamard { hadamard_order(stride)[block] } else { block };
        for (x, copy) in x[block..]
            .iter_mut()
            .step_by(stride)
            .zip(&copy[from * block_len..][..block_len])
        {
            *x = *copy;
        }
    }
}

/// One step of a Haar transform, for each of `stride` blocks.
pub(super) fn haar(x: &mut [f32], stride: usize) {
    for pair in x.chunks_exact_mut(2 * stride) {
        let (a, b) = pair.split_at_mut(stride);
        for (a, b) in a.iter_mut().zip(b) {
            let (x, y) = (HALF_SQRT * *a, HALF_SQRT * *b);
            *a = x + y;
            *b = x - y;
        }
    }
}

/// Number of steps of the angle between two halves.
fn angle_steps(len: i32, bits: i32, offset: i32, pulse_cap: i32, stereo: bool) -> i32 {
    const EXP2: [i32; 8] = [16384, 17866, 19483, 21247, 23170, 25267, 27554, 30048];
    let mut degrees = 2 * len - 1;
    if stereo && len == 2 {
        degrees -= 1;
    }
    let bits = ((bits + degrees * offset) / degrees)
        .min(bits - pulse_cap - 4 * BIT)
        .min(8 * BIT);
    if bits < BIT >> 1 {
        1
    } else {
        ((EXP2[(bits & 7) as usize] >> (14 - (bits >> 3))) + 1) >> 1 << 1
    }
}

/// How a band is split in two parts.
#[derive(Clone, Copy, Debug)]
struct Split {
    inverted: bool,
    /// Gains, out of 32768.
    middle: i32,
    side: i32,
    /// How many more bits the second part gets.
    delta: i32,
    angle: i32,
    /// The bits that the angle used.
    used: i32,
}

struct BandCoder<'a, C> {
    coder: &'a mut C,
    band: usize,
    /// First band where both channels have the same shape.
    intensity: usize,
    spread: Spread,
    time_change: i32,
    bits_left: i32,
    /// For the encoder: amplitudes of the bands.
    amplitudes: &'a BandValues,
    seed: u32,
    /// For the encoder: rounds the angle down if negative, and up if positive.
    angle_rounding: i32,
    no_inversion: bool,
    avoid_split_noise: bool,
    /// Whether the coefficients get the values of the decoder.
    resynth: bool,
}

impl<C: Coder> BandCoder<'_, C> {
    fn split(
        &mut self,
        x: &mut [f32],
        y: &mut [f32],
        bits: &mut i32,
        blocks: usize,
        old_blocks: usize,
        log_blocks: i32,
        stereo: bool,
        fill: &mut u32,
    ) -> Split {
        let len = x.len() as i32;
        let pulse_cap = i32::from(LOG_WIDTH[self.band]) + log_blocks * BIT;
        let offset = (pulse_cap >> 1) - if stereo && len == 2 { 16 } else { 4 };
        let steps = if stereo && self.band >= self.intensity {
            1
        } else {
            angle_steps(len, *bits, offset, pulse_cap, stereo)
        };
        let mut angle = if C::ENCODES { energy_angle(x, y, stereo) } else { 0 };
        let tell = self.coder.tell_frac();
        let mut inverted = false;
        if steps != 1 {
            if C::ENCODES {
                angle = self.quantize_angle(angle, steps, len, *bits, stereo);
            }
            angle = self.code_angle(angle, steps, len, old_blocks, stereo);
            angle = (angle * 16384) as u32 as i32 / steps;
            if C::ENCODES && stereo {
                if angle == 0 {
                    let [left, right] = self.amplitudes;
                    intensity_stereo(x, y, left[self.band], right[self.band]);
                } else {
                    stereo_split(x, y);
                }
            }
        } else if stereo {
            if C::ENCODES {
                inverted = angle > 8192 && !self.no_inversion;
                if inverted {
                    for y in y.iter_mut() {
                        *y = -*y;
                    }
                }
                let [left, right] = self.amplitudes;
                intensity_stereo(x, y, left[self.band], right[self.band]);
            }
            inverted = *bits > 2 * BIT && self.bits_left > 2 * BIT && self.coder.bit_logp(inverted, 2);
            inverted &= !self.no_inversion;
            angle = 0;
        }
        let used = self.coder.tell_frac() - tell;
        *bits -= used;
        let mask = (1 << blocks) - 1;
        let (middle, side, delta) = match angle {
            0 => {
                *fill &= mask;
                (32767, 0, -16384)
            }
            16384 => {
                *fill &= mask << blocks;
                (0, 32767, 16384)
            }
            _ => {
                let (middle, side) = (exact_cos(angle), exact_cos(16384 - angle));
                (middle, side, mul16((len - 1) << 7, exact_log2_tan(side, middle)))
            }
        };
        Split {
            inverted,
            middle,
            side,
            delta,
            angle,
            used,
        }
    }

    fn quantize_angle(&self, angle: i32, steps: i32, len: i32, bits: i32, stereo: bool) -> i32 {
        if !stereo || self.angle_rounding == 0 {
            let angle = (angle * steps + 8192) >> 14;
            if !stereo && self.avoid_split_noise && angle > 0 && angle < steps {
                // Without bits for one of the parts, it would get noise.
                let exact = angle * 16384 / steps;
                let delta = mul16(
                    (len - 1) << 7,
                    exact_log2_tan(exact_cos(16384 - exact), exact_cos(exact)),
                );
                if delta > bits {
                    return steps;
                } else if delta < -bits {
                    return 0;
                }
            }
            angle
        } else {
            let bias = if angle > 8192 { 32767 / steps } else { -32767 / steps };
            let down = ((angle * steps + bias) >> 14).max(0).min(steps - 1);
            if self.angle_rounding < 0 {
                down
            } else {
                down + 1
            }
        }
    }

    fn code_angle(&mut self, angle: i32, steps: i32, len: i32, old_blocks: usize, stereo: bool) -> i32 {
        let (angle, steps) = (angle as u32, steps as u32);
        let half = steps >> 1;
        let coded = if stereo && len > 2 {
            // The small angles are three times more likely.
            let split = (half + 1) * 3;
            self.coder.symbol(
                angle,
                split + half,
                |x| {
                    if x <= half {
                        (3 * x, 3 * (x + 1))
                    } else {
                        (x - 1 - half + split, x - half + split)
                    }
                },
                |f| if f < split { f / 3 } else { half + 1 + (f - split) },
            )
        } else if old_blocks > 1 || stereo {
            self.coder.uint(angle, steps + 1)
        } else {
            // A triangle
            let total = (half + 1) * (half + 1);
            self.coder.symbol(
                angle,
                total,
                |x| {
                    if x <= half {
                        let low = (x * (x + 1)) >> 1;
                        (low, low + x + 1)
                    } else {
                        let low = total - (((steps + 1 - x) * (steps + 2 - x)) >> 1);
                        (low, low + steps + 1 - x)
                    }
                },
                |f| {
                    if f < (half * (half + 1)) >> 1 {
                        (sqrt(8 * f + 1) - 1) >> 1
                    } else {
                        (2 * (steps + 1) - sqrt(8 * (total - f - 1) + 1)) >> 1
                    }
                },
            )
        };
        coded as i32
    }

    /// A band of one coefficient has only a sign.
    fn single(&mut self, x: &mut [f32]) {
        let mut negative = false;
        if self.bits_left >= BIT {
            negative = self.coder.bits(u32::from(x[0] < 0.0), 1) != 0;
            self.bits_left -= BIT;
        }
        if self.resynth {
            x[0] = if negative { -1.0 } else { 1.0 };
        }
    }

    /// `size` is 0 for half of a short block, then 1 more each time the length doubles.
    fn partition(
        &mut self,
        x: &mut [f32],
        mut bits: i32,
        blocks: usize,
        low_band: Option<&[f32]>,
        size: usize,
        gain: f32,
        mut fill: u32,
    ) -> u32 {
        let costs = pulse_costs(self.band, size);
        if size != 0 && bits > i32::from(costs[usize::from(costs[0])]) + 12 && x.len() > 2 {
            let half = x.len() / 2;
            let (x, y) = x.split_at_mut(half);
            let size = size - 1;
            let log_blocks = size as i32 - 1;
            if blocks == 1 {
                fill = (fill & 1) | (fill << 1);
            }
            let old_blocks = blocks;
            let blocks = (blocks + 1) >> 1;
            let split = self.split(x, y, &mut bits, blocks, old_blocks, log_blocks, false, &mut fill);
            let middle = 1.0 / 32768.0 * split.middle as f32;
            let side = 1.0 / 32768.0 * split.side as f32;
            let mut delta = split.delta;
            // Gives more bits to the part that comes first, because it hides what comes after.
            if old_blocks > 1 && split.angle & 0x3fff != 0 {
                if split.angle > 8192 {
                    delta -= delta >> (4 - log_blocks);
                } else {
                    delta = (delta + ((half as i32) << 3 >> (5 - log_blocks))).min(0);
                }
            }
            let mut x_bits = ((bits - delta) / 2).min(bits).max(0);
            let mut y_bits = bits - x_bits;
            self.bits_left -= split.used;
            let (x_low, y_low) = low_band.map_or((None, None), |low| (Some(&low[..half]), Some(&low[half..])));
            let before = self.bits_left;
            if x_bits >= y_bits {
                let mask = self.partition(x, x_bits, blocks, x_low, size, gain * middle, fill);
                let left = x_bits - (before - self.bits_left);
                if left > 3 * BIT && split.angle != 0 {
                    y_bits += left - 3 * BIT;
                }
                mask | self.partition(y, y_bits, blocks, y_low, size, gain * side, fill >> blocks) << (old_blocks >> 1)
            } else {
                let mask =
                    self.partition(y, y_bits, blocks, y_low, size, gain * side, fill >> blocks) << (old_blocks >> 1);
                let left = y_bits - (before - self.bits_left);
                if left > 3 * BIT && split.angle != 16384 {
                    x_bits += left - 3 * BIT;
                }
                mask | self.partition(x, x_bits, blocks, x_low, size, gain * middle, fill)
            }
        } else {
            let mut index = index_for_bits(costs, bits);
            let mut used = bits_for_index(costs, index);
            self.bits_left -= used;
            while self.bits_left < 0 && index > 0 {
                self.bits_left += used;
                index -= 1;
                used = bits_for_index(costs, index);
                self.bits_left -= used;
            }
            if index != 0 {
                self.coder
                    .pulses(x, pulse_count(index), self.spread, blocks, gain, self.resynth)
            } else if self.resynth {
                self.fill(x, blocks, low_band, gain, fill)
            } else {
                0
            }
        }
    }

    /// Fills a part that has no pulses.
    fn fill(&mut self, x: &mut [f32], blocks: usize, low_band: Option<&[f32]>, gain: f32, fill: u32) -> u32 {
        let mask = (1 << blocks) - 1;
        let fill = fill & mask;
        if fill == 0 {
            x.fill(0.0);
            return 0;
        }
        let mut seed = self.seed;
        let filled = if let Some(low_band) = low_band {
            for (x, low) in x.iter_mut().zip(low_band) {
                seed = next_random(seed);
                *x = low + if seed & 0x8000 != 0 { 1.0 / 256.0 } else { -1.0 / 256.0 };
            }
            fill
        } else {
            for x in x.iter_mut() {
                seed = next_random(seed);
                *x = (seed as i32 >> 20) as f32;
            }
            mask
        };
        self.seed = seed;
        renormalize(x, gain);
        filled
    }

    /// Codes a band of one channel. `low_band` is a lower band to copy when there are no pulses, and `out` gets the
    /// band for higher ones.
    fn mono(
        &mut self,
        x: &mut [f32],
        bits: i32,
        blocks: usize,
        mut low_band: Option<&mut [f32]>,
        log_blocks: usize,
        out: Option<&mut [f32]>,
        gain: f32,
        mut fill: u32,
    ) -> u32 {
        const INTERLEAVE: [u32; 16] = [0, 1, 1, 1, 2, 3, 3, 3, 2, 3, 3, 3, 2, 3, 3, 3];
        const DEINTERLEAVE: [u32; 16] = [
            0x00, 0x03, 0x0C, 0x0F, 0x30, 0x33, 0x3C, 0x3F, 0xC0, 0xC3, 0xCC, 0xCF, 0xF0, 0xF3, 0xFC, 0xFF,
        ];
        let len = x.len();
        if len == 1 {
            self.single(x);
            if let Some(out) = out {
                out[0] = x[0];
            }
            return 1;
        }
        let long_blocks = blocks == 1;
        let mut time_change = self.time_change;
        let mut blocks = blocks;
        let mut block_len = len / blocks;
        let recombine = time_change.max(0) as usize;
        for step in 0..recombine {
            if C::ENCODES {
                haar(x, 1 << step);
            }
            if let Some(low) = &mut low_band {
                haar(low, 1 << step);
            }
            fill = INTERLEAVE[(fill & 0xf) as usize] | INTERLEAVE[(fill >> 4 & 0xf) as usize] << 2;
        }
        blocks >>= recombine;
        block_len <<= recombine;
        let mut divisions = 0;
        while block_len & 1 == 0 && time_change < 0 {
            if C::ENCODES {
                haar(x, blocks);
            }
            if let Some(low) = &mut low_band {
                haar(low, blocks);
            }
            fill |= fill << blocks;
            blocks <<= 1;
            block_len >>= 1;
            divisions += 1;
            time_change += 1;
        }
        if blocks > 1 {
            if C::ENCODES {
                deinterleave(x, blocks << recombine, long_blocks);
            }
            if let Some(low) = &mut low_band {
                deinterleave(low, blocks << recombine, long_blocks);
            }
        }
        let mut mask = self.partition(x, bits, blocks, low_band.as_deref(), log_blocks + 1, gain, fill);
        if self.resynth {
            if blocks > 1 {
                interleave(x, blocks << recombine, long_blocks);
            }
            for _ in 0..divisions {
                blocks >>= 1;
                mask |= mask >> blocks;
                haar(x, blocks);
            }
            for step in 0..recombine {
                mask = DEINTERLEAVE[(mask & 0xf) as usize];
                haar(x, 1 << step);
            }
            blocks <<= recombine;
            if let Some(out) = out {
                let scale = (len as f32).sqrt();
                for (out, x) in out.iter_mut().zip(&*x) {
                    *out = scale * x;
                }
            }
            mask &= (1 << blocks) - 1;
        }
        mask
    }

    /// Codes a band of two channels that share bits.
    fn stereo(
        &mut self,
        x: &mut [f32],
        y: &mut [f32],
        mut bits: i32,
        blocks: usize,
        low_band: Option<&mut [f32]>,
        log_blocks: usize,
        out: Option<&mut [f32]>,
        mut fill: u32,
    ) -> u32 {
        const MIN_AMPLITUDE: f32 = 1e-10;
        let len = x.len();
        if len == 1 {
            self.single(x);
            self.single(y);
            if let Some(out) = out {
                out[0] = x[0];
            }
            return 1;
        }
        let original_fill = fill;
        if C::ENCODES {
            let [left, right] = [self.amplitudes[0][self.band], self.amplitudes[1][self.band]];
            if left < MIN_AMPLITUDE || right < MIN_AMPLITUDE {
                if left > right {
                    y.copy_from_slice(x);
                } else {
                    x.copy_from_slice(y);
                }
            }
        }
        let split = self.split(x, y, &mut bits, blocks, blocks, log_blocks as i32, true, &mut fill);
        let middle = 1.0 / 32768.0 * split.middle as f32;
        let side = 1.0 / 32768.0 * split.side as f32;
        let mask;
        if len == 2 {
            // The side is orthogonal to the middle, so it only needs a sign.
            let side_bits = if split.angle != 0 && split.angle != 16384 {
                BIT
            } else {
                0
            };
            self.bits_left -= split.used + side_bits;
            let (x2, y2) = if split.angle > 8192 {
                (&mut *y, &mut *x)
            } else {
                (&mut *x, &mut *y)
            };
            let mut negative = false;
            if side_bits != 0 {
                let value = C::ENCODES && x2[0] * y2[1] - x2[1] * y2[0] < 0.0;
                negative = self.coder.bits(u32::from(value), 1) != 0;
            }
            let sign = if negative { -1.0 } else { 1.0 };
            mask = self.mono(
                x2,
                bits - side_bits,
                blocks,
                low_band,
                log_blocks,
                out,
                1.0,
                original_fill,
            );
            y2[0] = -sign * x2[1];
            y2[1] = sign * x2[0];
            if self.resynth {
                for (x, y) in x.iter_mut().zip(y.iter_mut()) {
                    let (m, s) = (middle * *x, side * *y);
                    *x = m - s;
                    *y = m + s;
                }
            }
        } else {
            let mut x_bits = ((bits - split.delta) / 2).min(bits).max(0);
            let mut y_bits = bits - x_bits;
            self.bits_left -= split.used;
            let before = self.bits_left;
            if x_bits >= y_bits {
                let x_mask = self.mono(x, x_bits, blocks, low_band, log_blocks, out, 1.0, fill);
                let left = x_bits - (before - self.bits_left);
                if left > 3 * BIT && split.angle != 0 {
                    y_bits += left - 3 * BIT;
                }
                mask = x_mask | self.mono(y, y_bits, blocks, None, log_blocks, None, side, fill >> blocks);
            } else {
                let y_mask = self.mono(y, y_bits, blocks, None, log_blocks, None, side, fill >> blocks);
                let left = y_bits - (before - self.bits_left);
                if left > 3 * BIT && split.angle != 16384 {
                    x_bits += left - 3 * BIT;
                }
                mask = y_mask | self.mono(x, x_bits, blocks, low_band, log_blocks, out, 1.0, fill);
            }
        }
        if self.resynth {
            if len != 2 {
                stereo_merge(x, y, middle);
            }
            if split.inverted {
                for y in y {
                    *y = -*y;
                }
            }
        }
        mask
    }
}

/// What [`code`] needs to know about the frame.
#[derive(Clone, Copy, Debug)]
pub(super) struct FrameBands<'a> {
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) channels: usize,
    pub(super) log_blocks: usize,
    pub(super) transient: bool,
    pub(super) spread: Spread,
    pub(super) allocation: &'a super::rate::Allocation,
    /// Changes of the time resolution of the bands.
    pub(super) time_changes: &'a [i32; BAND_COUNT],
    /// Bits of the frame, in 1/8 of a bit.
    pub(super) total_bits: i32,
    pub(super) no_inversion: bool,
    /// For the encoder: amplitudes of the bands.
    pub(super) amplitudes: &'a BandValues,
    /// For the encoder: tries two angles for each band.
    pub(super) search_angles: bool,
}

/// Codes the shapes of all the bands.
pub(super) fn code<C: Coder>(frame: &FrameBands<'_>, x: &mut Spectrum, seed: &mut u32, coder: &mut C) -> CollapseMasks {
    let &FrameBands {
        start,
        end,
        channels,
        log_blocks,
        allocation,
        ..
    } = frame;
    let search_angles = C::ENCODES && channels == 2 && !allocation.dual_stereo && frame.search_angles;
    let resynth = !C::ENCODES || search_angles;
    let blocks = if frame.transient { 1 << log_blocks } else { 1 };
    let offset = band_start(start, log_blocks);
    // The bands that can be copied to higher ones.
    let mut folds = [[0.0f32; FOLD_LEN]; 2];
    let mut masks = [[0; 2]; BAND_COUNT];
    let mut dual_stereo = allocation.dual_stereo;
    let mut balance = allocation.balance;
    let mut fold_band = 0;
    let mut update_fold = true;
    let mut ctx = BandCoder {
        coder,
        band: start,
        intensity: allocation.intensity,
        spread: frame.spread,
        time_change: 0,
        bits_left: 0,
        amplitudes: frame.amplitudes,
        seed: *seed,
        angle_rounding: 0,
        no_inversion: frame.no_inversion,
        avoid_split_noise: blocks > 1,
        resynth,
    };
    let [x, y] = x;
    for band in start..end {
        let last = band == end - 1;
        let len = band_len(band, log_blocks);
        let from = band_start(band, log_blocks);
        let (x, y) = (&mut x[from..from + len], &mut y[from..from + len]);
        ctx.band = band;
        ctx.time_change = frame.time_changes[band];
        let tell = ctx.coder.tell_frac();
        if band != start {
            balance -= tell;
        }
        let bits_left = frame.total_bits - tell - 1;
        ctx.bits_left = bits_left;
        let bits = if band < allocation.coded_bands {
            let share = balance / (allocation.coded_bands - band).min(3) as i32;
            (allocation.shape[band] + share).min(bits_left + 1).min(16383).max(0)
        } else {
            0
        };
        if resynth && (from >= offset + len || band == start + 1) && (update_fold || fold_band == 0) {
            fold_band = band;
        }
        if band == start + 1 {
            prepare_hybrid_fold(&mut folds, start, log_blocks, dual_stereo);
        }
        let mut fold = None;
        let mut fill = [(1 << blocks) - 1; 2];
        if fold_band != 0 && (frame.spread != Spread::Aggressive || blocks > 1 || ctx.time_change < 0) {
            let fold_from = band_start(fold_band, log_blocks).saturating_sub(offset + len);
            fold = Some(fold_from);
            let mut first = fold_band - 1;
            while band_start(first, log_blocks) > fold_from + offset {
                first -= 1;
            }
            let mut after = fold_band;
            while after < band && band_start(after, log_blocks) < fold_from + offset + len {
                after += 1;
            }
            fill = [0; 2];
            for masks in &masks[first..after.max(first + 1)] {
                fill[0] |= u32::from(masks[0]);
                fill[1] |= u32::from(masks[1]);
            }
        }
        if dual_stereo && band == allocation.intensity {
            dual_stereo = false;
            if resynth {
                let [first, second] = &mut folds;
                for (first, second) in first.iter_mut().zip(second).take(from - offset) {
                    *first = 0.5 * (*first + *second);
                }
            }
        }
        // A copy, because the changes of the time resolution also apply to the lower band.
        let copy_low = |folds: &[f32; FOLD_LEN]| {
            fold.map(|fold| {
                let mut low = [0.0; MAX_BAND_LEN];
                low[..len].copy_from_slice(&folds[fold..fold + len]);
                low
            })
        };
        let out = from - offset..from - offset + if last { 0 } else { len };
        macro_rules! low {
            ($low:ident) => {
                $low.as_mut().map(|low| &mut low[..len])
            };
        }
        macro_rules! out {
            ($channel:expr) => {
                if last {
                    None
                } else {
                    Some(&mut folds[$channel][out.clone()])
                }
            };
        }
        let coded = if dual_stereo {
            let mut low = copy_low(&folds[0]);
            let x_mask = ctx.mono(x, bits / 2, blocks, low!(low), log_blocks, out!(0), 1.0, fill[0]);
            let mut low = copy_low(&folds[1]);
            let y_mask = ctx.mono(y, bits / 2, blocks, low!(low), log_blocks, out!(1), 1.0, fill[1]);
            [x_mask, y_mask]
        } else if channels == 1 {
            let mut low = copy_low(&folds[0]);
            [ctx.mono(x, bits, blocks, low!(low), log_blocks, out!(0), 1.0, fill[0] | fill[1]); 2]
        } else if search_angles && band < allocation.intensity {
            let fill = fill[0] | fill[1];
            let weights = channel_weights(frame.amplitudes[0][band], frame.amplitudes[1][band]);
            let state = ctx.coder.state();
            let (seed, bits_left) = (ctx.seed, ctx.bits_left);
            let mut original = [[0.0f32; MAX_BAND_LEN]; 2];
            original[0][..len].copy_from_slice(x);
            original[1][..len].copy_from_slice(y);
            let likeness = |x: &[f32], y: &[f32]| {
                weights[0] * inner_product(&original[0][..len], x) + weights[1] * inner_product(&original[1][..len], y)
            };

            ctx.angle_rounding = -1;
            let mut low = copy_low(&folds[0]);
            let mask1 = ctx.stereo(x, y, bits, blocks, low!(low), log_blocks, out!(0), fill);
            let likeness1 = likeness(x, y);
            let state1 = ctx.coder.state();
            let (seed1, bits_left1) = (ctx.seed, ctx.bits_left);
            let mut result1 = [[0.0f32; MAX_BAND_LEN]; 3];
            result1[0][..len].copy_from_slice(x);
            result1[1][..len].copy_from_slice(y);
            result1[2][..out.len()].copy_from_slice(&folds[0][out.clone()]);
            let mut bytes1 = [0; MAX_FRAME_BYTES];
            let bytes = ctx.coder.bytes_after(state);
            bytes1[..bytes.len()].copy_from_slice(bytes);

            ctx.coder.restore(state);
            ctx.seed = seed;
            ctx.bits_left = bits_left;
            x.copy_from_slice(&original[0][..len]);
            y.copy_from_slice(&original[1][..len]);
            if band == start + 1 {
                prepare_hybrid_fold(&mut folds, start, log_blocks, dual_stereo);
            }
            ctx.angle_rounding = 1;
            let mut low = copy_low(&folds[0]);
            let mask2 = ctx.stereo(x, y, bits, blocks, low!(low), log_blocks, out!(0), fill);
            if likeness1 >= likeness(x, y) {
                ctx.coder.restore(state1);
                ctx.seed = seed1;
                ctx.bits_left = bits_left1;
                x.copy_from_slice(&result1[0][..len]);
                y.copy_from_slice(&result1[1][..len]);
                folds[0][out.clone()].copy_from_slice(&result1[2][..out.len()]);
                let bytes = ctx.coder.bytes_after(state);
                bytes.copy_from_slice(&bytes1[..bytes.len()]);
                [mask1; 2]
            } else {
                [mask2; 2]
            }
        } else {
            ctx.angle_rounding = 0;
            let mut low = copy_low(&folds[0]);
            [ctx.stereo(x, y, bits, blocks, low!(low), log_blocks, out!(0), fill[0] | fill[1]); 2]
        };
        masks[band] = coded.map(|mask| mask as u8);
        balance += allocation.shape[band] + tell;
        update_fold = bits > (len as i32) << 3;
        ctx.avoid_split_noise = false;
    }
    *seed = ctx.seed;
    masks
}

/// Makes the first band long enough to be copied to the second one, which is wider in hybrid frames.
fn prepare_hybrid_fold(folds: &mut [[f32; FOLD_LEN]; 2], start: usize, log_blocks: usize, dual_stereo: bool) {
    let first = band_len(start, log_blocks);
    let second = band_len(start + 1, log_blocks);
    for folds in folds.iter_mut().take(if dual_stereo { 2 } else { 1 }) {
        folds.copy_within(2 * first - second..first, first);
    }
}

fn channel_weights(left: f32, right: f32) -> [f32; 2] {
    let min = if left < right { left } else { right };
    [left + min / 3.0, right + min / 3.0]
}

/// The amplitude of each band.
pub(super) fn amplitudes(spectrum: &Spectrum, end: usize, channels: usize, log_blocks: usize) -> BandValues {
    let mut amplitudes = [[0.0; BAND_COUNT]; 2];
    for (amplitudes, spectrum) in amplitudes.iter_mut().zip(spectrum).take(channels) {
        for (band, amplitude) in amplitudes.iter_mut().enumerate().take(end) {
            let x = &spectrum[band_start(band, log_blocks)..band_start(band + 1, log_blocks)];
            *amplitude = (1e-27 + inner_product(x, x)).sqrt();
        }
    }
    amplitudes
}

/// Gives each band an energy of 1.
pub(super) fn normalize(
    spectrum: &mut Spectrum,
    amplitudes: &BandValues,
    end: usize,
    channels: usize,
    log_blocks: usize,
) {
    for (spectrum, amplitudes) in spectrum.iter_mut().zip(amplitudes).take(channels) {
        for (band, amplitude) in amplitudes.iter().enumerate().take(end) {
            let gain = 1.0 / (1e-27 + amplitude);
            for x in &mut spectrum[band_start(band, log_blocks)..band_start(band + 1, log_blocks)] {
                *x *= gain;
            }
        }
    }
}
