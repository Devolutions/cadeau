//! Coding of the quantized excitation, in blocks of 16 samples.

use super::tables::{
    LSB_ICDF, MAX_PULSES_TABLE, PULSES_PER_BLOCK_BITS_Q5, PULSES_PER_BLOCK_ICDF, RATE_LEVELS_BITS_Q5, RATE_LEVELS_ICDF,
    SHELL_CODE_TABLE0, SHELL_CODE_TABLE1, SHELL_CODE_TABLE2, SHELL_CODE_TABLE3, SHELL_CODE_TABLE_OFFSETS, SIGN_ICDF,
};
use super::{SignalType, MAX_FRAME_LENGTH};
use crate::range::{RangeDecoder, RangeEncoder};

const BLOCK_LENGTH: usize = 16;
const MAX_BLOCKS: usize = MAX_FRAME_LENGTH / BLOCK_LENGTH;
/// The largest sum of the absolute values of a block, after shifts.
const MAX_PULSES: usize = 16;
const RATE_LEVELS: usize = 10;

/// The probabilities of the signs, for each number of pulses of a block up to 6.
fn sign_table(signal_type: SignalType, high_offset: bool) -> &'static [u8] {
    &SIGN_ICDF[7 * (usize::from(high_offset) + ((signal_type as usize) << 1))..][..7]
}

/// Splits a number of pulses between the two halves of a part of a block.
#[inline]
fn decode_split(range: &mut RangeDecoder<'_>, sum: usize, table: &[u8]) -> (usize, usize) {
    if sum == 0 {
        return (0, 0);
    }
    let first = range.icdf(&table[usize::from(SHELL_CODE_TABLE_OFFSETS[sum])..], 8);
    (first, sum.saturating_sub(first))
}

fn decode_block(range: &mut RangeDecoder<'_>, pulses: &mut [i16], sum: usize) {
    let (a, b) = decode_split(range, sum, &SHELL_CODE_TABLE3);
    for (sum, pulses) in [a, b].into_iter().zip(pulses.chunks_exact_mut(8)) {
        let (a, b) = decode_split(range, sum, &SHELL_CODE_TABLE2);
        for (sum, pulses) in [a, b].into_iter().zip(pulses.chunks_exact_mut(4)) {
            let (a, b) = decode_split(range, sum, &SHELL_CODE_TABLE1);
            for (sum, pulses) in [a, b].into_iter().zip(pulses.chunks_exact_mut(2)) {
                let (a, b) = decode_split(range, sum, &SHELL_CODE_TABLE0);
                pulses[0] = a as i16;
                pulses[1] = b as i16;
            }
        }
    }
}

/// Reads the excitation of a frame.
pub(super) fn decode(
    range: &mut RangeDecoder<'_>,
    signal_type: SignalType,
    high_offset: bool,
    frame_length: usize,
) -> [i16; MAX_FRAME_LENGTH] {
    let mut pulses = [0; MAX_FRAME_LENGTH];
    let rate_level = range.icdf(&RATE_LEVELS_ICDF[signal_type as usize >> 1], 8);

    let blocks = frame_length.div_ceil(BLOCK_LENGTH);
    let mut sums = [0; MAX_BLOCKS];
    let mut shifts = [0; MAX_BLOCKS];
    for (sum, shift) in sums[..blocks].iter_mut().zip(&mut shifts) {
        *sum = range.icdf(&PULSES_PER_BLOCK_ICDF[rate_level], 8);
        while *sum == MAX_PULSES + 1 {
            *shift += 1;
            // After 10 shifts, another one is not possible.
            *sum = range.icdf(&PULSES_PER_BLOCK_ICDF[RATE_LEVELS - 1][usize::from(*shift == 10)..], 8);
        }
    }
    for (block, &sum) in pulses.chunks_exact_mut(BLOCK_LENGTH).zip(&sums[..blocks]) {
        if sum > 0 {
            decode_block(range, block, sum);
        }
    }
    for (block, &shift) in pulses.chunks_exact_mut(BLOCK_LENGTH).zip(&shifts[..blocks]) {
        if shift > 0 {
            for pulse in block {
                for _ in 0..shift {
                    *pulse = *pulse << 1 | range.icdf(&LSB_ICDF, 8) as i16;
                }
            }
        }
    }

    let sign_table = sign_table(signal_type, high_offset);
    let blocks = (frame_length + BLOCK_LENGTH / 2) / BLOCK_LENGTH;
    for (block, (&sum, &shift)) in pulses
        .chunks_exact_mut(BLOCK_LENGTH)
        .zip(sums.iter().zip(&shifts))
        .take(blocks)
    {
        if sum > 0 || shift > 0 {
            let icdf = [sign_table[sum.min(6)], 0];
            for pulse in block {
                if *pulse > 0 && range.icdf(&icdf, 8) == 0 {
                    *pulse = -*pulse;
                }
            }
        }
    }
    pulses
}

/// The sums of the parts of a block: of 2, 4, 8 and 16 samples.
#[derive(Clone, Copy, Debug, Default)]
struct Sums {
    pairs: [usize; 8],
    quarters: [usize; 4],
    halves: [usize; 2],
    all: usize,
}

impl Sums {
    fn new(magnitudes: &[usize; BLOCK_LENGTH]) -> Self {
        let pairs: [usize; 8] = std::array::from_fn(|k| magnitudes[2 * k] + magnitudes[2 * k + 1]);
        let quarters: [usize; 4] = std::array::from_fn(|k| pairs[2 * k] + pairs[2 * k + 1]);
        let halves = [quarters[0] + quarters[1], quarters[2] + quarters[3]];
        Self {
            pairs,
            quarters,
            halves,
            all: halves[0] + halves[1],
        }
    }

