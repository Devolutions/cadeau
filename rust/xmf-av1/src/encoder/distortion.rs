//! Differences between blocks of samples.

use bytemuck::cast;
#[cfg(any(test, not(target_feature = "simd128")))]
use wide::u64x2;
use wide::{i16x8, i32x4, u8x16};

use super::samples::Samples;
#[cfg(target_feature = "simd128")]
use crate::simd128;
use crate::vector::{self, widen_first, widen_last};

/// Calls a function with the width as a constant. Blocks have these widths only.
macro_rules! with_width {
    ($width:expr, $W:ident => $call:expr) => {
        match $width {
            4 => {
                const $W: usize = 4;
                $call
            }
            8 => {
                const $W: usize = 8;
                $call
            }
            16 => {
                const $W: usize = 16;
                $call
            }
            32 => {
                const $W: usize = 32;
                $call
            }
            64 => {
                const $W: usize = 64;
                $call
            }
            _ => {
                const $W: usize = 128;
                $call
            }
        }
    };
}
pub(super) use with_width;

/// Sum of the absolute differences of two blocks.
pub fn sad(a: Samples<'_>, b: Samples<'_>, (width, height): (usize, usize)) -> u32 {
    #[inline(always)]
    fn sum<const W: usize>(a: Samples<'_>, b: Samples<'_>, height: usize) -> u32 {
        let mut sums = AbsoluteSums::ZERO;
        for (a, b) in a.rows::<W>().zip(b.rows::<W>()).take(height) {
            for (a, b) in vectors(a).zip(vectors(b)) {
                sums += absolute_differences(a, b);
            }
        }
        total(sums)
    }
    with_width!(width, W => sum::<W>(a, b, height))
}

/// The same for four blocks that are compared with one.
pub fn four_sads(source: Samples<'_>, others: [Samples<'_>; 4], (width, height): (usize, usize)) -> [u32; 4] {
    #[inline(always)]
    fn sums<const W: usize>(source: Samples<'_>, others: [Samples<'_>; 4], height: usize) -> [u32; 4] {
        let [a, b, c, d] = others.map(|other| other.rows::<W>());
        let mut sums = [AbsoluteSums::ZERO; 4];
        for ((((source, a), b), c), d) in source.rows::<W>().zip(a).zip(b).zip(c).zip(d).take(height) {
            for (sum, other) in sums.iter_mut().zip([a, b, c, d]) {
                for (source, other) in vectors(source).zip(vectors(other)) {
                    *sum += absolute_differences(source, other);
                }
            }
        }
        sums.map(total)
    }
    with_width!(width, W => sums::<W>(source, others, height))
}

/// Whether two blocks have the same samples.
pub fn is_equal(a: Samples<'_>, b: Samples<'_>, (width, height): (usize, usize)) -> bool {
    #[inline(always)]
    fn compare<const W: usize>(a: Samples<'_>, b: Samples<'_>, height: usize) -> bool {
        a.rows::<W>().zip(b.rows::<W>()).take(height).all(|(a, b)| a == b)
    }
    with_width!(width, W => compare::<W>(a, b, height))
}

/// Sum of the squares of the differences of two blocks.
pub fn squared_error(a: Samples<'_>, b: Samples<'_>, (width, height): (usize, usize)) -> u64 {
    #[inline(always)]
    fn sum<const W: usize>(a: Samples<'_>, b: Samples<'_>, height: usize) -> u64 {
        let mut total = 0;
        for (a, b) in a.rows::<W>().zip(b.rows::<W>()).take(height) {
            // The sum of a row fits in 32 bits.
            let mut sums = i32x4::ZERO;
            for (a, b) in vectors(a).zip(vectors(b)) {
                let low = widen_first(a) - widen_first(b);
                sums += low.dot(low);
                if W >= 16 {
                    let high = widen_last(a) - widen_last(b);
                    sums += high.dot(high);
                }
            }
            total += vector::total(sums) as u64;
        }
        total
    }
    with_width!(width, W => sum::<W>(a, b, height))
}

