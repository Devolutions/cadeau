//! Differences with the intra predictions whose rows or columns are all the same.
//!
//! The Hadamard transform of these predictions only has a few values that are not zero: those of the first row, of the
//! first column, or just the first one. So one transform of the source is enough for all of them. The other values are
//! those of the source, whatever the prediction is.

use wide::{i16x8, i32x4, u8x16};

use super::distortion::{sad_of_lines, sad_with_row, satd};
use crate::common::lanes::{even_columns, load, narrow_i32, odd_columns, widen_first, widen_last};

/// The costs of the predictions of a source block of 16x16 or 8x8. The stride is the size of the block.
pub(super) struct FlatCosts<'a, const N: usize> {
    source: &'a [u8],
    /// `None` for the sums of absolute differences without a transform.
    transform: Option<SourceTransform<N>>,
}

impl<'a, const N: usize> FlatCosts<'a, N> {
    #[inline]
    pub(super) fn new(source: &'a [u8], use_transform: bool) -> Self {
        FlatCosts {
            source,
            transform: use_transform.then(|| SourceTransform::new(source)),
        }
    }

    /// The cost with rows that are all the same.
    #[inline]
    pub(super) fn vertical(&self, above: &[u8; N]) -> i32 {
        match &self.transform {
            Some(transform) => transform.cost_of_vertical(above),
            None => sad_with_row::<N, N>(self.source, N, above),
        }
    }

    /// The cost with columns that are all the same.
    #[inline]
    pub(super) fn horizontal(&self, left: &[u8; N]) -> i32 {
        match &self.transform {
            Some(transform) => transform.cost_of_horizontal(left),
            None => sad_of_lines::<N>(self.source, |y| load_all(&[left[y]; N])),
        }
    }

    /// The cost with four squares that each have a single value.
    #[inline]
    pub(super) fn dc(&self, dc: [[u8; 2]; 2]) -> i32 {
        match &self.transform {
            Some(transform) => transform.cost_of_dc(dc),
            None => {
                let rows = dc.map(|[a, b]| {
                    let row: [u8; N] = std::array::from_fn(|x| if x < N / 2 { a } else { b });
                    load_all(&row)
                });
                sad_of_lines::<N>(self.source, |y| rows[2 * y / N])
            }
        }
    }
}

/// A row of 16 or 8 samples.
#[inline(always)]
fn load_all<const N: usize>(row: &[u8; N]) -> u8x16 {
    if N == 16 {
        load::<16>(row)
    } else {
        load::<8>(row)
    }
}

/// The transform of a source block.
struct SourceTransform<const N: usize> {
    /// Sum of all the absolute values.
    total: i32,
    /// For each four rows, the sums of the columns of the 4x4 blocks.
    columns: [[i16x8; 2]; 4],
    /// Sums of the rows of the 4x4 blocks: four rows from the top, and from the middle in the last lanes. Then the same
    /// for the next four rows, if there are 16.
    rows: [[i16x8; 4]; 2],
}

impl<const N: usize> SourceTransform<N> {
    /// The lanes of the blocks that exist, in each half.
    const BLOCKS: i16x8 = {
        let last = if N == 16 { -1 } else { 0 };
        i16x8::new([-1, -1, last, last, -1, -1, last, last])
    };

    #[inline]
    fn new(source: &[u8]) -> Self {
        let mut columns = [[i16x8::ZERO; 2]; 4];
        let mut sums = [i32x4::ZERO; 16];
        for (y, row) in source.chunks_exact(N).take(N).enumerate() {
            let row = load_all::<N>(row.try_into().expect("the chunk has this length"));
            columns[y / 4][0] += widen_first(row);
            columns[y / 4][1] += widen_last(row);
            sums[y] = (even_columns(row) + odd_columns(row)).dot(i16x8::splat(1));
        }
        let mut rows = [[i16x8::ZERO; 4]; 2];
        for y in 0..N / 2 {
            rows[y / 4][y % 4] = narrow_i32(sums[y], sums[y + N / 2]);
        }
        SourceTransform {
            total: 2 * satd_of_source::<N>(source),
            columns,
            rows,
        }
    }

    /// `satd` with rows that are all the same.
    #[inline]
    fn cost_of_vertical(&self, above: &[u8; N]) -> i32 {
        let above = load_all(above);
        // The sums of four rows of the prediction.
        let prediction = [widen_first(above) << 2, widen_last(above) << 2];
        let mut change = i32x4::ZERO;
        for sums in &self.columns[..N / 4] {
            for (sums, prediction) in sums.iter().zip(prediction).take(N / 8) {
                change += transform_across(*sums - prediction) - transform_across(*sums);
            }
        }
        (self.total + change.reduce_add()) >> 1
    }

