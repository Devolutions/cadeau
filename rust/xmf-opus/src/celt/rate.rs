//! How the bits of a frame are shared between the bands.

use super::coder::Coder;
use super::mode::{band_len, BANDS, BAND_COUNT};
use super::tables::{ALLOCATION, LOG_WIDTH, PULSE_BITS, PULSE_BITS_INDEX, PULSE_CAPS};
use crate::range::BITRES;

/// The most bits for the fine energy of a band.
pub(super) const MAX_FINE_BITS: i32 = 8;
const FINE_OFFSET: i32 = 21;
/// One bit, in the units of the range coder.
pub(super) const BIT: i32 = 1 << BITRES;
/// Number of rows of [`ALLOCATION`].
const QUALITIES: usize = 11;
/// Number of steps between two rows of [`ALLOCATION`], as a power of two.
const STEPS: usize = 6;
/// About `8 * log2(n)`
const LOG2_FRACTIONS: [u8; 24] = [
    0, 8, 13, 16, 19, 21, 23, 24, 26, 27, 28, 29, 30, 31, 32, 32, 33, 34, 34, 35, 36, 36, 37, 37,
];

/// The number of pulses of an index in the cost tables.
#[inline]
pub(super) fn pulse_count(index: usize) -> usize {
    if index < 8 {
        index
    } else {
        (8 + (index & 7)) << ((index >> 3) - 1)
    }
}

/// The costs of the pulses of a band. `size` is 0 for half of a short block, then 1 more each time the length doubles.
#[inline]
pub(super) fn pulse_costs(band: usize, size: usize) -> &'static [u8] {
    &PULSE_BITS[PULSE_BITS_INDEX[size * BAND_COUNT + band] as usize..]
}

/// The index whose cost is the closest to `bits`.
#[inline]
pub(super) fn index_for_bits(costs: &[u8], bits: i32) -> usize {
    let bits = bits - 1;
    let cost = |index: usize| i32::from(costs[index]);
    let mut low = 0;
    let mut high = usize::from(costs[0]);
    for _ in 0..6 {
        let middle = (low + high + 1) >> 1;
        if cost(middle) >= bits {
            high = middle;
        } else {
            low = middle;
        }
    }
    if bits - if low == 0 { -1 } else { cost(low) } <= cost(high) - bits {
        low
    } else {
        high
    }
}

#[inline]
pub(super) fn bits_for_index(costs: &[u8], index: usize) -> i32 {
    if index == 0 {
        0
    } else {
        i32::from(costs[index]) + 1
    }
}

/// The most bits that each band can use.
pub(super) fn caps(log_blocks: usize, channels: usize) -> [i32; BAND_COUNT] {
    std::array::from_fn(|band| {
        let cap = i32::from(PULSE_CAPS[BAND_COUNT * (2 * log_blocks + channels - 1) + band]);
        ((cap + 64) * channels as i32 * band_len(band, log_blocks) as i32) >> 2
    })
}

/// What decides how the bits are shared.
#[derive(Clone, Copy, Debug)]
pub(super) struct Request<'a> {
    pub(super) start: usize,
    pub(super) end: usize,
    /// More bits for some bands.
    pub(super) boosts: &'a [i32; BAND_COUNT],
    pub(super) caps: &'a [i32; BAND_COUNT],
    /// More bits for low or high frequencies. 5 is neutral.
    pub(super) trim: i32,
    /// For the encoder: the first band where both channels share the shape.
    pub(super) intensity: usize,
    /// For the encoder: whether the channels are coded apart.
    pub(super) dual_stereo: bool,
    /// Bits to share, in 1/8 of a bit.
    pub(super) total: i32,
    pub(super) channels: usize,
    pub(super) log_blocks: usize,
    /// For the encoder: the number of coded bands of the previous frame.
    pub(super) previous: usize,
    /// For the encoder: the last band with a signal.
    pub(super) signal_bandwidth: usize,
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Allocation {
    /// Bits for the shape of each band, in 1/8 of a bit.
    pub(super) shape: [i32; BAND_COUNT],
    /// Bits for the fine energy of each band and channel.
    pub(super) fine: [i32; BAND_COUNT],
    /// Bands that come last for the bits that remain.
    pub(super) low_priority: [bool; BAND_COUNT],
    /// Bits that remain, in 1/8 of a bit.
    pub(super) balance: i32,
    /// The number of bands that have a shape.
    pub(super) coded_bands: usize,
    pub(super) intensity: usize,
    pub(super) dual_stereo: bool,
}