/// Writes `source - prediction` in rows of `width` values.
pub fn subtract(source: Samples<'_>, prediction: Samples<'_>, (width, height): (usize, usize), out: &mut [i16]) {
    #[inline(always)]
    fn differences<const W: usize>(source: Samples<'_>, prediction: Samples<'_>, height: usize, out: &mut [i16]) {
        let rows = source.rows::<W>().zip(prediction.rows::<W>()).take(height);
        for ((source, prediction), out) in rows.zip(out.chunks_exact_mut(W)) {
            for ((out, source), prediction) in out.chunks_mut(16).zip(vectors(source)).zip(vectors(prediction)) {
                let low = widen_first(source) - widen_first(prediction);
                let high = widen_last(source) - widen_last(prediction);
                let count = out.len();
                out.copy_from_slice(&cast::<_, [i16; 16]>([low, high])[..count]);
            }
        }
    }
    with_width!(width, W => differences::<W>(source, prediction, height, out));
}

/// Sum of the absolute values of a residual. Its length is a multiple of 8.
pub fn absolute_sum(residual: &[i16]) -> u32 {
    let mut sum = i32x4::ZERO;
    for values in residual.chunks_exact(8) {
        sum += load(values).abs().dot(i16x8::ONE);
    }
    vector::total(sum) as u32
}

/// Sum of the products of two residuals, whose number of samples is a multiple of 8.
pub fn product(a: &[i16], b: &[i16]) -> i32 {
    let mut sums = i32x4::ZERO;
    for (a, b) in a.chunks_exact(8).zip(b.chunks_exact(8)) {
        sums += load(a).dot(load(b));
    }
    vector::total(sums)
}

/// Estimates the squared error that a transform of 64x64 always leaves in a residual, whatever the quantizer is: the stream
/// only has the quarter of the coefficients with the lowest frequencies.
///
/// It comes from the differences between samples next to each other, with a factor that fits sharp edges.
pub fn lost_energy(residual: &[i16]) -> u32 {
    const SIDE: usize = 64;

    let mut sums = i32x4::ZERO;
    let mut add = |a: &[i16], b: &[i16]| {
        for (a, b) in a.chunks_exact(8).zip(b.chunks_exact(8)) {
            let difference = load(a) - load(b);
            sums += difference.dot(difference);
        }
    };
    for (y, row) in residual.chunks_exact(SIDE).enumerate() {
        add(&row[..SIDE - 8], &row[1..]);
        // The last vector has no sample after it, so it overlaps the one before.
        add(&row[SIDE - 9..SIDE - 1], &row[SIDE - 8..]);
        if let Some(next) = residual.get((y + 1) * SIDE..(y + 2) * SIDE) {
            add(row, next);
        }
    }
    let sum: u64 = sums.to_array().into_iter().map(|sum| u64::from(sum as u32)).sum();
    (sum * 5 / 32) as u32
}

/// Sum of the absolute values of a residual after Hadamard transforms of 8x8, or 4x4 when a side has 4 samples.
///
/// It has the scale of [`sad`], and says better how many bits the residual takes.
pub fn transformed_sum(residual: &[i16], (width, height): (usize, usize)) -> u32 {
    if width == 4 || height == 4 {
        let mut sum = 0;
        for rows in residual.chunks_exact(4 * width).take(height / 4) {
            for x in (0..width).step_by(4) {
                sum += hadamard4(std::array::from_fn(|y| {
                    std::array::from_fn(|column| i32::from(rows[y * width + x + column]))
                }));
            }
        }
        return sum.div_ceil(2);
    }
    let mut sum = 0;
    for rows in residual.chunks_exact(8 * width).take(height / 8) {
        for x in (0..width).step_by(8) {
            sum += hadamard8(std::array::from_fn(|y| load(&rows[y * width + x..])));
        }
    }
    sum.div_ceil(4)
}

