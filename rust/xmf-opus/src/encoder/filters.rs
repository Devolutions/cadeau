//! What is done to the samples before SILK and CELT.

use crate::silk::smulww;

/// Keeps the filters away from numbers that are slow to compute.
const TINY: f32 = 1e-30;
const EPSILON: f32 = 1e-15;

/// Filters all the channels. The factors of the input are `b`, `-2b` and `b`, and those of the output are `a`.
///
/// Each step waits for the one before, so it is faster to do both channels together.
fn biquad<const CHANNELS: usize>(samples: &mut [f32], b: f32, a: [f32; 2], state: &mut [f32; 4]) {
    let mut states = [[0.0f32; 2]; CHANNELS];
    for (local, state) in states.iter_mut().zip(state.chunks_exact(2)) {
        local.copy_from_slice(state);
    }
    for samples in samples.chunks_exact_mut(CHANNELS) {
        for (x, state) in samples.iter_mut().zip(&mut states) {
            let input = b * *x;
            let out = state[0] + input;
            state[0] = state[1] - out * a[0] - 2.0 * input;
            state[1] = -out * a[1] + input + TINY;
            *x = out;
        }
    }
    for (local, state) in states.iter().zip(state.chunks_exact_mut(2)) {
        state.copy_from_slice(local);
    }
}

/// Removes what is below `cutoff`, in Hz.
pub(super) fn high_pass(samples: &mut [f32], cutoff: i32, state: &mut [f32; 4], channels: usize, rate: usize) {
    // The angle, for a second-order filter with poles inside of the unit circle
    let angle = 2471 * cutoff / (rate as i32 / 1000);
    let radius = (1 << 28) - 471 * angle;
    let short = radius >> 6;
    let scale = |x: i32| x as f32 * (1.0 / (1 << 28) as f32);
    let b = scale(radius);
    let a = [
        scale(smulww(short, smulww(angle, angle) - (2 << 22))),
        scale(smulww(short, short)),
    ];
    if channels == 1 {
        biquad::<1>(samples, b, a, state);
    } else {
        biquad::<2>(samples, b, a, state);
    }
}

/// Removes what is below 3 Hz.
pub(super) fn remove_offset(samples: &mut [f32], state: &mut [f32; 4], channels: usize, rate: usize) {
    let factor = 6.3 * 3.0 / rate as f32;
    let rest = 1.0 - factor;
    let step = |x: &mut f32, mean: &mut f32| {
        let input = *x;
        *x = input - *mean;
        *mean = factor * input + TINY + rest * *mean;
    };
    let [mut left, _, mut right, _] = *state;
    if channels == 1 {
        for x in samples {
            step(x, &mut left);
        }
    } else {
        for samples in samples.chunks_exact_mut(2) {
            step(&mut samples[0], &mut left);
            step(&mut samples[1], &mut right);
        }
    }
    state[0] = left;
    state[2] = right;
}

/// Goes from one value to another in 2.5 ms, and then stays.
fn gains(from: f32, to: f32, window: &[f32; 120], rate: usize) -> impl Iterator<Item = f32> + '_ {
    window
        .iter()
        .step_by(48000 / rate)
        .map(move |&w| {
            let w = w * w;
            w * to + (1.0 - w) * from
        })
        .chain(std::iter::repeat(to))
}

/// Changes the volume.
pub(super) fn fade(samples: &mut [f32], from: f32, to: f32, channels: usize, window: &[f32; 120], rate: usize) {
    for (samples, gain) in samples.chunks_exact_mut(channels).zip(gains(from, to, window, rate)) {
        for x in samples {
            *x *= gain;
        }
    }
}

/// Changes the difference between both channels.
pub(super) fn narrow(samples: &mut [f32], from: f32, to: f32, window: &[f32; 120], rate: usize) {
    for (samples, gain) in samples
        .chunks_exact_mut(2)
        .zip(gains(1.0 - from, 1.0 - to, window, rate))
    {
        let change = gain * (0.5 * (samples[0] - samples[1]));
        samples[0] -= change;
        samples[1] += change;
    }
}

/// Finds how different both channels are.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct StereoWidth {
    left: f32,
    product: f32,
    right: f32,
    smooth: f32,
    max: f32,
}

fn min(a: f32, b: f32) -> f32 {
    if a < b {
        a
    } else {
        b
    }
}

fn max(a: f32, b: f32) -> f32 {
    if a > b {
        a
    } else {
        b
    }
}

impl StereoWidth {
    /// Returns a number from 0 to 1.
    pub(super) fn update(&mut self, samples: &[f32], frame_rate: i32) -> f32 {
        let frame_rate = frame_rate as f32;
        let alpha = 25.0 / max(50.0, frame_rate);
        let (mut left, mut product, mut right) = (0.0f32, 0.0f32, 0.0f32);
        for samples in samples.chunks_exact(8) {
            let mut sums = [0.0f32; 3];
            for x in samples.chunks_exact(2) {
                sums[0] += x[0] * x[0];
                sums[1] += x[0] * x[1];
                sums[2] += x[1] * x[1];
            }
            left += sums[0];
            product += sums[1];
            right += sums[2];
        }
        // Also for samples that are not numbers
        if !(left < 1e9) || !(right < 1e9) {
            (left, product, right) = (0.0, 0.0, 0.0);
        }
        self.left += alpha * (left - self.left);
        self.product = (1.0 - alpha) * self.product + alpha * product;
        self.right += alpha * (right - self.right);
        self.left = max(0.0, self.left);
        self.product = max(0.0, self.product);
        self.right = max(0.0, self.right);
        if max(self.left, self.right) > 8e-4 {
            let (left, right) = (self.left.sqrt(), self.right.sqrt());
            let (left_root, right_root) = (left.sqrt(), right.sqrt());
            self.product = min(self.product, left * right);
            let correlation = self.product / (EPSILON + left * right);
            let difference = (left_root - right_root).abs() / (EPSILON + left_root + right_root);
            let width = min(1.0, (1.0 - correlation * correlation).sqrt()) * difference;
            self.smooth += (width - self.smooth) / frame_rate;
            self.max = max(self.max - 0.02 / frame_rate, self.smooth);
        }
        min(1.0, 20.0 * self.max)
    }
}