    /// Whether the tables have probabilities for these sums.
    fn is_allowed(&self) -> bool {
        let [pair, quarter, half, all] = MAX_PULSES_TABLE.map(usize::from);
        self.pairs.iter().all(|&sum| sum <= pair)
            && self.quarters.iter().all(|&sum| sum <= quarter)
            && self.halves.iter().all(|&sum| sum <= half)
            && self.all <= all
    }
}

/// A block to write.
#[derive(Clone, Copy, Debug, Default)]
struct Block {
    pulses: [i8; BLOCK_LENGTH],
    /// The absolute values without the lowest bits.
    magnitudes: [usize; BLOCK_LENGTH],
    sums: Sums,
    /// Number of bits that `magnitudes` does not have.
    shift: usize,
}

impl Block {
    fn new(pulses: &[i8]) -> Self {
        let mut block = Self::default();
        block.pulses[..pulses.len()].copy_from_slice(pulses);
        block.magnitudes = block.pulses.map(|pulse| usize::from(pulse.unsigned_abs()));
        block.sums = Sums::new(&block.magnitudes);
        while !block.sums.is_allowed() {
            block.shift += 1;
            block.magnitudes = block.magnitudes.map(|magnitude| magnitude >> 1);
            block.sums = Sums::new(&block.magnitudes);
        }
        block
    }

    fn encode_sum(&self, range: &mut RangeEncoder, rate_level: usize) {
        let mut icdf = &PULSES_PER_BLOCK_ICDF[rate_level];
        for _ in 0..self.shift {
            range.icdf(MAX_PULSES + 1, icdf, 8);
            icdf = &PULSES_PER_BLOCK_ICDF[RATE_LEVELS - 1];
        }
        range.icdf(self.sums.all, icdf, 8);
    }

    fn encode_magnitudes(&self, range: &mut RangeEncoder) {
        let mut split = |first: usize, sum: usize, table: &[u8]| {
            if sum > 0 {
                range.icdf(first, &table[usize::from(SHELL_CODE_TABLE_OFFSETS[sum])..], 8);
            }
        };
        let Sums {
            pairs,
            quarters,
            halves,
            all,
        } = &self.sums;
        split(halves[0], *all, &SHELL_CODE_TABLE3);
        for (h, &half) in halves.iter().enumerate() {
            split(quarters[2 * h], half, &SHELL_CODE_TABLE2);
            for (q, &quarter) in quarters.iter().enumerate().skip(2 * h).take(2) {
                split(pairs[2 * q], quarter, &SHELL_CODE_TABLE1);
                for (p, &pair) in pairs.iter().enumerate().skip(2 * q).take(2) {
                    split(self.magnitudes[2 * p], pair, &SHELL_CODE_TABLE0);
                }
            }
        }
    }

    fn encode_low_bits(&self, range: &mut RangeEncoder) {
        for pulse in self.pulses {
            let magnitude = usize::from(pulse.unsigned_abs());
            for bit in (0..self.shift).rev() {
                range.icdf(magnitude >> bit & 1, &LSB_ICDF, 8);
            }
        }
    }

    fn encode_signs(&self, range: &mut RangeEncoder, sign_table: &[u8]) {
        if self.sums.all > 0 {
            let icdf = [sign_table[self.sums.all.min(6)], 0];
            for pulse in self.pulses {
                if pulse != 0 {
                    range.icdf(usize::from(pulse > 0), &icdf, 8);
                }
            }
        }
    }
}

/// Finds the table that needs the fewest bits for the sums of the blocks.
fn best_rate_level(blocks: &[Block], signal_type: SignalType) -> usize {
    let mut best = (0, u32::MAX);
    let start_bits = &RATE_LEVELS_BITS_Q5[signal_type as usize >> 1];
    for (level, (&start, table)) in start_bits.iter().zip(&PULSES_PER_BLOCK_BITS_Q5).enumerate() {
        let mut bits_q5 = u32::from(start);
        for block in blocks {
            let symbol = if block.shift > 0 {
                MAX_PULSES + 1
            } else {
                block.sums.all
            };
            bits_q5 += u32::from(table[symbol]);
        }
        if bits_q5 < best.1 {
            best = (level, bits_q5);
        }
    }
    best.0
}

/// Writes the excitation of a frame.
pub(super) fn encode(range: &mut RangeEncoder, signal_type: SignalType, high_offset: bool, pulses: &[i8]) {
    let mut blocks = [Block::default(); MAX_BLOCKS];
    let count = pulses.len().div_ceil(BLOCK_LENGTH);
    let blocks = &mut blocks[..count];
    for (block, pulses) in blocks.iter_mut().zip(pulses.chunks(BLOCK_LENGTH)) {
        *block = Block::new(pulses);
    }
    let rate_level = best_rate_level(blocks, signal_type);
    range.icdf(rate_level, &RATE_LEVELS_ICDF[signal_type as usize >> 1], 8);
    for block in &*blocks {
        block.encode_sum(range, rate_level);
    }
    for block in &*blocks {
        block.encode_magnitudes(range);
    }
    for block in &*blocks {
        block.encode_low_bits(range);
    }
    let sign_table = sign_table(signal_type, high_offset);
    for block in &*blocks {
        block.encode_signs(range, sign_table);
    }
}