fn width(band: usize) -> i32 {
    i32::from(BANDS[band + 1] - BANDS[band])
}

/// Sums the bits of the bands, without those that get too few to be useful.
fn sum_bits(request: &Request<'_>, thresholds: &[i32; BAND_COUNT], bits: impl Fn(usize) -> i32) -> i32 {
    let floor = request.channels as i32 * BIT;
    let mut sum = 0;
    let mut done = false;
    for band in (request.start..request.end).rev() {
        let bits = bits(band);
        if bits >= thresholds[band] || done {
            done = true;
            sum += bits.min(request.caps[band]);
        } else if bits >= floor {
            sum += floor;
        }
    }
    sum
}

/// Shares the bits. The encoder writes its choices, and the decoder reads them.
pub(super) fn allocate<C: Coder>(request: &Request<'_>, coder: &mut C) -> Allocation {
    let &Request {
        start,
        end,
        boosts,
        caps,
        log_blocks,
        ..
    } = request;
    let channels = request.channels as i32;
    let mut total = request.total.max(0);
    let mut skip_start = start;
    // Keeps bits for the choices.
    let skip_reserve = if total >= BIT { BIT } else { 0 };
    total -= skip_reserve;
    let mut intensity_reserve = 0;
    let mut dual_stereo_reserve = 0;
    if channels == 2 {
        intensity_reserve = i32::from(LOG2_FRACTIONS[end - start]);
        if intensity_reserve > total {
            intensity_reserve = 0;
        } else {
            total -= intensity_reserve;
            dual_stereo_reserve = if total >= BIT { BIT } else { 0 };
            total -= dual_stereo_reserve;
        }
    }
    let mut thresholds = [0; BAND_COUNT];
    let mut trims = [0; BAND_COUNT];
    for band in start..end {
        thresholds[band] = (channels * BIT).max(((3 * width(band)) << log_blocks << BITRES) >> 4);
        trims[band] = (channels
            * width(band)
            * (request.trim - 5 - log_blocks as i32)
            * (end - band - 1) as i32
            * (1 << (log_blocks as i32 + BITRES)))
            >> 6;
        if width(band) << log_blocks == 1 {
            trims[band] -= channels * BIT;
        }
    }

    let quality_bits = |quality: usize, band: usize| {
        let bits = (channels * width(band) * i32::from(ALLOCATION[quality * BAND_COUNT + band])) << log_blocks >> 2;
        if bits > 0 {
            (bits + trims[band]).max(0)
        } else {
            bits
        }
    };
    let mut low = 1;
    let mut high = QUALITIES - 1;
    while low <= high {
        let middle = (low + high) >> 1;
        if sum_bits(request, &thresholds, |band| quality_bits(middle, band) + boosts[band]) > total {
            high = middle - 1;
        } else {
            low = middle + 1;
        }
    }
    let high = low;
    let low = low - 1;
    let mut bits1 = [0; BAND_COUNT];
    let mut bits2 = [0; BAND_COUNT];
    for band in start..end {
        bits1[band] = quality_bits(low, band);
        let mut next = if high >= QUALITIES {
            if caps[band] > 0 {
                (caps[band] + trims[band]).max(0)
            } else {
                caps[band]
            }
        } else {
            quality_bits(high, band)
        };
        if low > 0 {
            bits1[band] += boosts[band];
        }
        next += boosts[band];
        if boosts[band] > 0 {
            skip_start = band;
        }
        bits2[band] = (next - bits1[band]).max(0);
    }

    // Goes between the two qualities.
    let between = |step: i32, band: usize| bits1[band] + ((step * bits2[band]) >> STEPS);
    let mut low = 0;
    let mut high = 1 << STEPS;
    for _ in 0..STEPS {
        let middle = (low + high) >> 1;
        if sum_bits(request, &thresholds, |band| between(middle, band)) > total {
            high = middle;
        } else {
            low = middle;
        }
    }
    let floor = channels * BIT;
    let mut result = Allocation::default();
    let bits = &mut result.shape;
    let mut sum = 0;
    let mut done = false;
    for band in (start..end).rev() {
        let mut band_bits = between(low, band);
        if band_bits < thresholds[band] && !done {
            band_bits = if band_bits >= floor { floor } else { 0 };
        } else {
            done = true;
        }
        bits[band] = band_bits.min(caps[band]);
        sum += bits[band];
    }

    // Leaves out bands from the end.
    let start_position = i32::from(BANDS[start]);
    let mut coded_bands = end;
    loop {
        let band = coded_bands - 1;
        // The last band cannot be left out if it has a boost, nor the first one.
        if band <= skip_start {
            total += skip_reserve;
            break;
        }
        let position = i32::from(BANDS[coded_bands]) - start_position;
        let left = total - sum;
        let per_coefficient = (left as u32 / position as u32) as i32;
        let left = left - position * per_coefficient;
        let rest = (left - (i32::from(BANDS[band]) - start_position)).max(0);
        let mut band_bits = bits[band] + per_coefficient * width(band) + rest;
        if band_bits >= thresholds[band].max(floor + BIT) {
            let mut keep = false;
            if C::ENCODES {
                let depth = if coded_bands > 17 {
                    if band < request.previous {
                        7
                    } else {
                        9
                    }
                } else {
                    0
                };
                keep = coded_bands <= start + 2
                    || (band_bits > ((depth * width(band)) << log_blocks << BITRES) >> 4
                        && band <= request.signal_bandwidth);
            }
            if coder.bit_logp(keep, 1) {
                break;
            }
            sum += BIT;
            band_bits -= BIT;
        }
        sum -= bits[band] + intensity_reserve;
        if intensity_reserve > 0 {
            intensity_reserve = i32::from(LOG2_FRACTIONS[band - start]);
        }
        sum += intensity_reserve;
        if band_bits >= floor {
            sum += floor;
            bits[band] = floor;
        } else {
            bits[band] = 0;
        }
        coded_bands -= 1;
    }

    let mut intensity = 0;
    if intensity_reserve > 0 {
        let value = request.intensity.min(coded_bands).saturating_sub(start);
        intensity = start + coder.uint(value as u32, (coded_bands + 1 - start) as u32) as usize;
    }
    if intensity <= start {
        total += dual_stereo_reserve;
        dual_stereo_reserve = 0;
    }
    let dual_stereo = dual_stereo_reserve > 0 && coder.bit_logp(request.dual_stereo, 1);

    // Gives the rest to all the bands.
    let mut left = total - sum;
    let position = i32::from(BANDS[coded_bands]) - start_position;
    let per_coefficient = (left as u32 / position as u32) as i32;
    left -= position * per_coefficient;
    for band in start..coded_bands {
        let extra = left.min(width(band));
        bits[band] += per_coefficient * width(band) + extra;
        left -= extra;
    }

    let stereo = channels - 1;
    let mut balance = 0;
    for band in start..coded_bands {
        let len = width(band) << log_blocks;
        let bit = bits[band] + balance;
        let mut excess;
        let fine;
        if len > 1 {
            excess = (bit - caps[band]).max(0);
            bits[band] = bit - excess;
            let den = channels * len + i32::from(channels == 2 && len > 2 && !dual_stereo && band < intensity);
            let log_den = den * (i32::from(LOG_WIDTH[band]) + ((log_blocks as i32) << BITRES));
            let mut offset = (log_den >> 1) - den * FINE_OFFSET;
            if len == 2 {
                offset += den << BITRES >> 2;
            }
            if bits[band] + offset < (den * 2) << BITRES {
                offset += log_den >> 2;
            } else if bits[band] + offset < (den * 3) << BITRES {
                offset += log_den >> 3;
            }
            let mut bits_per_channel = ((bits[band] + offset + (den << (BITRES - 1))).max(0) / den) >> BITRES;
            if channels * bits_per_channel > bits[band] >> BITRES {
                bits_per_channel = bits[band] >> stereo >> BITRES;
            }
            fine = bits_per_channel.min(MAX_FINE_BITS);
            result.low_priority[band] = fine * (den << BITRES) >= bits[band] + offset;
            bits[band] -= (channels * fine) << BITRES;
        } else {
            excess = (bit - (channels << BITRES)).max(0);
            bits[band] = bit - excess;
            fine = 0;
            result.low_priority[band] = true;
        }
        result.fine[band] = fine;
        if excess > 0 {
            let extra_fine = (excess >> (stereo + BITRES)).min(MAX_FINE_BITS - fine);
            result.fine[band] += extra_fine;
            let extra_bits = (extra_fine * channels) << BITRES;
            result.low_priority[band] = extra_bits >= excess - balance;
            excess -= extra_bits;
        }
        balance = excess;
    }
    // The other bands only have a fine energy.
    for band in coded_bands..end {
        result.fine[band] = bits[band] >> stereo >> BITRES;
        bits[band] = 0;
        result.low_priority[band] = result.fine[band] < 1;
    }
    Allocation {
        balance,
        coded_bands,
        intensity,
        dual_stereo,
        ..result
    }
}
