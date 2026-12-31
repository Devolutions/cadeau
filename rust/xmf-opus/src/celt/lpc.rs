//! Linear prediction.

use super::mode::OVERLAP;
use super::vectors::{correlate, correlate4};
use wide::f32x4;

/// Length of the longest signal that gets a window.
const MAX_WINDOWED: usize = 1024;

/// Autocorrelation of `x`, with a window at both ends if there is one.
pub(super) fn autocorrelate(x: &[f32], window: Option<&[f32; OVERLAP]>, out: &mut [f32]) {
    let mut windowed = [0.0; MAX_WINDOWED];
    let x = if let Some(window) = window {
        let windowed = &mut windowed[..x.len()];
        windowed.copy_from_slice(x);
        for (i, w) in window.iter().enumerate() {
            windowed[i] = x[i] * w;
            windowed[x.len() - 1 - i] = x[x.len() - 1 - i] * w;
        }
        &*windowed
    } else {
        x
    };
    let main = x.len() + 1 - out.len();
    correlate(&x[..main], x, out);
    for (lag, out) in out.iter_mut().enumerate() {
        let mut sum = 0.0;
        for i in lag + main..x.len() {
            sum += x[i] * x[i - lag];
        }
        *out += sum;
    }
}

/// The filter that predicts a signal from its autocorrelation.
pub(super) fn coefficients<const ORDER: usize>(autocorrelation: &[f32]) -> [f32; ORDER] {
    let mut lpc = [0.0; ORDER];
    let mut error = autocorrelation[0];
    if autocorrelation[0] <= 1e-10 || autocorrelation[0].is_nan() {
        return lpc;
    }
    for i in 0..ORDER {
        let mut rr = 0.0;
        for j in 0..i {
            rr += lpc[j] * autocorrelation[i - j];
        }
        rr += autocorrelation[i + 1];
        let r = -(rr / error);
        lpc[i] = r;
        for j in 0..i.div_ceil(2) {
            let (a, b) = (lpc[j], lpc[i - 1 - j]);
            lpc[j] = a + r * b;
            lpc[i - 1 - j] = b + r * a;
        }
        error -= r * r * error;
        if error <= 0.001 * autocorrelation[0] {
            break;
        }
    }
    lpc
}

/// Takes the prediction away. `x` starts with `ORDER` samples of history.
pub(super) fn residual<const ORDER: usize>(x: &[f32], lpc: &[f32; ORDER], out: &mut [f32]) {
    let mut reversed = *lpc;
    reversed.reverse();
    let mut chunks = out.chunks_exact_mut(4);
    let mut i = 0;
    for out in &mut chunks {
        let start = super::vectors::load(&x[i + ORDER..]);
        out.copy_from_slice(&correlate4(&reversed, &x[i..], start).to_array());
        i += 4;
    }
    for out in chunks.into_remainder() {
        let mut sum = x[i + ORDER];
        for (x, c) in x[i..].iter().zip(&reversed) {
            sum += c * x;
        }
        *out = sum;
        i += 1;
    }
}

/// Adds the prediction, in place. `x` starts with `ORDER` samples of history, and has a multiple of four after them.
pub(super) fn synthesize<const ORDER: usize>(x: &mut [f32], lpc: &[f32; ORDER]) {
    let mut reversed = *lpc;
    reversed.reverse();
    // The kernel only adds, so this takes the opposite of the past.
    let mut past = [0.0; ORDER];
    for (past, x) in past.iter_mut().zip(&*x) {
        *past = -x;
    }
    let mut window = [0.0; 64];
    let window = &mut window[..ORDER + 4];
    for chunk in x[ORDER..].chunks_exact_mut(4) {
        window[..ORDER].copy_from_slice(&past);
        window[ORDER..].fill(0.0);
        let start = f32x4::new([chunk[0], chunk[1], chunk[2], chunk[3]]);
        let mut sum = correlate4(&reversed, window, start).to_array();
        let y0 = -sum[0];
        sum[1] += y0 * lpc[0];
        let y1 = -sum[1];
        sum[2] += y1 * lpc[0];
        sum[2] += y0 * lpc[1];
        let y2 = -sum[2];
        sum[3] += y2 * lpc[0];
        sum[3] += y1 * lpc[1];
        sum[3] += y0 * lpc[2];
        chunk.copy_from_slice(&sum);
        past.copy_within(4.., 0);
        for (past, y) in past[ORDER - 4..].iter_mut().zip([y0, y1, y2, -sum[3]]) {
            *past = y;
        }
    }
}
