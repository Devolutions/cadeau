//! Combination of two predictions: sections 7.11.3.9 to 7.11.3.15 of the specification.

use std::sync::OnceLock;

use wide::{i16x8, i32x4};

use super::inter::Half;
use super::{round2, MAX_BLOCK};
use crate::memory::{reserve, OutOfMemory};
use crate::sample::Sample;
use crate::types::BlockSize;
use crate::vector::{interleave, pack};

/// The two predictions of a block with two references. The rows have no space between them.
#[derive(Debug, Clone, Copy)]
pub struct Halves<'a> {
    pub first: &'a [Half],
    pub second: &'a [Half],
}

/// Bits that [`Half`] has more than the samples.
const HALF_BITS: u32 = 4;

impl Halves<'_> {
    /// Fills a block with the average of the predictions. `weights(row, column)` gives the weights of the first one for
    /// eight samples, from 0 to 64.
    #[inline(always)]
    fn write<S: Sample>(
        &self,
        (width, height): (usize, usize),
        bit_depth: u8,
        out: &mut [S],
        stride: usize,
        weights: impl Fn(usize, usize) -> i16x8,
    ) {
        const BITS: u32 = 6 + HALF_BITS;
        let offset = i32x4::splat((S::PAIR_OFFSET << 6) + (1 << BITS >> 1));
        let lines = self.first.chunks_exact(width).zip(self.second.chunks_exact(width));
        for ((row, out), (first, second)) in out.chunks_mut(stride).take(height).enumerate().zip(lines) {
            let parts = first.chunks(LANES).zip(second.chunks(LANES));
            for ((index, out), (first, second)) in out[..width].chunks_mut(LANES).enumerate().zip(parts) {
                let weights = weights(row, index * LANES);
                let samples = interleave(load_halves(first), load_halves(second));
                let factors = interleave(weights, i16x8::splat(64) - weights);
                let sum = |index: usize| (samples[index].dot(factors[index]) + offset) >> BITS as i32;
                let values = pack([sum(0), sum(1)]);
                if out.len() == LANES {
                    S::store_clipped::<8>(values, bit_depth, out);
                } else {
                    let mut samples = [S::default(); LANES];
                    S::store_clipped::<8>(values, bit_depth, &mut samples);
                    out.iter_mut().zip(samples).for_each(|(out, sample)| *out = sample);
                }
            }
        }
    }

    /// The average of the predictions.
    pub fn average<S: Sample>(&self, size: (usize, usize), bit_depth: u8, out: &mut [S], stride: usize) {
        self.weighted(8, size, bit_depth, out, stride);
    }

    /// The average with weights whose sum is 16. `weight` is the one of the first prediction.
    pub fn weighted<S: Sample>(&self, weight: i32, size: (usize, usize), bit_depth: u8, out: &mut [S], stride: usize) {
        let weights = i16x8::splat(4 * weight as i16);
        self.write(size, bit_depth, out, stride, |_, _| weights);
    }

    /// The average with the weights of a mask, which are those of the first prediction.
    pub fn masked<S: Sample>(&self, mask: Mask<'_>, size: (usize, usize), bit_depth: u8, out: &mut [S], stride: usize) {
        self.write(size, bit_depth, out, stride, |row, column| mask.load(row, column));
    }
}

const LANES: usize = 8;

/// Up to eight values. The other lanes are zeros.
#[inline(always)]
fn load_halves(values: &[Half]) -> i16x8 {
    match values.first_chunk::<LANES>() {
        Some(values) => i16x8::new(values.map(|value| value.0)),
        None => i16x8::new(std::array::from_fn(|index| {
            values.get(index).map_or(0, |value| value.0)
        })),
    }
}

/// Weights from 0 to 64 for each sample of a block.
#[derive(Debug, Clone, Copy)]
pub struct Mask<'a> {
    pub weights: &'a [u8],
    pub stride: usize,
    /// Whether the mask is for luma, and the block for chroma with half of the samples in both directions.
    pub is_halved: bool,
}

