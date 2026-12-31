//! The window of the blocks, and the sum of two blocks that overlap.

use std::f64::consts::FRAC_PI_2;

use wide::f32x4;

use crate::vector::{as_vectors, as_vectors_mut, reverse};

/// Computes the rising half of the window, for `len` samples.
pub(crate) fn make(len: usize) -> Vec<f32> {
    let sample = |i: usize| {
        let sine = (FRAC_PI_2 * (i as f64 + 0.5) / len as f64).sin();
        let sample = (FRAC_PI_2 * sine * sine).sin();
        ((sample * 1e10).round() / 1e10) as f32 // The tables of libvorbis have 10 digits.
    };
    (0..len).map(sample).collect()
}

/// Joins the second half of a block and the first half of the next one.
///
/// Both are symmetric, so only a part of them is given: `before` starts at the middle of the second half of the earlier block,
/// and `after` ends at the middle of the first half of the later one. The lengths are a quarter of those of the blocks. `window`
/// has twice the smallest of them. `out` has the sum of both.
pub(crate) fn overlap(before: &[f32], after: &[f32], window: &[f32], out: &mut [f32]) {
    let len = before.len().min(after.len());
    let (before, only_before) = before.split_at(len);
    let (only_after, after) = after.split_at(after.len() - len);
    let (out_before, out) = out.split_at_mut(only_before.len());
    let (out, out_after) = out.split_at_mut(2 * len);

    copy_reversed(only_before, out_before, f32x4::splat(0.0));
    copy_reversed(only_after, out_after, f32x4::splat(-0.0));

    let (out_first, out_last) = out.split_at_mut(len);
    let (rising, falling) = window.split_at(len);
    let [before, after, rising, falling] = [before, after, rising, falling].map(as_vectors);
    let [out_first, out_last] = [out_first, out_last].map(as_vectors_mut);
    let count = out_first.len();
    let (before, after) = (&before[..count], &after[..count]);
    let (rising, falling) = (&rising[..count], &falling[..count]);
    let out_last = &mut out_last[..count];
    for i in 0..count {
        let opposite = count - 1 - i;
        let before = reverse(before[opposite].into());
        let after = f32x4::from(after[i]);
        let rising = f32x4::from(rising[i]);
        let falling = reverse(falling[opposite].into());
        out_first[i] = (before * falling + after * rising).into();
        out_last[opposite] = reverse(before * rising - after * falling).into();
    }
}

/// `sign` has the sign bits to change.
fn copy_reversed(from: &[f32], to: &mut [f32], sign: f32x4) {
    for (from, to) in as_vectors(from).iter().rev().zip(as_vectors_mut(to)) {
        *to = (reverse((*from).into()) ^ sign).into();
    }
}
