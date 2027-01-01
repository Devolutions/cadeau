//! Prediction with a warped motion: sections 7.11.3.5 to 7.11.3.8 of the specification.

use bytemuck::cast;
use wide::{i16x8, i32x4};

use super::inter::{Output, ReferencePlane, SourceBuffer};
use super::round2;
use crate::sample::Sample;
use crate::tables::filters::WARP;
use crate::types::MotionVector;
use crate::vector::{load, pack, round, transpose4};

/// Fraction bits of the parameters.
const PARAM_BITS: u32 = 16;
const ONE: i32 = 1 << PARAM_BITS;
/// Fraction bits of a position whose difference with 1 selects the filter.
const FILTER_SHIFT: u32 = 10;

/// `gm_params` or `LocalWarpParams`: the offsets of the columns and of the rows, then the factors.
pub type WarpParams = [i32; 6];

/// `Round2Signed()`
fn divide(value: i64, bits: u32) -> i64 {
    let half = (1 << bits) >> 1;
    if value < 0 {
        -((-value + half) >> bits)
    } else {
        (value + half) >> bits
    }
}

/// Factor and shift that replace a division: `divFactor` and `divShift`. The divisor must not be 0.
fn reciprocal(divisor: i64) -> (i64, u32) {
    let magnitude = divisor.unsigned_abs();
    let log2 = magnitude.ilog2();
    let rest = (magnitude - (1 << log2)) as i64;
    let index = if log2 > 8 {
        divide(rest, log2 - 8)
    } else {
        rest << (8 - log2)
    };
    // `Div_Lut`
    let factor = ((1 << 22) + (256 + index) / 2) / (256 + index);
    (factor * divisor.signum(), log2 + 14)
}

/// The two shears that make a warp.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shear {
    alpha: i32,
    beta: i32,
    gamma: i32,
    delta: i32,
}

impl Shear {
    /// Setup shear process. Returns `None` when the warp is too strong for the filters.
    pub fn new(params: &WarpParams) -> Option<Self> {
        if params[2] <= 0 {
            return None;
        }
        let limit = |value: i64| {
            let value = value.clamp(-32768, 32767);
            (divide(value, 6) << 6) as i32
        };
        let [_, _, xx, xy, yx, yy] = params.map(i64::from);
        let one = i64::from(ONE);
        let (factor, shift) = reciprocal(xx);
        let shear = Self {
            alpha: limit(xx - one),
            beta: limit(xy),
            gamma: limit(divide((yx << PARAM_BITS) * factor, shift)),
            delta: limit(yy - divide(xy * yx * factor, shift) - one),
        };
        let is_valid =
            4 * shear.alpha.abs() + 7 * shear.beta.abs() < ONE && 4 * shear.gamma.abs() + 4 * shear.delta.abs() < ONE;
        is_valid.then_some(shear)
    }
}

/// Predicts a block of 8x8 samples. `x` and `y` are its position in the plane.
pub fn predict<S: Sample, O: Output<S>>(
    reference: &ReferencePlane<'_, S>,
    params: &WarpParams,
    shear: &Shear,
    (x, y): (usize, usize),
    is_halved: bool,
    bit_depth: u8,
    buffer: &mut SourceBuffer<S>,
    out: &mut [O],
    out_stride: usize,
) {
    // The middle of the block, in luma samples.
    let halved = u32::from(is_halved);
    let (x, y) = (((x + 4) as i64) << halved, ((y + 4) as i64) << halved);
    let project = |offset: i32, by_x: i32, by_y: i32| {
        let position = (i64::from(by_x) * x + i64::from(by_y) * y + i64::from(offset)) >> halved;
        // Farther than this, all the samples are those of the edge.
        let whole = (position >> PARAM_BITS).clamp(-(1 << 20), 1 << 20) as i32;
        (whole, (position & i64::from(ONE - 1)) as i32)
    };
    let (column, x_fraction) = project(params[0], params[2], params[3]);
    let (row, y_fraction) = project(params[1], params[4], params[5]);
    let source = reference.region(column - 7, row - 7, (15, 15), buffer);
    let filter = |position: i32| i16x8::new(WARP[(round2(position, FILTER_SHIFT) + 64) as usize]);

    // The last line only completes the vectors.
    let mut lines = [[i16x8::ZERO; 8]; 2];
    for ((i, line), samples) in (-7..).zip(lines.iter_mut().flatten()).zip(source.rows().take(15)) {
        let start = x_fraction + shear.beta * i;
        let samples = &samples[..15];
        let sums = std::array::from_fn(|j| S::load(&samples[j..]).dot(filter(start + shear.alpha * (j as i32 - 4))));
        // Eight products of 10-bit samples need 15 bits after this.
        *line = pack(add_each(sums).map(|sums| round(sums, 3)));
    }
    // The values of a column come one after the other, for the vertical filters.
    let [first, last] = lines.map(i16x8::transpose);
    let columns: [[i16; 16]; 8] = std::array::from_fn(|column| cast([first[column], last[column]]));
    for ((i, out), row) in (-4..).zip(out.chunks_mut(out_stride)).zip(0..8) {
        let start = y_fraction + shear.delta * i;
        let sums = std::array::from_fn(|j| load(&columns[j][row..]).dot(filter(start + shear.gamma * (j as i32 - 4))));
        let values = add_each(sums).map(|sums| round(sums, O::SHIFT as i32 + 1) - i32x4::splat(O::OFFSET));
        O::store::<8>(pack(values), bit_depth, out);
    }
}