impl Mask<'_> {
    /// [`Self::at`] for eight samples.
    #[inline(always)]
    fn load(&self, row: usize, column: usize) -> i16x8 {
        if self.is_halved {
            let start = 2 * (row * self.stride + column);
            let line = |start: usize| u8::load(&self.weights[start..]);
            // The sums of the two rows, then those of the pairs of columns.
            let sums = [start, start + 8].map(|start| line(start) + line(start + self.stride));
            let pairs = sums.map(|sums| sums.dot(i16x8::splat(1)));
            (pack(pairs) + i16x8::splat(2)) >> 2
        } else {
            u8::load(&self.weights[row * self.stride + column..])
        }
    }

    #[inline(always)]
    fn at(&self, row: usize, column: usize) -> i32 {
        let weight = |position: usize| i32::from(self.weights[position]);
        if self.is_halved {
            let first = 2 * (row * self.stride + column);
            let second = first + self.stride;
            round2(
                weight(first) + weight(first + 1) + weight(second) + weight(second + 1),
                2,
            )
        } else {
            weight(row * self.stride + column)
        }
    }

    /// Blends samples into those of `out`. The weights are those of the samples in `out`.
    pub fn blend<S: Sample>(&self, other: &[S], (width, height): (usize, usize), out: &mut [S], stride: usize) {
        for (row, (out, other)) in out
            .chunks_mut(stride)
            .zip(other.chunks_exact(width))
            .take(height)
            .enumerate()
        {
            for (column, (out, other)) in out.iter_mut().zip(other).enumerate() {
                *out = mix(*out, *other, self.at(row, column));
            }
        }
    }
}

/// `weight * sample + (64 - weight) * other`, without the scale of the weight.
#[inline(always)]
fn mix<S: Sample>(sample: S, other: S, weight: i32) -> S {
    S::clip(round2(weight * sample.into() + (64 - weight) * other.into(), 6), 16)
}

/// Mask of the difference between two predictions: section 7.11.3.12.
pub fn difference_mask(halves: Halves<'_>, bit_depth: u8, is_inverse: bool, mask: &mut [u8]) {
    let shift = u32::from(bit_depth) - 8 + HALF_BITS;
    for ((first, second), weight) in halves.first.iter().zip(halves.second).zip(mask) {
        let difference = round2((i32::from(first.0) - i32::from(second.0)).abs(), shift);
        let value = (38 + difference / 16).min(64) as u8;
        *weight = if is_inverse { 64 - value } else { value };
    }
}

/// How the weight of the intra prediction decreases, for the blocks with both intra and inter prediction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FadeMode {
    Dc,
    Vertical,
    Horizontal,
    Smooth,
}

/// Mask of the intra prediction: section 7.11.3.13. The rows have no space between them.
pub fn fade_mask(mode: FadeMode, (width, height): (usize, usize), mask: &mut [u8]) {
    /// `Ii_Weights_1d`
    #[rustfmt::skip]
    const WEIGHTS: [u8; MAX_BLOCK] = [
        60, 58, 56, 54, 52, 50, 48, 47, 45, 44, 42, 41, 39, 38, 37, 35, 34, 33, 32, 31, 30, 29, 28, 27, 26, 25, 24, 23,
        22, 22, 21, 20, 19, 19, 18, 18, 17, 16, 16, 15, 15, 14, 14, 13, 13, 12, 12, 12, 11, 11, 10, 10, 10, 9, 9, 9, 8,
        8, 8, 8, 7, 7, 7, 7, 6, 6, 6, 6, 6, 5, 5, 5, 5, 5, 4, 4, 4, 4, 4, 4, 4, 4, 3, 3, 3, 3, 3, 3, 3, 3, 3, 2, 2, 2,
        2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
    ];
    let scale = MAX_BLOCK / width.max(height);
    for (row, line) in mask.chunks_exact_mut(width).take(height).enumerate() {
        for (column, weight) in line.iter_mut().enumerate() {
            *weight = match mode {
                FadeMode::Dc => 32,
                FadeMode::Vertical => WEIGHTS[row * scale],
                FadeMode::Horizontal => WEIGHTS[column * scale],
                FadeMode::Smooth => WEIGHTS[row.min(column) * scale],
            };
        }
    }
}