#[inline(always)]
fn hadamard8(rows: [i16x8; 8]) -> u32 {
    #[inline(always)]
    fn pass(x: [i16x8; 8]) -> [i16x8; 8] {
        let a = [
            x[0] + x[4],
            x[1] + x[5],
            x[2] + x[6],
            x[3] + x[7],
            x[0] - x[4],
            x[1] - x[5],
            x[2] - x[6],
            x[3] - x[7],
        ];
        let b = [
            a[0] + a[2],
            a[1] + a[3],
            a[0] - a[2],
            a[1] - a[3],
            a[4] + a[6],
            a[5] + a[7],
            a[4] - a[6],
            a[5] - a[7],
        ];
        [
            b[0] + b[1],
            b[0] - b[1],
            b[2] + b[3],
            b[2] - b[3],
            b[4] + b[5],
            b[4] - b[5],
            b[6] + b[7],
            b[6] - b[7],
        ]
    }
    let lines = pass(i16x8::transpose(pass(rows)));
    // The values have up to 15 bits.
    let sum = lines
        .iter()
        .fold(i32x4::ZERO, |sum, line| sum + line.abs().dot(i16x8::ONE));
    vector::total(sum) as u32
}

fn hadamard4(rows: [[i32; 4]; 4]) -> u32 {
    fn pass(x: [[i32; 4]; 4]) -> [[i32; 4]; 4] {
        std::array::from_fn(|line| {
            let [a, b, c, d] = x.map(|row| row[line]);
            [a + b + c + d, a - b + c - d, a + b - c - d, a - b - c + d]
        })
    }
    pass(pass(rows))
        .iter()
        .flatten()
        .map(|value| value.unsigned_abs())
        .sum()
}

#[inline(always)]
fn load(values: &[i16]) -> i16x8 {
    i16x8::new(*values.first_chunk().expect("the row has 8 values"))
}

/// Cuts a row in vectors. Rows of less than 16 samples are completed with zeros.
#[inline(always)]
pub fn vectors<const W: usize>(row: &[u8; W]) -> impl Iterator<Item = u8x16> + '_ {
    row.chunks(16).map(|part| {
        if let Some(part) = part.first_chunk() {
            u8x16::new(*part)
        } else if let Some(part) = part.first_chunk::<8>() {
            cast([u64::from_ne_bytes(*part), 0])
        } else {
            let part = part.first_chunk().expect("the row has 4 samples");
            cast([u32::from_ne_bytes(*part), 0, 0, 0])
        }
    })
}

/// Absolute differences, whose sum is the sum of the lanes.
#[inline(always)]
fn absolute_differences(a: u8x16, b: u8x16) -> AbsoluteSums {
    #[cfg(target_feature = "sse2")]
    let sums = cast(safe_arch::sum_of_u8_abs_diff_m128i(cast(a), cast(b)));
    #[cfg(target_feature = "simd128")]
    let sums = simd128::absolute_differences(a, b);
    #[cfg(not(any(target_feature = "sse2", target_feature = "simd128")))]
    let sums = portable_absolute_differences(a, b);
    sums
}

#[cfg(any(test, not(any(target_feature = "sse2", target_feature = "simd128"))))]
#[inline(always)]
fn portable_absolute_differences(a: u8x16, b: u8x16) -> u64x2 {
    let differences = a.saturating_sub(b) | b.saturating_sub(a);
    let sums = (widen_first(differences) + widen_last(differences)).dot(i16x8::ONE);
    let [a, b, c, d]: [u32; 4] = cast(sums);
    u64x2::new([u64::from(a + b), u64::from(c + d)])
}

/// Sums of absolute differences. The instructions of the processors do not give the same lanes.
#[cfg(not(target_feature = "simd128"))]
type AbsoluteSums = u64x2;
#[cfg(target_feature = "simd128")]
type AbsoluteSums = i32x4;

