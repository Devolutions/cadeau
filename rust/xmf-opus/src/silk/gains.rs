//! Quantization of the gains of the subframes.

use super::fixed::{lin2log, log2lin, smulwb};
use super::MAX_SUBFRAMES;

const LEVELS: i32 = 64;
const MIN_DELTA: i32 = -4;
const MAX_DELTA: i32 = 36;
const MIN_DB: i32 = 2;
const MAX_DB: i32 = 88;
const OFFSET: i32 = MIN_DB * 128 / 6 + 16 * 128;
const RANGE: i32 = (MAX_DB - MIN_DB) * 128 / 6;
const SCALE_Q16: i32 = 65536 * (LEVELS - 1) / RANGE;
const INV_SCALE_Q16: i32 = 65536 * RANGE / (LEVELS - 1);

/// Differences above this one have twice the step.
fn double_step_threshold(previous: i32) -> i32 {
    2 * MAX_DELTA - LEVELS + previous
}

fn gain_q16(index: i32) -> i32 {
    log2lin((smulwb(INV_SCALE_Q16, index) + OFFSET).min(3967))
}

/// Replaces the gains by quantized ones, and gives their indices.
pub(super) fn quantize(gains_q16: &mut [i32], previous: &mut i8, conditional: bool) -> [i8; MAX_SUBFRAMES] {
    let mut indices = [0; MAX_SUBFRAMES];
    let mut last = i32::from(*previous);
    for (k, (index, gain)) in indices.iter_mut().zip(gains_q16).enumerate() {
        let mut level = smulwb(SCALE_Q16, lin2log(*gain) - OFFSET);
        if level < last {
            level += 1;
        }
        level = level.clamp(0, LEVELS - 1);
        if k == 0 && !conditional {
            level = level.max(last + MIN_DELTA).min(LEVELS - 1);
            last = level;
        } else {
            let threshold = double_step_threshold(last);
            level -= last;
            if level > threshold {
                level = threshold + ((level - threshold + 1) >> 1);
            }
            level = level.clamp(MIN_DELTA, MAX_DELTA);
            if level > threshold {
                last = (last + (level << 1) - threshold).min(LEVELS - 1);
            } else {
                last += level;
            }
            level -= MIN_DELTA;
        }
        *index = level as i8;
        *gain = gain_q16(last);
    }
    *previous = last as i8;
    indices
}

pub(super) fn dequantize(indices: &[i8], previous: &mut i8, conditional: bool) -> [i32; MAX_SUBFRAMES] {
    let mut gains = [0; MAX_SUBFRAMES];
    let mut last = i32::from(*previous);
    for (k, (&index, gain)) in indices.iter().zip(&mut gains).enumerate() {
        let index = i32::from(index);
        if k == 0 && !conditional {
            last = index.max(last - 16);
        } else {
            let delta = index + MIN_DELTA;
            let threshold = double_step_threshold(last);
            last += if delta > threshold {
                (delta << 1) - threshold
            } else {
                delta
            };
        }
        last = last.clamp(0, LEVELS - 1);
        *gain = gain_q16(last);
    }
    *previous = last as i8;
    gains
}

/// A number that identifies a set of indices.
pub(super) fn identifier(indices: &[i8]) -> i32 {
    indices
        .iter()
        .fold(0i32, |id, &index| i32::from(index).wrapping_add(id << 8))
}