/// `get_obmc_mask()`: weights of the prediction of the block near its edge, against the one of the next block.
fn overlap_weights(length: usize) -> &'static [u8] {
    /// The weights of a length start there.
    #[rustfmt::skip]
    const WEIGHTS: [u8; 64] = [
        0, 0, 45, 64, 39, 50, 59, 64, 36, 42, 48, 53, 57, 61, 64, 64,
        34, 37, 40, 43, 46, 49, 52, 54, 56, 58, 60, 61, 64, 64, 64, 64,
        33, 35, 36, 38, 40, 41, 43, 44, 45, 47, 48, 50, 51, 52, 53, 55,
        56, 57, 58, 59, 60, 60, 61, 62, 64, 64, 64, 64, 64, 64, 64, 64,
    ];
    &WEIGHTS[length..2 * length]
}

/// Blends the prediction of the block above into the first rows.
pub fn overlap_above<S: Sample>(other: &[S], (width, height): (usize, usize), out: &mut [S], stride: usize) {
    let rows = out.chunks_mut(stride).zip(other.chunks_exact(width));
    for ((out, other), weight) in rows.zip(overlap_weights(height)) {
        for (out, other) in out.iter_mut().zip(other) {
            *out = mix(*out, *other, (*weight).into());
        }
    }
}

/// Blends the prediction of the block on the left into the first columns.
pub fn overlap_left<S: Sample>(other: &[S], (width, height): (usize, usize), out: &mut [S], stride: usize) {
    let weights = overlap_weights(width);
    for (out, other) in out.chunks_mut(stride).zip(other.chunks_exact(width)).take(height) {
        for ((out, other), weight) in out.iter_mut().zip(other).zip(weights) {
            *out = mix(*out, *other, (*weight).into());
        }
    }
}

/// Weight of the first prediction, from the distances of the frames: section 7.11.3.15. The sum of both is 16.
pub fn distance_weight(first_distance: i32, second_distance: i32) -> i32 {
    /// `Quant_Dist_Weight` and `Quant_Dist_Lookup`
    const LIMITS: [([i32; 2], [i32; 2]); 3] = [([2, 3], [9, 7]), ([2, 5], [11, 5]), ([2, 7], [12, 4])];
    let is_first_farther = second_distance <= first_distance;
    let order = usize::from(is_first_farther);
    if first_distance != 0 && second_distance != 0 {
        for (factors, weights) in LIMITS {
            let second = second_distance * factors[order];
            let first = first_distance * factors[1 - order];
            if if is_first_farther {
                second > first
            } else {
                second < first
            } {
                return weights[order];
            }
        }
    }
    [13, 3][order]
}

/// Masks of the wedges: section 7.11.3.11.
struct Wedges {
    weights: Vec<u8>,
    /// Start of the masks of each block size.
    starts: [Option<usize>; BlockSize::COUNT],
}

const WEDGES: usize = 16;

/// Whether the blocks of this size can have a wedge.
pub const fn has_wedge(size: BlockSize) -> bool {
    use BlockSize::{B16x16, B16x32, B16x8, B32x16, B32x32, B32x8, B8x16, B8x32, B8x8};
    matches!(
        size,
        B8x8 | B8x16 | B16x8 | B16x16 | B16x32 | B32x16 | B32x32 | B8x32 | B32x8
    )
}

static WEDGE_TABLE: OnceLock<Wedges> = OnceLock::new();

/// Makes the masks of the wedges, unless they are there. [`wedge_mask`] needs them.
pub fn prepare_wedges() -> Result<(), OutOfMemory> {
    if WEDGE_TABLE.get().is_none() {
        // Another thread can be faster. Its masks are the same.
        let _ = WEDGE_TABLE.set(Wedges::new()?);
    }
    Ok(())
}

