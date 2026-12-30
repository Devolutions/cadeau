//! The modified discrete cosine transform, with a short overlap.

use super::fft::Complexes;
use super::mode::{Mode, Transform, MAX_FRAME_LEN, OVERLAP};

/// Transforms `samples` into half as many coefficients, one every `stride` places of `out`.
///
/// `samples` has the overlap with the next block at its end.
pub(crate) fn forward(mode: &Mode, transform: &Transform, samples: &[f32], out: &mut [f32], stride: usize) {
    let quarter = transform.fft.order.len();
    let half = 2 * quarter;
    let samples = &samples[..half + OVERLAP];
    let window = &mode.window;
    let folded_len = OVERLAP / 4;

    // Folds the parts of the overlap, and puts pairs of values together.
    let mut folded = [[0.0f32; 2]; MAX_FRAME_LEN / 2];
    let folded = &mut folded[..quarter];
    for (i, folded) in folded.iter_mut().enumerate() {
        let from_start = OVERLAP / 2 + 2 * i;
        let from_end = half - 1 + OVERLAP / 2 - 2 * i;
        *folded = if i < folded_len {
            let (w1, w2) = (window[OVERLAP / 2 + 2 * i], window[OVERLAP / 2 - 1 - 2 * i]);
            [
                samples[from_start + half] * w2 + samples[from_end] * w1,
                samples[from_start] * w1 - samples[from_end - half] * w2,
            ]
        } else if i < quarter - folded_len {
            [samples[from_end], samples[from_start]]
        } else {
            let j = i + folded_len - quarter;
            let (w1, w2) = (window[2 * j], window[OVERLAP - 1 - 2 * j]);
            [
                -(samples[from_start - half] * w1) + samples[from_end] * w2,
                samples[from_start] * w2 + samples[from_end + half] * w1,
            ]
        };
    }

    let (cosines, sines) = transform.rotation.split_at(quarter);
    let mut data = Complexes::new();
    let (re, im) = data.parts_mut();
    let scale = transform.fft.scale;
    for (((&[x, y], &c), &s), &position) in folded.iter().zip(cosines).zip(sines).zip(&transform.fft.order) {
        re[usize::from(position)] = (x * c - y * s) * scale;
        im[usize::from(position)] = (y * c + x * s) * scale;
    }
    transform.fft.run(&mut data);
    let (re, im) = data.parts();
    for (i, (((&re, &im), &c), &s)) in re.iter().zip(im).zip(cosines).zip(sines).enumerate() {
        out[2 * i * stride] = im * s - re * c;
        out[(half - 1 - 2 * i) * stride] = re * s + im * c;
    }
}

/// The inverse of [`forward`].
///
/// The start of `out` must have the end of the previous block, for the overlap.
pub(crate) fn backward(mode: &Mode, transform: &Transform, coefficients: &[f32], stride: usize, out: &mut [f32]) {
    let quarter = transform.fft.order.len();
    let half = 2 * quarter;
    let (cosines, sines) = transform.rotation.split_at(quarter);
    let mut data = Complexes::new();
    let (re, im) = data.parts_mut();
    let coefficients = &coefficients[..=(half - 1) * stride];
    for (i, ((&c, &s), &position)) in cosines.iter().zip(sines).zip(&transform.fft.order).enumerate() {
        let x1 = coefficients[2 * i * stride];
        let x2 = coefficients[(half - 1 - 2 * i) * stride];
        re[usize::from(position)] = x1 * c - x2 * s;
        im[usize::from(position)] = x2 * c + x1 * s;
    }
    transform.fft.run(&mut data);
    let (re, im) = data.parts();
    let block = &mut out[OVERLAP / 2..OVERLAP / 2 + half];
    for (i, (((&re, &im), &c), &s)) in re.iter().zip(im).zip(cosines).zip(sines).enumerate() {
        block[2 * i] = im * c + re * s;
        block[half - 1 - 2 * i] = im * s - re * c;
    }

    // Mirrors both sides, so that the aliasing disappears.
    let (left, right) = out[..OVERLAP].split_at_mut(OVERLAP / 2);
    let (window1, window2) = mode.window.split_at(OVERLAP / 2);
    for (((left, right), &w1), &w2) in left
        .iter_mut()
        .zip(right.iter_mut().rev())
        .zip(window1)
        .zip(window2.iter().rev())
    {
        let (x1, x2) = (*right, *left);
        *left = x2 * w2 - x1 * w1;
        *right = x2 * w1 + x1 * w2;
    }
}
