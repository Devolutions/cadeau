//! The types of the samples that the decoder gives.

use wide::{f32x4, i32x4};

use crate::vector::{as_vectors, as_vectors_mut};

/// A type of samples: `f32`, where the usual values go from -1 to 1, or `i16`.
pub trait Sample: Copy + Default + private::Sealed {}

impl Sample for f32 {}
impl Sample for i16 {}

pub(crate) mod private {
    pub trait Sealed: Sized {
        /// Writes the samples of all channels in turn. `channels` has the samples of the first channel, then those of the next
        /// one, and so on. Each has a multiple of 8 samples, and at least one.
        fn interleave(channels: &[f32], count: usize, out: &mut [Self]);
    }
}

impl private::Sealed for f32 {
    fn interleave(channels: &[f32], count: usize, out: &mut [Self]) {
        let len = out.len() / count;
        match count {
            1 => out.copy_from_slice(&channels[..len]),
            2 => {
                let (left, right) = channels.split_at(len);
                let pairs = as_vectors(left).iter().zip(as_vectors(right));
                for ((&[a, b, c, d], &[e, f, g, h]), out) in pairs.zip(as_vectors_mut(out).chunks_exact_mut(2)) {
                    out[0] = [a, e, b, f];
                    out[1] = [c, g, d, h];
                }
            }
            _ => interleave_slowly(channels, count, out, |samples| samples),
        }
    }
}

impl private::Sealed for i16 {
    fn interleave(channels: &[f32], count: usize, out: &mut [Self]) {
        let len = out.len() / count;
        match count {
            1 => {
                for (samples, out) in as_vectors(&channels[..len])
                    .chunks_exact(2)
                    .zip(out.chunks_exact_mut(8))
                {
                    let [low, high] = [to_integers(samples[0]), to_integers(samples[1])];
                    for (out, sample) in out.iter_mut().zip(low.into_iter().chain(high)) {
                        *out = sample as i16;
                    }
                }
            }
            2 => {
                let (left, right) = channels.split_at(len);
                let pairs = as_vectors(left).iter().zip(as_vectors(right));
                for ((&left, &right), out) in pairs.zip(out.chunks_exact_mut(8)) {
                    let (left, right) = (to_integers(left), to_integers(right));
                    for i in 0..4 {
                        out[2 * i] = left[i] as i16;
                        out[2 * i + 1] = right[i] as i16;
                    }
                }
            }
            _ => interleave_slowly(channels, count, out, |samples| {
                to_integers(samples).map(|sample| sample as i16)
            }),
        }
    }
}

/// Rounds to the nearest integers of 16 bits, or the even ones.
#[inline]
fn to_integers(samples: [f32; 4]) -> [i32; 4] {
    let samples = f32x4::from(samples) * f32x4::splat(32768.0);
    let samples: i32x4 = samples
        .fast_max(f32x4::splat(-32768.0))
        .fast_min(f32x4::splat(32767.0))
        .round_int();
    samples.to_array()
}

fn interleave_slowly<S: Copy>(channels: &[f32], count: usize, out: &mut [S], convert: impl Fn([f32; 4]) -> [S; 4]) {
    let len = out.len() / count;
    for (i, channel) in channels.chunks_exact(len).enumerate().take(count) {
        for (&samples, out) in as_vectors(channel).iter().zip(out.chunks_exact_mut(4 * count)) {
            for (sample, out) in convert(samples).into_iter().zip(out[i..].iter_mut().step_by(count)) {
                *out = sample;
            }
        }
    }
}