/// Returns the mask of a wedge for luma, or `None` when the blocks of this size have none.
pub fn wedge_mask(size: BlockSize, is_inverse: bool, index: usize) -> Option<Mask<'static>> {
    let wedges = WEDGE_TABLE.get()?;
    let area = size.width() * size.height();
    let start = wedges.starts[size.index()]? + (index % WEDGES + WEDGES * usize::from(is_inverse)) * area;
    Some(Mask {
        weights: &wedges.weights[start..start + area],
        stride: size.width(),
        is_halved: false,
    })
}

impl Wedges {
    fn new() -> Result<Self, OutOfMemory> {
        const HORIZONTAL: u8 = 0;
        const VERTICAL: u8 = 1;
        const OBLIQUE_27: u8 = 2;
        const OBLIQUE_63: u8 = 3;
        const OBLIQUE_117: u8 = 4;
        const OBLIQUE_153: u8 = 5;
        /// `Wedge_Codebook`: the direction, and the position in 1/8 of the block. This has the ones of all shapes.
        const COMMON: [[(u8, usize, usize); 4]; 3] = [
            [
                (OBLIQUE_27, 4, 4),
                (OBLIQUE_63, 4, 4),
                (OBLIQUE_117, 4, 4),
                (OBLIQUE_153, 4, 4),
            ],
            [
                (OBLIQUE_27, 4, 2),
                (OBLIQUE_27, 4, 6),
                (OBLIQUE_153, 4, 2),
                (OBLIQUE_153, 4, 6),
            ],
            [
                (OBLIQUE_63, 2, 4),
                (OBLIQUE_63, 6, 4),
                (OBLIQUE_117, 2, 4),
                (OBLIQUE_117, 6, 4),
            ],
        ];
        const TALL: [(u8, usize, usize); 4] = [
            (HORIZONTAL, 4, 2),
            (HORIZONTAL, 4, 4),
            (HORIZONTAL, 4, 6),
            (VERTICAL, 4, 4),
        ];
        const WIDE: [(u8, usize, usize); 4] =
            [(VERTICAL, 2, 4), (VERTICAL, 4, 4), (VERTICAL, 6, 4), (HORIZONTAL, 4, 4)];
        const SQUARE: [(u8, usize, usize); 4] = [
            (HORIZONTAL, 4, 2),
            (HORIZONTAL, 4, 6),
            (VERTICAL, 2, 4),
            (VERTICAL, 6, 4),
        ];

        let mut weights = Vec::new();
        let mut starts = [None; BlockSize::COUNT];
        for &size in BlockSize::ALL.iter().filter(|size| has_wedge(**size)) {
            starts[size.index()] = Some(weights.len());
            let (width, height) = (size.width(), size.height());
            reserve(&mut weights, 2 * WEDGES * width * height)?;
            let own = match width.cmp(&height) {
                std::cmp::Ordering::Less => TALL,
                std::cmp::Ordering::Greater => WIDE,
                std::cmp::Ordering::Equal => SQUARE,
            };
            let wedges = || [COMMON[0], own, COMMON[1], COMMON[2]].into_iter().flatten();
            for is_inverse in [false, true] {
                for (direction, x, y) in wedges() {
                    let (x, y) = (32 - ((x * width) >> 3), 32 - ((y * height) >> 3));
                    let at = |row: usize, column: usize| master_weight(direction, y + row, x + column);
                    let row: usize = (0..width).map(|column| usize::from(at(0, column))).sum();
                    let column: usize = (1..height).map(|row| usize::from(at(row, 0))).sum();
                    let count = width + height - 1;
                    let is_flipped = (row + column + count / 2) / count < 32;
                    let samples = (0..height).flat_map(|row| (0..width).map(move |column| (row, column)));
                    weights.extend(samples.map(|(row, column)| {
                        let weight = at(row, column);
                        if is_flipped == is_inverse {
                            weight
                        } else {
                            64 - weight
                        }
                    }));
                }
            }
        }
        Ok(Self { weights, starts })
    }
}

