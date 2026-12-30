//! Inverse transforms.
//!
//! The coefficients are in raster order, and already multiplied by the factors of the quantizer. The sums wrap at 16
//! bits, like those of openh264: this only happens in streams that break the limits of the specification.

use wide::i16x8;

use super::lanes::{load, narrow, store, swap_4x4_pair, widen_first};

/// Rows of up to eight samples from `out`, to which `residual` is added after removing its scale of 64.
#[inline(always)]
fn add_rows<const W: usize>(
    residual: &[i16x8],
    prediction: &[u8],
    prediction_stride: usize,
    out: &mut [u8],
    stride: usize,
) {
    for (i, (row, out)) in residual.iter().zip(out.chunks_mut(stride)).enumerate() {
        let samples = widen_first(load::<W>(&prediction[i * prediction_stride..]));
        let samples = samples + ((*row + i16x8::splat(32)) >> 6);
        store::<W>(narrow(samples, samples), out);
    }
}

/// The same when the prediction is already in the picture.
#[inline(always)]
fn add_rows_in_place<const W: usize>(residual: &[i16x8], out: &mut [u8], stride: usize) {
    for (row, out) in residual.iter().zip(out.chunks_mut(stride)) {
        let samples = widen_first(load::<W>(out)) + ((*row + i16x8::splat(32)) >> 6);
        store::<W>(narrow(samples, samples), out);
    }
}

#[inline(always)]
fn inverse_4(x: [i16x8; 4]) -> [i16x8; 4] {
    let even = [x[0] + x[2], x[0] - x[2]];
    let odd = [x[1] + (x[3] >> 1), (x[1] >> 1) - x[3]];
    [even[0] + odd[0], even[1] + odd[1], even[1] - odd[1], even[0] - odd[0]]
}

/// Inverse transform of two blocks next to each other, or of one with zeros after it. The scale is 64.
#[inline(always)]
fn inverse_4x4_pair(rows: [i16x8; 4]) -> [i16x8; 4] {
    inverse_4(swap_4x4_pair(inverse_4(swap_4x4_pair(rows))))
}

#[inline(always)]
fn rows_of_block(coefficients: &[i16; 16]) -> [i16x8; 4] {
    let row = |y: usize| {
        let mut lanes = [0; 8];
        lanes[..4].copy_from_slice(&coefficients[4 * y..][..4]);
        i16x8::new(lanes)
    };
    [row(0), row(1), row(2), row(3)]
}

#[inline(always)]
fn rows_of_pair(coefficients: &[i16; 32]) -> [i16x8; 4] {
    let row = |y: usize| {
        let mut lanes = [0; 8];
        lanes[..4].copy_from_slice(&coefficients[4 * y..][..4]);
        lanes[4..].copy_from_slice(&coefficients[16 + 4 * y..][..4]);
        i16x8::new(lanes)
    };
    [row(0), row(1), row(2), row(3)]
}

fn pair_at(coefficients: &[i16; 64], start: usize) -> &[i16; 32] {
    coefficients[start..][..32]
        .try_into()
        .expect("the slice has this length")
}

/// Adds the inverse transform of a 4x4 block to the prediction at the start of `out`.
#[inline]
pub fn add_4x4(coefficients: &[i16; 16], out: &mut [u8], stride: usize) {
    let residual = inverse_4x4_pair(rows_of_block(coefficients));
    add_rows_in_place::<4>(&residual, out, stride);
}

/// Adds the inverse transforms of four 4x4 blocks, in the order of the stream, to the 8x8 prediction at the start of
/// `out`.
#[inline]
pub fn add_four_4x4(coefficients: &[i16; 64], out: &mut [u8], stride: usize) {
    add_rows_in_place::<8>(&inverse_4x4_pair(rows_of_pair(pair_at(coefficients, 0))), out, stride);
    let residual = inverse_4x4_pair(rows_of_pair(pair_at(coefficients, 32)));
    add_rows_in_place::<8>(&residual, &mut out[4 * stride..], stride);
}

