//! Coding of the energies of the bands, in units of 6 dB.

use super::mode::{BandValues, BAND_COUNT};
use super::rate::MAX_FINE_BITS;
use super::tables::ENERGY_MODEL;
use crate::range::{RangeDecoder, RangeEncoder};

/// Mean energies, which are taken away before coding.
pub(super) static MEANS: [f32; BAND_COUNT] = [
    6.4375, 6.25, 5.75, 5.3125, 5.0625, 4.8125, 4.5, 4.375, 4.875, 4.6875, 4.5625, 4.4375, 4.875, 4.625, 4.3125, 4.5,
    4.375, 4.625, 4.75, 4.4375, 3.75,
];
/// How much the energy of the previous frame predicts the next one, for each frame length.
const PREDICTION: [f32; 4] = [
    29440.0 / 32768.0,
    26112.0 / 32768.0,
    21248.0 / 32768.0,
    16384.0 / 32768.0,
];
/// How much the previous bands predict the next one, for each frame length.
const BAND_DECAY: [f32; 4] = [
    30147.0 / 32768.0,
    22282.0 / 32768.0,
    12124.0 / 32768.0,
    6554.0 / 32768.0,
];
const BAND_DECAY_INTRA: f32 = 4915.0 / 32768.0;
const SMALL_ICDF: [u8; 3] = [2, 1, 0];

/// Number of values on each side that have at least the smallest probability of the Laplace distribution.
const LAPLACE_MIN_COUNT: u32 = 16;

fn laplace_second_frequency(first: u32, decay: u32) -> u32 {
    ((32768 - 2 * LAPLACE_MIN_COUNT - first) * (16384 - decay)) >> 15
}

fn decode_laplace(range: &mut RangeDecoder<'_>, mut frequency: u32, decay: u32) -> i32 {
    let mut value = 0;
    let mut low = 0;
    let target = range.decode_bin(15);
    if target >= frequency {
        value = 1;
        low = frequency;
        frequency = laplace_second_frequency(frequency, decay) + 1;
        while frequency > 1 && target >= low + 2 * frequency {
            frequency *= 2;
            low += frequency;
            frequency = (((frequency - 2) * decay) >> 15) + 1;
            value += 1;
        }
        if frequency <= 1 {
            let more = (target - low) >> 1;
            value += more as i32;
            low += 2 * more;
        }
        if target < low + frequency {
            value = -value;
        } else {
            low += frequency;
        }
    }
    range.update(low, (low + frequency).min(32768), 32768);
    value
}

/// Writes `value`, or the closest one that has a code. Returns it.
fn encode_laplace(range: &mut RangeEncoder, value: i32, mut frequency: u32, decay: u32) -> i32 {
    let mut written = value;
    let mut low = 0;
    if value != 0 {
        let negative = value < 0;
        let magnitude = value.abs();
        low = frequency;
        frequency = laplace_second_frequency(frequency, decay);
        let mut i = 1;
        while frequency > 0 && i < magnitude {
            frequency *= 2;
            low += frequency + 2;
            frequency = (frequency * decay) >> 15;
            i += 1;
        }
        if frequency == 0 {
            let max = (32768 - low as i32 + i32::from(negative)) >> 1;
            let more = (magnitude - i).min(max - 1);
            low = (low as i32 + 2 * more + 1 - i32::from(negative)) as u32;
            frequency = (32768 - low).min(1);
            written = if negative { -(i + more) } else { i + more };
        } else {
            frequency += 1;
            if !negative {
                low += frequency;
            }
        }
    }
    range.encode_bin(low, low + frequency, 15);
    written
}