/// Sum of the lanes, which has 32 bits.
#[inline(always)]
fn total(sums: AbsoluteSums) -> u32 {
    #[cfg(not(target_feature = "simd128"))]
    let total = {
        let [a, b] = sums.to_array();
        (a + b) as u32
    };
    #[cfg(target_feature = "simd128")]
    let total = vector::total(sums) as u32;
    total
}

#[cfg(test)]
mod tests {
    use super::*;

    const STRIDE: usize = 131;

    fn planes() -> [Vec<u8>; 2] {
        let mut number = 0x1234_5678u32;
        [0, 1].map(|_| {
            let mut next = || {
                number ^= number << 13;
                number ^= number >> 17;
                number ^= number << 5;
                (number >> 9) as u8
            };
            (0..STRIDE * 130).map(|_| next()).collect()
        })
    }

    #[test]
    fn blocks_are_compared_like_samples() {
        let [a, b] = planes();
        for width in [4, 8, 16, 32, 64, 128] {
            for height in [4, 8, 16, 32, 64, 128] {
                let size = (width, height);
                let pairs = (0..height).flat_map(|y| (0..width).map(move |x| y * STRIDE + x));
                let differences = pairs.map(|index| i64::from(a[index + 1]) - i64::from(b[index + 2]));
                let (view_a, view_b) = (Samples::new(&a, STRIDE).at(1, 0), Samples::new(&b, STRIDE).at(2, 0));
                let sum: i64 = differences.clone().map(i64::abs).sum();
                assert_eq!(i64::from(sad(view_a, view_b, size)), sum);
                let others = [view_b, view_a, view_b.at(0, 1), view_b];
                let sums = others.map(|other| sad(view_a, other, size));
                assert_eq!(four_sads(view_a, others, size), sums);
                let squares: i64 = differences.clone().map(|difference| difference * difference).sum();
                assert_eq!(squared_error(view_a, view_b, size) as i64, squares);
                assert!(is_equal(view_a, view_a, size) && !is_equal(view_a, view_b, size));

                let mut residual = vec![0; width * height];
                subtract(view_a, view_b, size, &mut residual);
                assert!(residual.iter().map(|value| i64::from(*value)).eq(differences));
                assert!(transformed_sum(&residual, size) > 0);
            }
        }
    }

    #[test]
    fn one_different_sample_is_enough() {
        let [a, _] = planes();
        for index in 0..32 {
            let mut b = a.clone();
            b[index + 3 * STRIDE] ^= 1;
            assert!(!is_equal(Samples::new(&a, STRIDE), Samples::new(&b, STRIDE), (32, 4)));
            assert_eq!(sad(Samples::new(&a, STRIDE), Samples::new(&b, STRIDE), (32, 4)), 1);
        }
    }

    #[test]
    fn flat_residuals_have_one_coefficient() {
        for size in [(4, 4), (4, 16), (8, 8), (64, 16)] {
            // The largest residual, to check that nothing overflows.
            let residual = vec![-255; size.0 * size.1];
            let blocks = if size.0 == 4 { size.1 / 4 } else { size.0 * size.1 / 64 };
            let scale = if size.0 == 4 { 16 / 2 } else { 64 / 4 };
            assert_eq!(transformed_sum(&residual, size) as usize, blocks * 255 * scale);
        }
    }

    #[test]
    fn all_versions_give_the_same_sums() {
        let [a, b] = planes();
        for (a, b) in a.chunks_exact(16).zip(b.chunks_exact(16)) {
            let [a, b] = [a, b].map(|part| u8x16::new(part.try_into().unwrap()));
            assert_eq!(
                total(absolute_differences(a, b)),
                portable_absolute_differences(a, b).to_array().iter().sum::<u64>() as u32
            );
        }
    }
}