/// Like [`add_4x4`], with the prediction somewhere else.
#[inline]
pub fn reconstruct_4x4(
    coefficients: &[i16; 16],
    prediction: &[u8],
    prediction_stride: usize,
    out: &mut [u8],
    stride: usize,
) {
    let residual = inverse_4x4_pair(rows_of_block(coefficients));
    add_rows::<4>(&residual, prediction, prediction_stride, out, stride);
}

/// Like [`add_four_4x4`], with the prediction somewhere else.
#[inline]
pub fn reconstruct_four_4x4(
    coefficients: &[i16; 64],
    prediction: &[u8],
    prediction_stride: usize,
    out: &mut [u8],
    stride: usize,
) {
    let residual = inverse_4x4_pair(rows_of_pair(pair_at(coefficients, 0)));
    add_rows::<8>(&residual, prediction, prediction_stride, out, stride);
    let residual = inverse_4x4_pair(rows_of_pair(pair_at(coefficients, 32)));
    let prediction = &prediction[4 * prediction_stride..];
    add_rows::<8>(&residual, prediction, prediction_stride, &mut out[4 * stride..], stride);
}

/// Adds the inverse transforms of 4x4 blocks that only have a DC coefficient to a prediction. `dc` has those of the blocks
/// in raster order, for `COLUMNS` columns of blocks: 4 for the luma and 2 for the chroma.
#[inline]
pub fn reconstruct_dc<const COLUMNS: usize>(
    dc: &[i16],
    prediction: &[u8],
    prediction_stride: usize,
    out: &mut [u8],
    stride: usize,
) {
    for (row, dc) in dc.chunks_exact(COLUMNS).enumerate() {
        for (i, dc) in dc.chunks_exact(2).enumerate() {
            let (a, b) = (dc[0], dc[1]);
            let residual = [i16x8::new([a, a, a, a, b, b, b, b]); 4];
            let prediction = &prediction[4 * row * prediction_stride + 8 * i..];
            let out = &mut out[4 * row * stride + 8 * i..];
            add_rows::<8>(&residual, prediction, prediction_stride, out, stride);
        }
    }
}

#[inline(always)]
fn inverse_8(x: [i16x8; 8]) -> [i16x8; 8] {
    let even = inverse_4([x[0], x[2], x[4], x[6]]);
    let a = [
        x[5] - x[3] - x[7] - (x[7] >> 1),
        x[1] + x[7] - x[3] - (x[3] >> 1),
        x[7] - x[1] + x[5] + (x[5] >> 1),
        x[3] + x[5] + x[1] + (x[1] >> 1),
    ];
    let odd = [
        a[3] - (a[0] >> 2),
        a[2] - (a[1] >> 2),
        a[1] + (a[2] >> 2),
        a[0] + (a[3] >> 2),
    ];
    [
        even[0] + odd[0],
        even[1] - odd[1],
        even[2] + odd[2],
        even[3] + odd[3],
        even[3] - odd[3],
        even[2] - odd[2],
        even[1] + odd[1],
        even[0] - odd[0],
    ]
}

/// Adds the inverse transform of an 8x8 block to the prediction at the start of `out`.
#[inline]
pub fn add_8x8(coefficients: &[i16; 64], out: &mut [u8], stride: usize) {
    let mut rows = [i16x8::ZERO; 8];
    for (row, coefficients) in rows.iter_mut().zip(coefficients.chunks_exact(8)) {
        *row = i16x8::new(coefficients.try_into().expect("the slice has this length"));
    }
    let residual = inverse_8(i16x8::transpose(inverse_8(i16x8::transpose(rows))));
    add_rows_in_place::<8>(&residual, out, stride);
}

/// Inverse transform of the DC coefficients of the luma, in place. They are not multiplied by any factor.
pub fn hadamard_4x4(dc: &mut [i16; 16]) {
    let butterfly = |x: [i16; 4]| {
        let sums = [x[0].wrapping_add(x[2]), x[1].wrapping_add(x[3])];
        let differences = [x[0].wrapping_sub(x[2]), x[1].wrapping_sub(x[3])];
        [
            sums[0].wrapping_add(sums[1]),
            differences[0].wrapping_add(differences[1]),
            differences[0].wrapping_sub(differences[1]),
            sums[0].wrapping_sub(sums[1]),
        ]
    };
    for row in dc.chunks_exact_mut(4) {
        row.copy_from_slice(&butterfly([row[0], row[1], row[2], row[3]]));
    }
    for x in 0..4 {
        let column = butterfly([dc[x], dc[4 + x], dc[8 + x], dc[12 + x]]);
        for (y, value) in column.into_iter().enumerate() {
            dc[4 * y + x] = value;
        }
    }
}