/// Returns the sum of the lanes of each vector.
#[inline(always)]
fn add_each(sums: [i32x4; 8]) -> [i32x4; 2] {
    let [a, b, c, d, e, f, g, h] = sums;
    [[a, b, c, d], [e, f, g, h]].map(|sums| {
        let [a, b, c, d] = transpose4(sums);
        a + b + c + d
    })
}

/// A position in this frame, and the matching one in the reference: `CandList`. They are in 1/8 of a sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WarpSample {
    pub row: i32,
    pub column: i32,
    pub reference_row: i32,
    pub reference_column: i32,
}

/// Warp estimation process: finds the warp that fits the motion of the blocks around best.
///
/// `middle_x` and `middle_y` are the position of the sample before the middle of the block.
pub fn estimate(samples: &[WarpSample], mv: MotionVector, (middle_x, middle_y): (i32, i32)) -> Option<WarpParams> {
    /// Longest difference between the motions, in 1/8 of a sample.
    const MAX_DIFFERENCE: i32 = 256;
    const MAX_OFFSET: i64 = 1 << 23;
    const MAX_FACTOR: i64 = 1 << 13;

    let product = |a: i32, b: i32| i64::from(((a * b) >> 2) + a + b);
    let (mut a00, mut a01, mut a11) = (0, 0, 0);
    let (mut bx, mut by) = ([0; 2], [0; 2]);
    for sample in samples {
        let (sy, sx) = (sample.row - middle_y * 8, sample.column - middle_x * 8);
        let dy = sample.reference_row - middle_y * 8 - i32::from(mv.row);
        let dx = sample.reference_column - middle_x * 8 - i32::from(mv.column);
        if (sx - dx).abs() < MAX_DIFFERENCE && (sy - dy).abs() < MAX_DIFFERENCE {
            a00 += product(sx, sx) + 8;
            a01 += product(sx, sy) + 4;
            a11 += product(sy, sy) + 8;
            bx[0] += product(sx, dx) + 8;
            bx[1] += product(sy, dx) + 4;
            by[0] += product(sx, dy) + 4;
            by[1] += product(sy, dy) + 8;
        }
    }

    let determinant = a00 * a11 - a01 * a01;
    if determinant == 0 {
        return None;
    }
    let (mut factor, shift) = reciprocal(determinant);
    if shift < PARAM_BITS {
        factor <<= PARAM_BITS - shift;
    }
    let shift = shift.saturating_sub(PARAM_BITS);
    let one = i64::from(ONE);
    let solve = |value: i64, middle: i64| {
        let value = divide_wide(i128::from(value) * i128::from(factor), shift);
        value.clamp(middle - MAX_FACTOR + 1, middle + MAX_FACTOR - 1)
    };
    let xx = solve(a11 * bx[0] - a01 * bx[1], one);
    let xy = solve(a00 * bx[1] - a01 * bx[0], 0);
    let yx = solve(a11 * by[0] - a01 * by[1], 0);
    let yy = solve(a00 * by[1] - a01 * by[0], one);

    let (middle_x, middle_y) = (i64::from(middle_x), i64::from(middle_y));
    let offset = |mv: i16, by_x: i64, by_y: i64| {
        let offset = i64::from(mv) * (1 << (PARAM_BITS - 3)) - (middle_x * by_x + middle_y * by_y);
        offset.clamp(-MAX_OFFSET, MAX_OFFSET - 1)
    };
    let x = offset(mv.column, xx - one, xy);
    let y = offset(mv.row, yx, yy - one);
    Some([x, y, xx, xy, yx, yy].map(|value| value as i32))
}

/// `Round2Signed()`, limited to 64 bits. Damaged streams can have large values.
fn divide_wide(value: i128, bits: u32) -> i64 {
    let magnitude = (value.abs() + ((1 << bits) >> 1)) >> bits;
    let magnitude = magnitude.min(i64::MAX.into()) as i64;
    if value < 0 {
        -magnitude
    } else {
        magnitude
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_warp_keeps_the_samples() {
        let samples: Vec<u8> = (0..40 * 40).map(|i| (i % 40 * 3 + i / 40 * 2) as u8).collect();
        let reference = ReferencePlane {
            samples: &samples,
            stride: 40,
            width: 40,
            height: 40,
        };
        let params = [0, 0, ONE, 0, 0, ONE];
        let shear = Shear::new(&params).unwrap();
        for (x, y) in [(0, 0), (16, 8), (32, 32)] {
            let mut out = [0u8; 64];
            let mut buffer = SourceBuffer::new().unwrap();
            predict(&reference, &params, &shear, (x, y), false, 8, &mut buffer, &mut out, 8);
            for (row, out) in out.chunks(8).enumerate() {
                assert_eq!(out, &samples[(y + row) * 40 + x..][..8]);
            }
        }
    }

    #[test]
    fn same_motion_everywhere_gives_a_translation() {
        let mv = MotionVector { row: 12, column: -20 };
        let samples = [(60, 100), (180, 100), (60, 220), (190, 230)].map(|(row, column)| WarpSample {
            row,
            column,
            reference_row: row + 12,
            reference_column: column - 20,
        });
        let params = estimate(&samples, mv, (15, 15)).unwrap();
        // The method is not exact.
        for (value, expected) in params[2..].iter().zip([ONE, 0, 0, ONE]) {
            assert!((value - expected).abs() < 700, "{params:?}");
        }
        assert!(Shear::new(&params).is_some());
    }
}
