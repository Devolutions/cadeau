//! Samples of the frames: bytes when they have 8 bits, or else 16-bit words.

use bytemuck::{cast, Pod};
use wide::{i16x8, u8x16};

use crate::transform::{add_inverse_transform, InverseTransform};
use crate::vector::widen_first;

/// Type of the samples of a frame.
pub trait Sample: Pod + Default + PartialEq + Into<i32> + Send + Sync {
    /// What [`Half`](crate::predict::inter::Half) removes from the values, so that they fit in 16 bits.
    const PAIR_OFFSET: i32;
    /// Whether the sum of the products of samples with the taps of a filter needs more than 16 bits.
    const HAS_WIDE_SUMS: bool;

    /// Limits a value to the range of the samples.
    fn clip(value: i32, bit_depth: u8) -> Self;

    /// The first eight samples. When there are fewer, the last lanes are zeros.
    fn load(samples: &[Self]) -> i16x8;

    /// Whether the first eight samples are all the same.
    fn is_uniform(samples: &[Self]) -> bool;

    /// Writes the first `N` lanes, up to eight. The values must be in the range of the samples.
    fn store<const N: usize>(values: i16x8, out: &mut [Self]);

    /// Writes the first `N` lanes, up to eight, after it limits them to the range of the samples.
    fn store_clipped<const N: usize>(values: i16x8, bit_depth: u8, out: &mut [Self]);

    /// Adds a residual to `out`, see [`add_inverse_transform`].
    fn add_inverse_transform(transform: &InverseTransform<'_>, bit_depth: u8, out: &mut [Self], stride: usize);
}

impl Sample for u8 {
    const PAIR_OFFSET: i32 = 0;
    const HAS_WIDE_SUMS: bool = false;

    #[inline(always)]
    fn clip(value: i32, _bit_depth: u8) -> Self {
        value.clamp(0, 255) as u8
    }

    #[inline(always)]
    fn load(samples: &[Self]) -> i16x8 {
        widen_first(cast([first_eight(samples), [0; 8]]))
    }

    #[inline(always)]
    fn is_uniform(samples: &[Self]) -> bool {
        let samples = u64::from_ne_bytes(first_eight(samples));
        // The same value in all bytes.
        samples == (samples & 255) * (u64::MAX / 255)
    }

    #[inline(always)]
    fn store<const N: usize>(values: i16x8, out: &mut [Self]) {
        let samples = u8x16::narrow_i16x8(values, values).to_array();
        out[..N].copy_from_slice(&samples[..N]);
    }

    #[inline(always)]
    fn store_clipped<const N: usize>(values: i16x8, _bit_depth: u8, out: &mut [Self]) {
        Self::store::<N>(values, out);
    }

    fn add_inverse_transform(transform: &InverseTransform<'_>, bit_depth: u8, out: &mut [Self], stride: usize) {
        add_inverse_transform::<i16x8, _>(transform, bit_depth, out, stride);
    }
}

impl Sample for u16 {
    const PAIR_OFFSET: i32 = 8192;
    const HAS_WIDE_SUMS: bool = true;

    #[inline(always)]
    fn clip(value: i32, bit_depth: u8) -> Self {
        value.clamp(0, (1 << bit_depth) - 1) as u16
    }

    #[inline(always)]
    fn load(samples: &[Self]) -> i16x8 {
        cast(first_eight(samples))
    }

    #[inline(always)]
    fn is_uniform(samples: &[Self]) -> bool {
        let [first, last]: [u64; 2] = cast(first_eight(samples));
        first == last && first == (first & 0xFFFF) * (u64::MAX / 0xFFFF)
    }

    #[inline(always)]
    fn store<const N: usize>(values: i16x8, out: &mut [Self]) {
        let samples: [Self; 8] = cast(values);
        out[..N].copy_from_slice(&samples[..N]);
    }

    #[inline(always)]
    fn store_clipped<const N: usize>(values: i16x8, bit_depth: u8, out: &mut [Self]) {
        let most = i16x8::splat((1 << bit_depth) - 1);
        Self::store::<N>(values.max(i16x8::ZERO).min(most), out);
    }

    fn add_inverse_transform(transform: &InverseTransform<'_>, bit_depth: u8, out: &mut [Self], stride: usize) {
        add_inverse_transform::<wide::i32x8, _>(transform, bit_depth, out, stride);
    }
}

#[inline(always)]
fn first_eight<S: Sample>(samples: &[S]) -> [S; 8] {
    samples.first_chunk().copied().unwrap_or_else(|| {
        let mut lanes = [S::default(); 8];
        lanes[..samples.len()].copy_from_slice(samples);
        lanes
    })
}
