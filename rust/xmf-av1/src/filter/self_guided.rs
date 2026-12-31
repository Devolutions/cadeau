//! Self guided filter: section 7.17.2 of the specification.

use std::ops::{Add, Range, Shl, Sub};

use bytemuck::cast;
use wide::{i16x8, i32x4, u32x4};

use super::restoration::{Source, MARGIN};
use super::store_row;
use crate::memory::{resize, OutOfMemory};
use crate::sample::Sample;
use crate::vector::{dot, interleave, load, load_wide, pack, round};

/// `SGRPROJ_RST_BITS`, `SGRPROJ_PRJ_BITS`, `SGRPROJ_MTABLE_BITS`, `SGRPROJ_SGR_BITS` and `SGRPROJ_RECIP_BITS`
const RESTORED_BITS: i32 = 4;
const WEIGHT_BITS: i32 = 7;
const STRENGTH_BITS: u32 = 20;
const SHARE_BITS: i32 = 8;
const RECIPROCAL_BITS: u32 = 12;

/// `Sgr_Params`: radius and `eps` of both filters.
const PARAMS: [[(usize, u32); 2]; 16] = [
    [(2, 12), (1, 4)],
    [(2, 15), (1, 6)],
    [(2, 18), (1, 8)],
    [(2, 21), (1, 9)],
    [(2, 24), (1, 10)],
    [(2, 29), (1, 11)],
    [(2, 36), (1, 12)],
    [(2, 45), (1, 13)],
    [(2, 56), (1, 14)],
    [(2, 68), (1, 15)],
    [(0, 0), (1, 5)],
    [(0, 0), (1, 8)],
    [(0, 0), (1, 11)],
    [(0, 0), (1, 14)],
    [(2, 30), (0, 0)],
    [(2, 75), (0, 0)],
];

/// `a2`: how much of a sample stays, for each variance.
const SHARES: [i16; 256] = {
    let mut shares = [1 << SHARE_BITS; 256];
    shares[0] = 1;
    let mut z = 1;
    while z < 255 {
        shares[z] = (((z << SHARE_BITS) + z / 2) / (z + 1)) as i16;
        z += 1;
    }
    shares
};

/// Memory for the filter. Its rows have whole vectors.
#[derive(Debug, Default)]
pub struct Scratch {
    /// `A` and `B`, with one more row and column on each side.
    shares: Vec<i16>,
    means: Vec<i32>,
    /// `flt0` and `flt1`
    filtered: [Vec<i16>; 2],
    /// Sums of columns: of the squares, and of the samples.
    squares: Vec<i32>,
    sums: Vec<i16>,
}

/// Filters some columns of a stripe. `set` selects the parameters.
pub fn filter<S: Sample>(
    source: &Source<S>,
    set: u8,
    weights: [i8; 2],
    columns: Range<usize>,
    out: &mut [S],
    stride: usize,
    scratch: &mut Scratch,
) -> Result<(), OutOfMemory> {
    let params = &PARAMS[usize::from(set)];
    for (pass, (radius, strength)) in params.iter().enumerate() {
        match radius {
            2 => box_filter::<S, 5>(source, pass, *strength, &columns, scratch)?,
            1 => box_filter::<S, 3>(source, pass, *strength, &columns, scratch)?,
            _ => (),
        }
    }
    let width = columns.len();
    let line_len = width.next_multiple_of(8);
    // The rest of the weight is for the second filter.
    let [first_weight, sample_weight] = weights.map(i32::from);
    let second_weight = (1 << WEIGHT_BITS) - first_weight - sample_weight;
    for (row, out) in out.chunks_mut(stride).take(source.height()).enumerate() {
        let samples = &source.row(row + MARGIN, &columns)[MARGIN..];
        store_row(&mut out[..width], source.bit_depth, |group| {
            let sample = S::load(&samples[8 * group..]) << RESTORED_BITS;
            let filtered = |pass: usize| {
                if params[pass].0 > 0 {
                    load(&scratch.filtered[pass][row * line_len + 8 * group..])
                } else {
                    sample
                }
            };
            let both = dot(interleave(filtered(0), filtered(1)), first_weight, second_weight);
            let own = dot(interleave(sample, i16x8::ZERO), sample_weight, 0);
            pack([0, 1].map(|half| round(both[half] + own[half], RESTORED_BITS + WEIGHT_BITS)))
        });
    }
    Ok(())
}