/// Inverse transform of the DC coefficients of a chroma plane, in place. They are not multiplied by any factor.
pub fn hadamard_2x2(dc: &mut [i16; 4]) {
    let [a, b, c, d] = *dc;
    let sums = [a.wrapping_add(c), b.wrapping_add(d)];
    let differences = [a.wrapping_sub(c), b.wrapping_sub(d)];
    *dc = [
        sums[0].wrapping_add(sums[1]),
        sums[0].wrapping_sub(sums[1]),
        differences[0].wrapping_add(differences[1]),
        differences[0].wrapping_sub(differences[1]),
    ];
}

#[cfg(test)]
mod tests {
    use super::super::test_samples;
    use super::*;

    const STRIDE: usize = 20;

    /// Values like those of coefficients: many are small, and a few are large.
    fn coefficients<const N: usize>(seed: usize) -> [i16; N] {
        let [noise, _] = test_samples(2 * N + seed + 1);
        let shift = seed % 7;
        std::array::from_fn(|i| {
            let value = i16::from_le_bytes([noise[2 * i + seed], noise[2 * i + seed + 1]]) >> 4;
            if i % 3 == seed % 3 {
                value
            } else {
                value >> shift
            }
        })
    }

    /// The transform of clause 8.5.12.2, on rows then on columns.
    fn simple_4x4(coefficients: &[i16]) -> [i32; 16] {
        let line = |x: [i32; 4]| {
            let (e, f) = (x[0] + x[2], x[0] - x[2]);
            let (g, h) = ((x[1] >> 1) - x[3], x[1] + (x[3] >> 1));
            [e + h, f + g, f - g, e - h]
        };
        let mut block: [i32; 16] = std::array::from_fn(|i| coefficients[i].into());
        for i in 0..4 {
            let row = line(std::array::from_fn(|j| block[4 * i + j]));
            block[4 * i..][..4].copy_from_slice(&row);
        }
        for i in 0..4 {
            let column = line(std::array::from_fn(|j| block[4 * j + i]));
            (0..4).for_each(|j| block[4 * j + i] = (column[j] + 32) >> 6);
        }
        block
    }

    /// The transform of clause 8.5.13.
    fn simple_8x8(coefficients: &[i16]) -> [i32; 64] {
        let line = |x: [i32; 8]| {
            let a = [
                x[0] + x[4],
                -x[3] + x[5] - x[7] - (x[7] >> 1),
                x[0] - x[4],
                x[1] + x[7] - x[3] - (x[3] >> 1),
                (x[2] >> 1) - x[6],
                -x[1] + x[7] + x[5] + (x[5] >> 1),
                x[2] + (x[6] >> 1),
                x[3] + x[5] + x[1] + (x[1] >> 1),
            ];
            let b = [
                a[0] + a[6],
                a[1] + (a[7] >> 2),
                a[2] + a[4],
                a[3] + (a[5] >> 2),
                a[2] - a[4],
                (a[3] >> 2) - a[5],
                a[0] - a[6],
                a[7] - (a[1] >> 2),
            ];
            let first = [b[0] + b[7], b[2] + b[5], b[4] + b[3], b[6] + b[1]];
            [
                first[0],
                first[1],
                first[2],
                first[3],
                b[6] - b[1],
                b[4] - b[3],
                b[2] - b[5],
                b[0] - b[7],
            ]
        };
        let mut block: [i32; 64] = std::array::from_fn(|i| coefficients[i].into());
        for i in 0..8 {
            let row = line(std::array::from_fn(|j| block[8 * i + j]));
            block[8 * i..][..8].copy_from_slice(&row);
        }
        for i in 0..8 {
            let column = line(std::array::from_fn(|j| block[8 * j + i]));
            (0..8).for_each(|j| block[8 * j + i] = (column[j] + 32) >> 6);
        }
        block
    }