/// `MasterMask`: weight at a position of a mask of 64x64.
fn master_weight(direction: u8, row: usize, column: usize) -> u8 {
    /// The weights that are neither 0 nor 64: they start at 28 for the oblique masks, and at 29 for the vertical one.
    const ODD: [u8; 8] = [1, 2, 6, 18, 37, 53, 60, 63];
    const EVEN: [u8; 8] = [1, 4, 11, 27, 46, 58, 62, 63];
    const VERTICAL: [u8; 6] = [2, 7, 21, 43, 57, 62];
    let ramp = |weights: &[u8], start: usize, position: usize| match position.checked_sub(start) {
        None => 0,
        Some(index) => weights.get(index).copied().unwrap_or(64),
    };
    // The ramp moves to the left by one sample every two rows.
    let oblique_63 = |row: usize, column: usize| {
        let position = (column + row.div_ceil(2)).saturating_sub(16);
        ramp(if row % 2 == 0 { &EVEN } else { &ODD }, 28, position)
    };
    match direction {
        0 => ramp(&VERTICAL, 29, row),
        1 => ramp(&VERTICAL, 29, column),
        2 => oblique_63(column, row),
        3 => oblique_63(row, column),
        4 => 64 - oblique_63(row, 63 - column),
        _ => 64 - oblique_63(column, 63 - row),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wedges_have_two_opposite_masks() {
        prepare_wedges().unwrap();
        for &size in BlockSize::ALL {
            for index in 0..WEDGES {
                let masks = [false, true].map(|is_inverse| wedge_mask(size, is_inverse, index));
                let [Some(first), Some(second)] = masks else {
                    assert!(!has_wedge(size));
                    continue;
                };
                assert!(first.weights.iter().zip(second.weights).all(|(a, b)| a + b == 64));
                assert!(first.weights.iter().min() != first.weights.iter().max());
            }
        }
    }

    #[test]
    fn blends_are_those_of_the_specification() {
        let mut value = 1u32;
        let mut next = |limit: u32| {
            value = value.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (value >> 16) % limit
        };
        // The values can be a little out of the range of the samples.
        let mut half = || Half(next(17000) as i16 - 9000);
        let (first, second): (Vec<_>, Vec<_>) = (0..32 * 8).map(|_| (half(), half())).unzip();
        let mut weights: Vec<u8> = (0..64 * 16).map(|index| (index * 37 % 65) as u8).collect();
        weights[..128].fill(64);
        for width in [4, 8, 16, 32] {
            let count = width * 8;
            let halves = Halves {
                first: &first[..count],
                second: &second[..count],
            };
            for is_halved in [false, true] {
                let mask_stride = width << usize::from(is_halved);
                let mask = Mask {
                    weights: &weights[..mask_stride * (8 << usize::from(is_halved))],
                    stride: mask_stride,
                    is_halved,
                };
                let expected = |weight: &dyn Fn(usize) -> i32| -> Vec<u16> {
                    let blend = |index: usize| {
                        let [a, b] = [first[index], second[index]].map(|half| i32::from(half.0) + u16::PAIR_OFFSET);
                        u16::clip(round2(weight(index) * a + (64 - weight(index)) * b, 10), 10)
                    };
                    (0..count).map(blend).collect()
                };
                let mut out = vec![0u16; count];
                halves.masked(mask, (width, 8), 10, &mut out, width);
                assert_eq!(out, expected(&|index| mask.at(index / width, index % width)));
                halves.weighted(13, (width, 8), 10, &mut out, width);
                assert_eq!(out, expected(&|_| 52));
                halves.average((width, 8), 10, &mut out, width);
                assert_eq!(out, expected(&|_| 32));
            }
        }
    }

    #[test]
    fn nearest_frame_has_the_largest_weight() {
        assert_eq!(distance_weight(1, 1), 7);
        assert_eq!(distance_weight(1, 4), 13);
        assert_eq!(distance_weight(4, 1), 3);
        assert_eq!(distance_weight(0, 2), 13);
    }
}
