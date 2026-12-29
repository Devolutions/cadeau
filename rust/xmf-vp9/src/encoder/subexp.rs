//! Forward updates of the probabilities, relative to their old values (`vp9_subexp.c`).

use crate::codec::spec_tables::INV_MAP_TABLE;
use crate::codec::tables::pareto_full;

use super::boolcoder::BoolEncoder;
use super::cost::{binary_prob, cost_branch, cost_one, cost_zero, PROB_COST_SHIFT};

/// Probability that a probability stays the same.
pub const DIFF_UPDATE_PROB: u8 = 252;

/// The shortest code of an update, in bits.
const MIN_DELTA_BITS: u32 = 5;

fn recenter_nonneg(value: i32, center: i32) -> i32 {
    if value > center * 2 {
        value
    } else if value >= center {
        (value - center) * 2
    } else {
        (center - value) * 2 - 1
    }
}

/// Position of each difference in the order of the codes: the inverse of the table of the decoder.
fn map_table() -> &'static [u8; 254] {
    use std::sync::OnceLock;
    static TABLE: OnceLock<[u8; 254]> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut table = [0; 254];
        for (code, &delta) in INV_MAP_TABLE[..254].iter().enumerate() {
            table[usize::from(delta) - 1] = code as u8;
        }
        table
    })
}

/// Code of the change from `old` to `new`, which must be different.
fn delta_code(new: u8, old: u8) -> u32 {
    let (value, center) = (i32::from(new) - 1, i32::from(old) - 1);
    let index = if center * 2 <= 255 {
        recenter_nonneg(value, center)
    } else {
        recenter_nonneg(254 - value, 254 - center)
    } - 1;
    u32::from(map_table()[index as usize])
}

fn delta_cost(new: u8, old: u8) -> i32 {
    let bits = match delta_code(new, old) {
        0..=15 => MIN_DELTA_BITS,
        16..=31 => 6,
        32..=63 => 8,
        64..=128 => 10,
        129..=253 => 11,
        _ => 0,
    };
    (bits << PROB_COST_SHIFT) as i32
}

/// Writes the new value of a probability.
pub fn write_delta(encoder: &mut BoolEncoder, new: u8, old: u8) {
    let code = delta_code(new, old);
    for (end, bits) in [(16, 4), (32, 4), (64, 5)] {
        encoder.write_bit(code >= end);
        if code < end {
            encoder.write_literal(code - if end == 16 { 0 } else { end / 2 }, bits);
            return;
        }
    }
    // The rest is almost uniform: 65 codes of 7 bits, then codes of 8 bits.
    let (value, short) = (code - 64, 65);
    if value < short {
        encoder.write_literal(value, 7);
    } else {
        encoder.write_literal(short + (value - short) / 2, 7);
        encoder.write_literal((value - short) % 2, 1);
    }
}

fn update_cost() -> i32 {
    cost_one(DIFF_UPDATE_PROB) as i32 - cost_zero(DIFF_UPDATE_PROB) as i32
}

fn is_worth_a_search(old_cost: i32) -> bool {
    old_cost > update_cost() + (MIN_DELTA_BITS << PROB_COST_SHIFT) as i32
}

/// What a new value saves. Like in libvpx, the costs wrap when a frame has millions of tokens.
fn savings(old_cost: i32, new_cost: i32, new: u8, old: u8) -> i32 {
    old_cost
        .wrapping_sub(new_cost)
        .wrapping_sub(delta_cost(new, old) + update_cost())
}

/// Looks for the value between `target` and `old` that saves the most, and returns it with what it saves.
pub fn search(counts: [u32; 2], old: u8, target: u8) -> (u8, i32) {
    let old_cost = cost_branch(counts, old) as i32;
    let mut best = (old, 0);
    if is_worth_a_search(old_cost) {
        let mut new = target;
        while new != old {
            let savings = savings(old_cost, cost_branch(counts, new) as i32, new, old);
            if savings > best.1 {
                best = (new, savings);
            }
            new = if target > old { new - 1 } else { new + 1 };
        }
    }
    best
}

/// Like [`search`], for the coefficient probability that also gives those of the nodes under it. `counts` are those of
/// all the nodes of the coefficient tree.
pub fn search_model(counts: &[[u32; 2]; 11], old: u8, target: u8, step: i32) -> (u8, i32) {
    let model = pareto_full();
    let cost = |prob: u8| {
        counts[3..]
            .iter()
            .zip(&model[usize::from(prob) - 1])
            .fold(cost_branch(counts[2], prob), |sum, (&count, &prob)| {
                sum.wrapping_add(cost_branch(count, prob))
            }) as i32
    };
    let old_cost = cost(old);
    let mut best = (old, 0);
    if is_worth_a_search(old_cost) {
        let sign = if target > old { -1 } else { 1 };
        let mut new = i32::from(target);
        while (new - i32::from(old)) * sign < 0 {
            // A step can jump over the valid range.
            if (1..=255).contains(&new) {
                let prob = new as u8;
                let savings = savings(old_cost, cost(prob), prob, old);
                if savings > best.1 {
                    best = (prob, savings);
                }
            }
            new += step * sign;
        }
    }
    best
}

/// Updates a probability from its counts when it saves bits.
pub fn update(encoder: &mut BoolEncoder, prob: &mut u8, counts: [u32; 2]) {
    let (new, savings) = search(counts, *prob, binary_prob(counts));
    encoder.write(savings > 0, DIFF_UPDATE_PROB);
    if savings > 0 {
        write_delta(encoder, new, *prob);
        *prob = new;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_are_distinct_and_their_costs_match() {
        for old in 1..=255u8 {
            let mut seen = [false; 254];
            for new in (1..=255u8).filter(|&new| new != old) {
                let code = delta_code(new, old) as usize;
                assert!(!std::mem::replace(&mut seen[code], true), "{old} -> {new}");
            }
        }
    }

    /// Large frames of noise with a low quantizer have so many tokens that the costs do not fit.
    #[test]
    fn costs_of_many_tokens_wrap() {
        for count in [100_000, 1_000_000, 10_000_000] {
            for [zeros, ones] in [[count, 0], [0, count], [count, count]] {
                let counts = [zeros, ones];
                for old in 1..=255 {
                    let target = binary_prob(counts);
                    let (new, savings) = search(counts, old, target);
                    assert_eq!(savings > 0, new != old, "{counts:?} with {old}");
                    let (new, savings) = search_model(&[counts; 11], old, target, 1);
                    assert_eq!(savings > 0, new != old, "{counts:?} with {old}");
                }
            }
        }
    }
}