    /// Adds a block of residuals to the samples at `x` and `y`.
    fn add(samples: &mut [u8], [x, y]: [usize; 2], size: usize, residual: &[i32]) {
        for (i, &value) in residual.iter().enumerate() {
            let sample = &mut samples[(y + i / size) * STRIDE + x + i % size];
            *sample = (i32::from(*sample) + value).clamp(0, 255) as u8;
        }
    }

    #[test]
    fn blocks_of_4x4_match_the_specification() {
        for seed in 0..200 {
            for samples in test_samples(STRIDE * 12) {
                let blocks: [i16; 64] = coefficients(seed);
                let mut expected = samples.clone();
                add(&mut expected, [0, 0], 4, &simple_4x4(&blocks));
                let first: &[i16; 16] = blocks[..16].try_into().expect("it has this length");
                let mut out = samples.clone();
                add_4x4(first, &mut out, STRIDE);
                assert_eq!(out, expected);
                let mut out = samples.clone();
                reconstruct_4x4(first, &samples, STRIDE, &mut out, STRIDE);
                assert_eq!(out, expected);

                for (i, place) in [[4, 0], [0, 4], [4, 4]].into_iter().enumerate() {
                    add(&mut expected, place, 4, &simple_4x4(&blocks[16 * (i + 1)..]));
                }
                let mut out = samples.clone();
                add_four_4x4(&blocks, &mut out, STRIDE);
                assert_eq!(out, expected);
                let mut out = samples.clone();
                reconstruct_four_4x4(&blocks, &samples, STRIDE, &mut out, STRIDE);
                assert_eq!(out, expected);
            }
        }
    }

    #[test]
    fn blocks_of_8x8_match_the_specification() {
        for seed in 0..200 {
            for samples in test_samples(STRIDE * 12) {
                // More would not fit in 16 bits in the middle.
                let block = coefficients(seed).map(|value| value >> 1);
                let mut expected = samples.clone();
                add(&mut expected, [0, 0], 8, &simple_8x8(&block));
                let mut out = samples;
                add_8x8(&block, &mut out, STRIDE);
                assert_eq!(out, expected);
            }
        }
    }

    #[test]
    fn dc_alone_gives_the_same_samples() {
        for dc in [-32_000, -9000, -33, -32, -1, 0, 31, 32, 5000, 32_000] {
            for samples in test_samples(STRIDE * 20) {
                let mut block = [0; 64];
                block[0] = dc;
                let blocks: [i16; 16] = std::array::from_fn(|i| (dc >> (i % 5)) - i as i16);
                let (mut expected, mut out) = (samples.clone(), samples.clone());
                for (i, &dc) in blocks.iter().enumerate() {
                    block[0] = dc;
                    add(&mut expected, [i % 4 * 4, i / 4 * 4], 4, &simple_4x4(&block));
                }
                reconstruct_dc::<4>(&blocks, &samples, STRIDE, &mut out, STRIDE);
                assert_eq!(out, expected);
            }
        }
    }

    #[test]
    fn hadamard_transforms_match_their_matrices() {
        const MATRIX: [[i32; 4]; 4] = [[1, 1, 1, 1], [1, 1, -1, -1], [1, -1, -1, 1], [1, -1, 1, -1]];
        let dc: [i16; 16] = coefficients(1);
        let mut out = dc;
        hadamard_4x4(&mut out);
        for (i, &value) in out.iter().enumerate() {
            let sum: i32 = (0..16)
                .map(|j| MATRIX[i / 4][j / 4] * MATRIX[i % 4][j % 4] * i32::from(dc[j]))
                .sum();
            assert_eq!(value, sum as i16);
        }
        let mut out = [1, 20, 300, 4000];
        hadamard_2x2(&mut out);
        assert_eq!(out, [4321, 1 - 20 + 300 - 4000, 21 - 4300, 1 - 20 - 300 + 4000]);
    }
}