pub(super) fn decode_coarse(
    energies: &mut BandValues,
    start: usize,
    end: usize,
    intra: bool,
    channels: usize,
    log_blocks: usize,
    range: &mut RangeDecoder<'_>,
) {
    let model = &ENERGY_MODEL[log_blocks][usize::from(intra)];
    let (prediction, decay) = if intra {
        (0.0, BAND_DECAY_INTRA)
    } else {
        (PREDICTION[log_blocks], BAND_DECAY[log_blocks])
    };
    let budget = range.len() as i32 * 8;
    let mut previous = [0.0f32; 2];
    for band in start..end {
        for (energies, previous) in energies.iter_mut().zip(&mut previous).take(channels) {
            let left = budget - range.tell();
            let step = if left >= 15 {
                let i = 2 * band.min(20);
                decode_laplace(range, u32::from(model[i]) << 7, u32::from(model[i + 1]) << 6)
            } else if left >= 2 {
                let symbol = range.icdf(&SMALL_ICDF, 2) as i32;
                (symbol >> 1) ^ -(symbol & 1)
            } else if left >= 1 {
                -i32::from(range.bit_logp(1))
            } else {
                -1
            };
            let step = step as f32;
            let old = max(-9.0, energies[band]);
            energies[band] = prediction * old + *previous + step;
            *previous = *previous + step - decay * step;
        }
    }
}

fn max(a: f32, b: f32) -> f32 {
    if a > b {
        a
    } else {
        b
    }
}

pub(super) fn decode_fine(
    energies: &mut BandValues,
    start: usize,
    end: usize,
    fine_bits: &[i32; BAND_COUNT],
    channels: usize,
    range: &mut RangeDecoder<'_>,
) {
    for band in start..end {
        let bits = fine_bits[band];
        if bits <= 0 || range.tell() + channels as i32 * bits > range.len() as i32 * 8 {
            continue;
        }
        for energies in energies.iter_mut().take(channels) {
            let q = range.bits(bits as u32);
            energies[band] += (q as f32 + 0.5) * (1 << (14 - bits)) as f32 * (1.0 / 16384.0) - 0.5;
        }
    }
}

/// Uses the bits that remain at the end of the frame.
pub(super) fn decode_final(
    energies: &mut BandValues,
    start: usize,
    end: usize,
    fine_bits: &[i32; BAND_COUNT],
    low_priority: &[bool; BAND_COUNT],
    mut bits_left: i32,
    channels: usize,
    range: &mut RangeDecoder<'_>,
) {
    for priority in [false, true] {
        for band in start..end {
            if bits_left < channels as i32 {
                break;
            }
            if fine_bits[band] >= MAX_FINE_BITS || low_priority[band] != priority {
                continue;
            }
            for energies in energies.iter_mut().take(channels) {
                let q = range.bits(1);
                energies[band] += (q as f32 - 0.5) * (1 << (14 - fine_bits[band] - 1)) as f32 * (1.0 / 16384.0);
                bits_left -= 1;
            }
        }
    }
}

/// How far the energies are from those of the previous frame.
fn distortion(energies: &BandValues, old: &BandValues, start: usize, end: usize, channels: usize) -> f32 {
    let mut sum = 0.0;
    for (energies, old) in energies.iter().zip(old).take(channels) {
        for (a, b) in energies[start..end].iter().zip(&old[start..end]) {
            let d = a - b;
            sum += d * d;
        }
    }
    if sum < 200.0 {
        sum
    } else {
        200.0
    }
}

/// What the coding of the coarse energies needs to know about the frame.
#[derive(Clone, Copy, Debug)]
pub(super) struct CoarseSettings {
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) effective_end: usize,
    /// Bits of the frame.
    pub(super) budget: u32,
    pub(super) channels: usize,
    pub(super) log_blocks: usize,
    pub(super) available_bytes: i32,
    pub(super) force_intra: bool,
    /// Tries with and without prediction.
    pub(super) two_pass: bool,
    pub(super) loss_rate: i32,
    pub(super) low_frequency_effects: bool,
}