    /// `satd` with columns that are all the same.
    #[inline]
    fn cost_of_horizontal(&self, left: &[u8; N]) -> i32 {
        let mut change = i32x4::ZERO;
        for (i, sums) in self.rows[..N / 8].iter().enumerate() {
            let mut differences = *sums;
            for (y, sums) in differences.iter_mut().enumerate() {
                let sum = |y: usize| 4 * i16::from(left[y]);
                let (a, b) = (sum(4 * i + y), sum(4 * i + y + N / 2));
                *sums -= i16x8::new([a, a, a, a, b, b, b, b]) & Self::BLOCKS;
            }
            change += transform_down(differences) - transform_down(*sums);
        }
        (self.total + change.reduce_add()) >> 1
    }

    /// `satd` with four squares that each have a single value.
    #[inline]
    fn cost_of_dc(&self, dc: [[u8; 2]; 2]) -> i32 {
        let mut change = i32x4::ZERO;
        for (i, [a, b, c, d]) in self.rows[..N / 8].iter().copied().enumerate() {
            let sums = a + b + c + d;
            // The blocks of four rows, and those of four other rows.
            let blocks = |row: usize| {
                let half = dc[row * 2 / (N / 4)];
                std::array::from_fn::<i16, 4, _>(|x| 16 * i16::from(half[(x * 8 / N) % 2]))
            };
            let ([a, b, c, d], [e, f, g, h]) = (blocks(i), blocks(i + N / 8));
            let differences = sums - (i16x8::new([a, b, c, d, e, f, g, h]) & Self::BLOCKS);
            change += (absolute(differences) - absolute(sums)).dot(i16x8::splat(1));
        }
        (self.total + change.reduce_add()) >> 1
    }
}

#[inline(always)]
fn satd_of_source<const N: usize>(source: &[u8]) -> i32 {
    if N == 16 {
        satd::<16, 16>(source, 16, &[0; 256], 16)
    } else {
        satd::<8, 8>(source, 8, &[0; 64], 8)
    }
}

#[inline(always)]
fn absolute(values: i16x8) -> i16x8 {
    values.max(-values)
}

/// Sums of the absolute values of the transforms of each four lanes.
#[inline(always)]
fn transform_across(values: i16x8) -> i32x4 {
    let (add, subtract) = (i16x8::splat(1), i16x8::new([1, -1, 1, -1, 1, -1, 1, -1]));
    let values = absolute(narrow_i32(values.dot(add), values.dot(subtract)));
    // `|a + b| + |a - b| = |a| + |b| + ||a| - |b||`
    values.dot(add) + values.dot(subtract).abs()
}

/// Sums of the absolute values of the transforms of the lanes of four vectors.
#[inline(always)]
fn transform_down([a, b, c, d]: [i16x8; 4]) -> i32x4 {
    // `|a + b| + |a - b|` is twice the largest of `|a|` and `|b|`.
    let largest = |a: i16x8, b: i16x8| a.max(b).max(-a.min(b));
    (largest(a + b, c + d) + largest(a - b, c - d)).dot(i16x8::splat(2))
}

#[cfg(test)]
mod tests {
    use super::super::distortion::sad;
    use super::*;
    use crate::common::test_samples;

    fn check<const N: usize>(samples: &[u8], use_transform: bool, cost: fn(&[u8], &[u8]) -> i32) {
        let (source, around) = samples.split_at(N * N);
        let costs = FlatCosts::<N>::new(source, use_transform);
        let around: &[u8; N] = around[..N].try_into().expect("it has this length");
        let expected = |prediction: &dyn Fn(usize, usize) -> u8| {
            let prediction: Vec<u8> = (0..N * N).map(|i| prediction(i % N, i / N)).collect();
            cost(source, &prediction)
        };
        assert_eq!(costs.vertical(around), expected(&|x, _| around[x]));
        assert_eq!(costs.horizontal(around), expected(&|_, y| around[y]));
        let dc = [[around[0], around[1]], [around[2], around[3]]];
        assert_eq!(costs.dc(dc), expected(&|x, y| dc[y / (N / 2)][x / (N / 2)]));
    }

    #[test]
    fn costs_are_those_of_the_predictions() {
        for start in 0..100 {
            for samples in test_samples(400) {
                check::<16>(&samples[start..], true, |a, b| satd::<16, 16>(a, 16, b, 16));
                check::<8>(&samples[start..], true, |a, b| satd::<8, 8>(a, 8, b, 8));
                check::<16>(&samples[start..], false, |a, b| sad::<16, 16>(a, 16, b, 16));
                check::<8>(&samples[start..], false, |a, b| sad::<8, 8>(a, 8, b, 8));
            }
        }
        check::<16>(&[255; 300], true, |a, b| satd::<16, 16>(a, 16, b, 16));
    }
}
