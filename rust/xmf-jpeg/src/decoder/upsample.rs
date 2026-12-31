//! Rows of the components that have fewer samples than the picture.
//!
//! The new samples are closer to the nearest sample, by a triangle filter, as libjpeg does by default.

use wide::{i16x8, u8x16};

use crate::simd::{load, unpack_u8};

/// Doubles the number of samples of a row.
///
/// `row` starts with the sample before the first one, and has one more at the end. `out` has a multiple of 32 samples,
/// and `row` must have enough of them.
pub(super) fn double_row(row: &[u8], out: &mut [u8]) {
    let three = i16x8::splat(3);
    let (one, two) = (i16x8::splat(1), i16x8::splat(2));
    for (start, out) in (0..).step_by(16).zip(out.chunks_exact_mut(32)) {
        let (previous, current, next) = (load(row, start), load(row, start + 1), load(row, start + 2));
        let ((p0, p1), (c0, c1), (n0, n1)) = (widen(previous), widen(current), widen(next));
        let (c0, c1) = (c0 * three, c1 * three);
        let left = u8x16::narrow_i16x8((c0 + p0 + one) >> 2, (c1 + p1 + one) >> 2);
        let right = u8x16::narrow_i16x8((c0 + n0 + two) >> 2, (c1 + n1 + two) >> 2);
        store_interleaved(left, right, out);
    }
}

/// Doubles the number of samples of a row, which is between the rows `near` and `far`.
///
/// The rows are as for [`double_row`]. `sums` is some memory with the size of a row.
pub(super) fn double_row_and_column(near: &[u8], far: &[u8], sums: &mut [i16], out: &mut [u8]) {
    let three = i16x8::splat(3);
    let len = out.len() / 2 + 16;
    for ((sums, near), far) in sums[..len]
        .chunks_exact_mut(16)
        .zip(near.chunks_exact(16))
        .zip(far.chunks_exact(16))
    {
        let ((n0, n1), (f0, f1)) = (widen(load(near, 0)), widen(load(far, 0)));
        sums[..8].copy_from_slice(&(n0 * three + f0).to_array());
        sums[8..].copy_from_slice(&(n1 * three + f1).to_array());
    }

    let (seven, eight) = (i16x8::splat(7), i16x8::splat(8));
    for (start, out) in (0..).step_by(16).zip(out.chunks_exact_mut(32)) {
        let sums = &sums[start..start + 18];
        let load = |start: usize| i16x8::new(<[i16; 8]>::try_from(&sums[start..start + 8]).unwrap_or_default());
        let half = |start: usize| {
            let current = load(start + 1) * three;
            (
                (current + load(start) + eight) >> 4,
                (current + load(start + 2) + seven) >> 4,
            )
        };
        let ((left_0, right_0), (left_1, right_1)) = (half(0), half(8));
        store_interleaved(
            u8x16::narrow_i16x8(left_0, left_1),
            u8x16::narrow_i16x8(right_0, right_1),
            out,
        );
    }
}

/// Makes a row between the rows `near` and `far`. `is_above` is whether `far` is above.
pub(super) fn double_column(near: &[u8], far: &[u8], is_above: bool, out: &mut [u8]) {
    let bias = if is_above { 1 } else { 2 };
    for ((out, &near), &far) in out.iter_mut().zip(near).zip(far) {
        *out = ((u16::from(near) * 3 + u16::from(far) + bias) >> 2) as u8;
    }
}

/// Repeats each sample.
pub(super) fn repeat(row: &[u8], count: usize, out: &mut [u8]) {
    for (out, &sample) in out.chunks_mut(count).zip(row) {
        out.fill(sample);
    }
}

#[inline(always)]
fn widen(values: u8x16) -> (i16x8, i16x8) {
    let (low, high) = unpack_u8(values, u8x16::default());
    (bytemuck::cast(low), bytemuck::cast(high))
}

#[inline(always)]
fn store_interleaved(even: u8x16, odd: u8x16, out: &mut [u8]) {
    let (low, high) = unpack_u8(even, odd);
    out[..16].copy_from_slice(&low.to_array());
    out[16..].copy_from_slice(&high.to_array());
}