/// Writes the energies in steps of 6 dB. `old` becomes what the decoder gets, and `error` what is missing.
pub(super) fn encode_coarse(
    energies: &BandValues,
    old: &mut BandValues,
    error: &mut BandValues,
    delayed_intra: &mut f32,
    settings: &CoarseSettings,
    range: &mut RangeEncoder,
) {
    let &CoarseSettings {
        start,
        end,
        budget,
        channels,
        log_blocks,
        available_bytes,
        mut two_pass,
        ..
    } = settings;
    let bands = (end - start) as i32;
    let channel_count = channels as i32;
    let mut intra = settings.force_intra
        || (!two_pass
            && *delayed_intra > (2 * channel_count * bands) as f32
            && available_bytes > bands * channel_count);
    let intra_bias = (budget as f32 * *delayed_intra * settings.loss_rate as f32 / (channel_count * 512) as f32) as i32;
    let new_distortion = distortion(energies, old, start, settings.effective_end, channels);
    if range.tell() as u32 + 3 > budget {
        two_pass = false;
        intra = false;
    }
    let mut max_decay = 16.0;
    if bands > 10 {
        max_decay = f32::min(max_decay, 0.125 * available_bytes as f32);
    }
    if settings.low_frequency_effects {
        max_decay = 3.0;
    }

    let start_state = range.state();
    let mut old_intra = *old;
    let mut error_intra = *error;
    let mut badness_intra = 0;
    if two_pass || intra {
        badness_intra = encode_coarse_with(
            energies,
            &mut old_intra,
            &mut error_intra,
            true,
            max_decay,
            settings,
            range,
        );
    }
    if intra {
        *old = old_intra;
        *error = error_intra;
    } else {
        let bits_intra = range.tell_frac() as i32;
        let intra_state = range.state();
        let bytes = start_state.range_bytes()..intra_state.range_bytes();
        let mut intra_bytes = [0; crate::range::MAX_FRAME_BYTES];
        intra_bytes[bytes.clone()].copy_from_slice(&range.data()[bytes.clone()]);
        range.restore(start_state);
        let badness = encode_coarse_with(energies, old, error, false, max_decay, settings, range);
        if two_pass
            && (badness_intra < badness
                || (badness_intra == badness && range.tell_frac() as i32 + intra_bias > bits_intra))
        {
            range.restore(intra_state);
            range.data_mut()[bytes.clone()].copy_from_slice(&intra_bytes[bytes]);
            *old = old_intra;
            *error = error_intra;
            intra = true;
        }
    }
    *delayed_intra = if intra {
        new_distortion
    } else {
        PREDICTION[log_blocks] * PREDICTION[log_blocks] * *delayed_intra + new_distortion
    };
}

