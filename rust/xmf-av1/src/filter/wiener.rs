//! Wiener filter: section 7.17.4 of the specification.

use std::ops::Range;

use wide::i16x8;

use super::restoration::{Source, MARGIN};
use super::store_row;
use crate::memory::{reserve, OutOfMemory};
use crate::sample::Sample;
use crate::vector::{clamp, dot, interleave, load, pack, round};

const FILTER_BITS: u32 = 7;
/// `InterRound0` and `InterRound1`
const ROUND: [i32; 2] = [3, 11];

/// Filters some columns of a stripe. `taps` has the first ones of the vertical filter, and then of the horizontal one.
/// `lines` is only here to use its memory again.
pub fn filter<S: Sample>(
    source: &Source<S>,
    taps: &[[i8; 3]; 2],
    columns: Range<usize>,
    out: &mut [S],
    stride: usize,
    lines: &mut Vec<[i16; 8]>,
) -> Result<(), OutOfMemory> {
    let bit_depth = u32::from(source.bit_depth);
    // The filters are symmetric, and the sum of their taps is one.
    let [vertical, horizontal] = taps.map(|taps| {
        let [a, b, c] = taps.map(i32::from);
        [a, b, c, (1 << FILTER_BITS) - 2 * (a + b + c)]
    });
    let width = columns.len();
    // Groups of eight columns in a row.
    let groups = width.div_ceil(8);

    let offset = 1 << (bit_depth + FILTER_BITS - ROUND[0] as u32 - 1);
    let limit = (1 << (bit_depth + 1 + FILTER_BITS - ROUND[0] as u32)) - 1;
    let (least, most) = (i16x8::splat(-offset as i16), i16x8::splat((limit - offset) as i16));
    lines.clear();
    reserve(lines, groups * (source.height() + 2 * MARGIN))?;
    for row in 0..source.height() + 2 * MARGIN {
        let samples = source.row(row, &columns);
        lines.extend((0..groups).map(|group| {
            let samples = &samples[8 * group..][..2 * MARGIN + 8];
            let at = |tap: usize| S::load(&samples[tap..]);
            let outer = dot(interleave(at(0) + at(6), at(1) + at(5)), horizontal[0], horizontal[1]);
            let inner = dot(interleave(at(2) + at(4), at(3)), horizontal[2], horizontal[3]);
            let sums = [outer[0] + inner[0], outer[1] + inner[1]];
            clamp(pack(sums.map(|sums| round(sums, ROUND[0]))), least, most).to_array()
        }));
    }

    for (row, out) in out.chunks_mut(stride).take(source.height()).enumerate() {
        let lines: [&[[i16; 8]]; 2 * MARGIN + 1] = std::array::from_fn(|tap| &lines[(row + tap) * groups..][..groups]);
        store_row(&mut out[..width], source.bit_depth, |group| {
            let at = |tap: usize| load(&lines[tap][group]);
            let [a, b, c, d] = vertical;
            let parts = if S::HAS_WIDE_SUMS {
                // The sum of two values can need more than 16 bits.
                let ends = dot(interleave(at(0), at(6)), a, a);
                let next = dot(interleave(at(1), at(5)), b, b);
                let near = dot(interleave(at(2), at(4)), c, c);
                let middle = dot(interleave(at(3), i16x8::ZERO), d, 0);
                [0, 1].map(|half| ends[half] + next[half] + near[half] + middle[half])
            } else {
                let outer = dot(interleave(at(0) + at(6), at(1) + at(5)), a, b);
                let inner = dot(interleave(at(2) + at(4), at(3)), c, d);
                [0, 1].map(|half| outer[half] + inner[half])
            };
            pack(parts.map(|sums| round(sums, ROUND[1])))
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::filter::restoration::tests::noise;

    /// The filter as the specification has it.
    fn expected<S: Sample>(source: &Source<S>, taps: &[[i8; 3]; 2], (row, column): (usize, usize)) -> i32 {
        let [vertical, horizontal] = taps.map(|taps| {
            let [a, b, c] = taps.map(i32::from);
            [a, b, c, 128 - 2 * (a + b + c), c, b, a]
        });
        let bits = u32::from(source.bit_depth);
        let (offset, limit) = (1 << (bits + 3), (1 << (bits + 5)) - 1);
        let lines = (0..7).map(|line| {
            let sum: i32 = (0..7)
                .map(|tap| source.sample(row + line, column + tap) * horizontal[tap])
                .sum();
            ((sum + 4) >> 3).clamp(-offset, limit - offset)
        });
        let sum: i32 = lines.zip(vertical).map(|(line, tap)| line * tap).sum();
        ((sum + 1024) >> 11).clamp(0, (1 << bits) - 1)
    }

    fn check<S: Sample>(bit_depth: u8) {
        let (width, height) = (45, 9);
        // The widest filters, and usual ones.
        for taps in [
            [[-5, -23, -17], [10, 8, 46]],
            [[10, 8, 46], [-5, -23, -17]],
            [[3, -7, 15]; 2],
            [[0; 3]; 2],
        ] {
            let samples: Vec<S> = noise(width * height, bit_depth);
            let source = Source::new(&samples, width, width, (None, None), bit_depth).unwrap();
            for columns in [0..32, 32..45, 3..8] {
                let mut out = samples.clone();
                filter(
                    &source,
                    &taps,
                    columns.clone(),
                    &mut out[columns.start..],
                    width,
                    &mut Vec::new(),
                )
                .unwrap();
                for (position, value) in out.iter().enumerate() {
                    let (row, column) = (position / width, position % width);
                    let expected = if columns.contains(&column) {
                        expected(&source, &taps, (row, column))
                    } else {
                        samples[position].into()
                    };
                    assert_eq!((*value).into(), expected, "{taps:?} {row} {column}");
                }
            }
        }
    }

    #[test]
    fn follows_the_specification() {
        check::<u8>(8);
        check::<u16>(10);
    }
}