/// Box filter process, with boxes of `SIDE` samples on each side.
fn box_filter<S: Sample, const SIDE: usize>(
    source: &Source<S>,
    pass: usize,
    strength: u32,
    columns: &Range<usize>,
    scratch: &mut Scratch,
) -> Result<(), OutOfMemory> {
    let count = (SIDE * SIDE) as u32;
    let scale = {
        let divisor = count * count * strength;
        ((1 << STRENGTH_BITS) + divisor / 2) / divisor
    };
    let reciprocal = ((1 << RECIPROCAL_BITS) + count / 2) / count;
    let depth_bits = i32::from(source.bit_depth) - 8;

    let width = columns.len();
    let height = source.height();
    let used_len = (width + 2).next_multiple_of(8);
    // Vectors also read after the end.
    let line_len = used_len + 8;
    resize(&mut scratch.shares, line_len * (height + 2), 0)?;
    resize(&mut scratch.means, line_len * (height + 2), 0)?;
    let sums_len = (width + 2 * MARGIN).next_multiple_of(8);
    resize(&mut scratch.squares, sums_len + 16, 0)?;
    resize(&mut scratch.sums, sums_len + 16, 0)?;
    // The first pass only uses one row out of two.
    for line in (0..height + 2).step_by(if pass == 0 { 2 } else { 1 }) {
        // Row 0 is just before the stripe.
        let first = line + MARGIN - 1 - SIDE / 2;
        let rows: [&[S]; SIDE] = std::array::from_fn(|row| source.row(first + row, columns));
        let squares = scratch.squares.chunks_exact_mut(8);
        for ((start, sums), squares) in (0..sums_len)
            .step_by(8)
            .zip(scratch.sums.chunks_exact_mut(8))
            .zip(squares)
        {
            let samples: [i16x8; SIDE] = std::array::from_fn(|row| S::load(&rows[row][start..]));
            let total = samples.iter().fold(i16x8::ZERO, |total, samples| total + *samples);
            sums.copy_from_slice(&total.to_array());
            let mut total = [i32x4::ZERO; 2];
            for pair in samples.chunks(2) {
                let pair = interleave(pair[0], pair.get(1).copied().unwrap_or(i16x8::ZERO));
                total = [total[0] + pair[0].dot(pair[0]), total[1] + pair[1].dot(pair[1])];
            }
            squares.copy_from_slice(&cast::<_, [i32; 8]>(total));
        }

        let shares = scratch.shares[line * line_len..][..used_len].chunks_exact_mut(8);
        let means = scratch.means[line * line_len..][..used_len].chunks_exact_mut(8);
        for ((start, shares), means) in (MARGIN - 1 - SIDE / 2..).step_by(8).zip(shares).zip(means) {
            let sums = &scratch.sums[start..][..SIDE + 7];
            let sum = (0..SIDE).fold(i16x8::ZERO, |total, column| total + load(&sums[column..]));
            let squares = &scratch.squares[start..][..SIDE + 7];
            let squares = [0, 4].map(|half| {
                let square = (0..SIDE).fold(i32x4::ZERO, |total, column| {
                    total + load_wide(&squares[half + column..])
                });
                round(square, 2 * depth_bits)
            });
            // `sum` is up to 25 times a sample, which has 10 bits at most.
            let scaled_sum = interleave((sum + i16x8::splat((1 << depth_bits) >> 1)) >> depth_bits, i16x8::ZERO);
            let z: [i32x4; 2] = std::array::from_fn(|half| {
                let square = squares[half];
                // Shifts, since SSE2 cannot multiply such values.
                let times_9 = (square << 3) + square;
                let times_count = if SIDE == 5 { times_9 + (square << 4) } else { times_9 };
                let variance: i32x4 = times_count - scaled_sum[half].dot(scaled_sum[half]);
                let scaled: u32x4 = cast::<_, u32x4>(variance.max(i32x4::ZERO)) * u32x4::splat(scale);
                cast((scaled + u32x4::splat(1 << (STRENGTH_BITS - 1))) >> STRENGTH_BITS)
            });
            let z: [i32; 8] = cast(z);
            let share = i16x8::new(z.map(|z| SHARES[z.min(255) as usize]));
            shares.copy_from_slice(&share.to_array());

            let rest = interleave(i16x8::splat(1 << SHARE_BITS) - share, i16x8::ZERO);
            let sum = interleave(sum, i16x8::ZERO);
            let mean: [i32x4; 2] = std::array::from_fn(|half| {
                let mean = rest[half].dot(sum[half]) * i32x4::splat(reciprocal as i32);
                round(mean, RECIPROCAL_BITS as i32)
            });
            means.copy_from_slice(&cast::<_, [i32; 8]>(mean));
        }
    }

    let out_len = width.next_multiple_of(8);
    let Scratch {
        shares,
        means,
        filtered,
        ..
    } = scratch;
    let filtered = &mut filtered[pass];
    resize(filtered, out_len * height, 0)?;
    for (row, out) in filtered.chunks_exact_mut(out_len).enumerate() {
        let samples = &source.row(row + MARGIN, columns)[MARGIN..];
        let shares: [&[i16]; 3] = std::array::from_fn(|line| &shares[(row + line) * line_len..][..line_len]);
        let means: [&[i32]; 3] = std::array::from_fn(|line| &means[(row + line) * line_len..][..line_len]);
        let shift = if pass == 0 && row % 2 == 1 { 4 } else { 5 } + SHARE_BITS - RESTORED_BITS;
        for (start, out) in (0..).step_by(8).zip(out.chunks_exact_mut(8)) {
            let share = around(pass, row, |line, column| load(&shares[line][start + column..]));
            let products = interleave(share, i16x8::ZERO);
            let samples = interleave(S::load(&samples[start..]), i16x8::ZERO);
            let values: [i32x4; 2] = std::array::from_fn(|half| {
                let mean = around(pass, row, |line, column| {
                    load_wide(&means[line][start + 4 * half + column..])
                });
                round(products[half].dot(samples[half]) + mean, shift)
            });
            out.copy_from_slice(&pack(values).to_array());
        }
    }
    Ok(())
}

