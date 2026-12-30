//! Numbers the vectors of integers whose absolute values have a given sum.

use super::mode::MAX_BAND_LEN;
use crate::range::{RangeDecoder, RangeEncoder};

/// `COUNTS[a][b]`, for `a <= b`, is the number of vectors of `a` integers with a sum of absolute values of `b` where
/// the first one is not negative, and is zero only if all are. It is the same when `a` and `b` are swapped.
///
/// The numbers of 32 bits or more, which the format does not use, are wrong.
static COUNTS: [[u32; MAX_BAND_LEN + 1]; 15] = {
    let mut counts = [[0u32; MAX_BAND_LEN + 1]; 15];
    counts[0][0] = 1;
    let mut n = 1;
    while n < 15 {
        let mut k = 1;
        while k <= MAX_BAND_LEN {
            counts[n][k] = counts[n - 1][k]
                .wrapping_add(counts[n][k - 1])
                .wrapping_add(counts[n - 1][k - 1]);
            k += 1;
        }
        n += 1;
    }
    counts
};

#[inline(always)]
fn count(a: usize, b: usize) -> u32 {
    COUNTS[a.min(b)][a.max(b)]
}

/// Number of vectors of `len` integers with a sum of absolute values of `pulses`.
#[inline]
fn total(len: usize, pulses: usize) -> u32 {
    count(len, pulses).wrapping_add(count(len, pulses + 1))
}

fn index_of(values: &[i32]) -> u32 {
    let [rest @ .., last] = values else { return 0 };
    let mut index = u32::from(*last < 0);
    let mut sum = last.unsigned_abs() as usize;
    for (len, &value) in (2..).zip(rest.iter().rev()) {
        index += count(len, sum);
        sum += value.unsigned_abs() as usize;
        // Without a branch, because signs cannot be foreseen
        index += count(len, sum + 1) & (value >> 31) as u32;
    }
    index
}

pub(super) fn encode(values: &[i32], pulses: usize, range: &mut RangeEncoder) {
    range.uint(index_of(values), total(values.len(), pulses));
}

/// Reads a vector, and returns the sum of its squares.
pub(super) fn decode(values: &mut [i32], pulses: usize, range: &mut RangeDecoder<'_>) -> f32 {
    let index = range.uint(total(values.len(), pulses));
    vector_at(index, values, pulses)
}

fn vector_at(mut index: u32, values: &mut [i32], mut sum: usize) -> f32 {
    let mut len = values.len();
    let mut energy = 0.0f32;
    let [first @ .., before_last, last] = values else {
        return 0.0;
    };
    let signed = |value: usize, negative: bool| if negative { -(value as i32) } else { value as i32 };
    for value in first {
        if sum >= len {
            let row = &COUNTS[len];
            let negative = index >= row[sum + 1];
            if negative {
                index -= row[sum + 1];
            }
            let before = sum;
            let mut p;
            if row[len] > index {
                sum = len;
                loop {
                    sum -= 1;
                    p = COUNTS[sum][len];
                    if p <= index {
                        break;
                    }
                }
            } else {
                p = row[sum];
                while p > index {
                    sum -= 1;
                    p = row[sum];
                }
            }
            index -= p;
            *value = signed(before - sum, negative);
        } else {
            let p = COUNTS[sum][len];
            let q = COUNTS[sum + 1][len];
            if p <= index && index < q {
                index -= p;
                *value = 0;
            } else {
                let negative = index >= q;
                if negative {
                    index -= q;
                }
                let before = sum;
                let mut p;
                loop {
                    sum -= 1;
                    p = COUNTS[sum][len];
                    if p <= index {
                        break;
                    }
                }
                index -= p;
                *value = signed(before - sum, negative);
            }
        }
        energy += (*value * *value) as f32;
        len -= 1;
    }

    let p = 2 * sum as u32 + 1;
    let negative = index >= p;
    if negative {
        index -= p;
    }
    let before = sum;
    sum = (index as usize + 1) >> 1;
    if sum > 0 {
        index -= 2 * sum as u32 - 1;
    }
    *before_last = signed(before - sum, negative);
    energy += (*before_last * *before_last) as f32;
    *last = signed(sum, index != 0);
    energy += (*last * *last) as f32;
    energy
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_index_gives_another_vector() {
        for (len, pulses) in [(2, 1), (2, 9), (3, 5), (4, 7), (5, 3), (8, 4), (6, 8)] {
            let mut values = vec![0; len];
            let mut previous = None;
            for index in 0..total(len, pulses) {
                let energy = vector_at(index, &mut values, pulses);
                assert_eq!(values.iter().map(|v| v.unsigned_abs() as usize).sum::<usize>(), pulses);
                assert_eq!(energy, values.iter().map(|v| (v * v) as f32).sum::<f32>());
                assert_eq!(index_of(&values), index);
                assert_ne!(previous.as_ref(), Some(&values));
                previous = Some(values.clone());
            }
        }
    }

    #[test]
    fn known_counts() {
        assert_eq!(COUNTS[2][176], 351);
        assert_eq!(COUNTS[14][14], 1_409_933_619);
        assert_eq!(COUNTS[13][16], 2_653_649_025);
        assert_eq!(COUNTS[6][96], 2_120_032_959);
        assert_eq!(COUNTS[4][4], 63);
    }
}