/// Returns how many steps could not be written because the frame is too short.
fn encode_coarse_with(
    energies: &BandValues,
    old: &mut BandValues,
    error: &mut BandValues,
    intra: bool,
    max_decay: f32,
    settings: &CoarseSettings,
    range: &mut RangeEncoder,
) -> i32 {
    let &CoarseSettings {
        start,
        end,
        channels,
        log_blocks,
        ..
    } = settings;
    let budget = settings.budget as i32;
    let model = &ENERGY_MODEL[log_blocks][usize::from(intra)];
    let mut badness = 0;
    let mut previous = [0.0f32; 2];
    if range.tell() + 3 <= budget {
        range.bit_logp(intra, 3);
    }
    let (prediction, decay) = if intra {
        (0.0, BAND_DECAY_INTRA)
    } else {
        (PREDICTION[log_blocks], BAND_DECAY[log_blocks])
    };
    for band in start..end {
        for channel in 0..channels {
            let x = energies[channel][band];
            let old_energy = max(-9.0, old[channel][band]);
            let f = x - prediction * old_energy - previous[channel];
            let mut q = (0.5 + f).floor() as i32;
            let decay_bound = max(-28.0, old[channel][band]) - max_decay;
            // Prevents the energy from going down too quickly.
            if q < 0 && x < decay_bound {
                q = (q + (decay_bound - x) as i32).min(0);
            }
            let wanted = q;
            let tell = range.tell();
            let bits_left = budget - tell - 3 * (channels * (end - band)) as i32;
            if band != start && bits_left < 30 {
                if bits_left < 24 {
                    q = q.min(1);
                }
                if bits_left < 16 {
                    q = q.max(-1);
                }
            }
            if settings.low_frequency_effects && band >= 2 {
                q = q.min(0);
            }
            if budget - tell >= 15 {
                let i = 2 * band.min(20);
                q = encode_laplace(range, q, u32::from(model[i]) << 7, u32::from(model[i + 1]) << 6);
            } else if budget - tell >= 2 {
                q = q.clamp(-1, 1);
                range.icdf(((2 * q) ^ -i32::from(q < 0)) as usize, &SMALL_ICDF, 2);
            } else if budget - tell >= 1 {
                q = q.min(0);
                range.bit_logp(q != 0, 1);
            } else {
                q = -1;
            }
            error[channel][band] = f - q as f32;
            badness += (wanted - q).abs();
            let step = q as f32;
            old[channel][band] = prediction * old_energy + previous[channel] + step;
            previous[channel] = previous[channel] + step - decay * step;
        }
    }
    if settings.low_frequency_effects {
        0
    } else {
        badness
    }
}

pub(super) fn encode_fine(
    old: &mut BandValues,
    error: &mut BandValues,
    start: usize,
    end: usize,
    fine_bits: &[i32; BAND_COUNT],
    channels: usize,
    range: &mut RangeEncoder,
) {
    for band in start..end {
        let bits = fine_bits[band];
        if bits <= 0 || range.tell() + channels as i32 * bits > range.len() as i32 * 8 {
            continue;
        }
        let steps = 1 << bits;
        for (old, error) in old.iter_mut().zip(error.iter_mut()).take(channels) {
            let q = (((error[band] + 0.5) * steps as f32).floor() as i32).clamp(0, steps - 1);
            range.bits(q as u32, bits as u32);
            let offset = (q as f32 + 0.5) * (1 << (14 - bits)) as f32 * (1.0 / 16384.0) - 0.5;
            old[band] += offset;
            error[band] -= offset;
        }
    }
}

/// Uses the bits that remain at the end of the frame.
pub(super) fn encode_final(
    old: &mut BandValues,
    error: &mut BandValues,
    start: usize,
    end: usize,
    fine_bits: &[i32; BAND_COUNT],
    low_priority: &[bool; BAND_COUNT],
    mut bits_left: i32,
    channels: usize,
    range: &mut RangeEncoder,
) {
    for priority in [false, true] {
        for band in start..end {
            if bits_left < channels as i32 {
                break;
            }
            if fine_bits[band] >= MAX_FINE_BITS || low_priority[band] != priority {
                continue;
            }
            for (old, error) in old.iter_mut().zip(error.iter_mut()).take(channels) {
                let q = if error[band] < 0.0 { 0 } else { 1 };
                range.bits(q, 1);
                let offset = (q as f32 - 0.5) * (1 << (14 - fine_bits[band] - 1)) as f32 * (1.0 / 16384.0);
                old[band] += offset;
                error[band] -= offset;
                bits_left -= 1;
            }
        }
    }
}

/// Energies from amplitudes.
pub(super) fn from_amplitudes(
    amplitudes: &BandValues,
    effective_end: usize,
    end: usize,
    channels: usize,
) -> BandValues {
    let mut energies = [[0.0; BAND_COUNT]; 2];
    for (energies, amplitudes) in energies.iter_mut().zip(amplitudes).take(channels) {
        for band in 0..effective_end {
            energies[band] = crate::math::log2f(amplitudes[band]) - MEANS[band];
        }
        energies[effective_end..end].fill(-14.0);
    }
    energies
}
