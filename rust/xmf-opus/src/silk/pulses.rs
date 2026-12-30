//! Coding of the quantized excitation, in blocks of 16 samples.

use super::tables::{
    LSB_ICDF, PULSES_PER_BLOCK_ICDF, RATE_LEVELS_ICDF, SHELL_CODE_TABLE0, SHELL_CODE_TABLE1, SHELL_CODE_TABLE2,
    SHELL_CODE_TABLE3, SHELL_CODE_TABLE_OFFSETS, SIGN_ICDF,
};
use super::{SignalType, MAX_FRAME_LENGTH};
use crate::range::RangeDecoder;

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