/// Weighted sum of a value and of those around: their weights are 4, and 3 in the corners.
///
/// The first pass only has the rows 0 and 2, or the row 1: the weights are 6, and 5 in the corners. `at` returns the
/// values of a row, from a column.
#[inline(always)]
fn around<V>(pass: usize, row: usize, at: impl Fn(usize, usize) -> V) -> V
where
    V: Copy + Add<Output = V> + Sub<Output = V> + Shl<i32, Output = V>,
{
    let line = |line: usize| {
        let middle = at(line, 1);
        let sides = at(line, 0) + at(line, 2);
        (middle, sides, (middle + sides) << 2)
    };
    if pass > 0 {
        let [(_, first, a), (_, _, b), (_, last, c)] = [0, 1, 2].map(line);
        a + b + c - (first + last)
    } else {
        let line = |index: usize| {
            let (middle, sides, four_times) = line(index);
            four_times + sides + (middle << 1)
        };
        if row % 2 == 0 {
            line(0) + line(2)
        } else {
            line(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::filter::restoration::tests::noise;

    /// Box filter process, as the specification has it.
    fn expected_box<S: Sample>(
        source: &Source<S>,
        pass: usize,
        (radius, strength): (usize, u32),
        width: usize,
    ) -> Vec<i32> {
        let count = ((2 * radius + 1) * (2 * radius + 1)) as u32;
        let depth = u32::from(source.bit_depth) - 8;
        let rounded = |value: u32, bits: u32| (value + ((1 << bits) >> 1)) >> bits;
        // From one row and one column before.
        let shares_at = |row: usize, column: usize| {
            let (mut sum, mut squares) = (0, 0);
            for y in row + 2 - radius..=row + 2 + radius {
                for x in column + 2 - radius..=column + 2 + radius {
                    let sample = source.sample(y, x) as u32;
                    sum += sample;
                    squares += sample * sample;
                }
            }
            let mean = rounded(sum, depth);
            let variance = (rounded(squares, 2 * depth) * count).saturating_sub(mean * mean);
            let scale = ((1 << 20) + count * count * strength / 2) / (count * count * strength);
            let share = match rounded(variance * scale, 20) {
                0 => 1,
                z @ 1..=254 => ((z << 8) + z / 2) / (z + 1),
                _ => 256,
            };
            let mean = rounded((256 - share) * sum * ((4096 + count / 2) / count), 12);
            (share as i32, mean as i32)
        };
        let mut out = Vec::new();
        for row in 0..source.height() {
            for column in 0..width {
                let (mut a, mut b) = (0, 0);
                for y in 0..3 {
                    for x in 0..3 {
                        let weight = match (pass, row % 2, y) {
                            (0, 0, 1) | (0, 1, 0 | 2) => 0,
                            (0, ..) => 5 + i32::from(x == 1),
                            _ => 3 + i32::from(x == 1 || y == 1),
                        };
                        let (share, mean) = shares_at(row + y, column + x);
                        a += weight * share;
                        b += weight * mean;
                    }
                }
                let shift = if pass == 0 && row % 2 == 1 { 8 } else { 9 };
                let sample = source.sample(row + MARGIN, column + MARGIN);
                out.push((a * sample + b + (1 << (shift - 1))) >> shift);
            }
        }
        out
    }

    fn check<S: Sample>(bit_depth: u8) {
        for (width, set) in (0..16).flat_map(|set| [(6, set), (17, set)]) {
            let height = 7;
            let samples: Vec<S> = noise(width * height, bit_depth);
            let source = Source::new(&samples, width, width, (None, None), bit_depth).unwrap();
            let mut out = samples.clone();
            filter(
                &source,
                set,
                [-32, 90],
                0..width,
                &mut out,
                width,
                &mut Scratch::default(),
            )
            .unwrap();

            let filtered = [0, 1].map(|pass| {
                let params = PARAMS[usize::from(set)][pass];
                if params.0 > 0 {
                    expected_box(&source, pass, params, width)
                } else {
                    samples.iter().map(|sample| (*sample).into() << 4).collect()
                }
            });
            for (position, value) in out.iter().enumerate() {
                let sample = samples[position].into() << 4;
                let sum = -32 * filtered[0][position] + 90 * sample + 70 * filtered[1][position];
                let expected = ((sum + 1024) >> 11).clamp(0, (1 << bit_depth) - 1);
                assert_eq!((*value).into(), expected, "set {set}, position {position}");
            }
        }
    }

    #[test]
    fn follows_the_specification() {
        check::<u8>(8);
        check::<u16>(10);
    }
}
