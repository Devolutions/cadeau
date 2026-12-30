//! Samples of the frames: bytes when they have 8 bits, or else 16-bit words.

use bytemuck::Pod;

use crate::transform::{add_inverse_transform, InverseTransform};

/// Type of the samples of a frame.
pub trait Sample: Pod + Default + PartialEq + Into<i32> + Send + Sync {
    /// What [`Half`](crate::predict::inter::Half) removes from the values, so that they fit in 16 bits.
    const PAIR_OFFSET: i32;

    /// Limits a value to the range of the samples.
    fn clip(value: i32, bit_depth: u8) -> Self;

    /// Adds a residual to `out`, see [`add_inverse_transform`].
    fn add_inverse_transform(transform: &InverseTransform<'_>, bit_depth: u8, out: &mut [Self], stride: usize);
}

impl Sample for u8 {
    const PAIR_OFFSET: i32 = 0;

    #[inline(always)]
    fn clip(value: i32, _bit_depth: u8) -> Self {
        value.clamp(0, 255) as u8
    }

    fn add_inverse_transform(transform: &InverseTransform<'_>, bit_depth: u8, out: &mut [Self], stride: usize) {
        add_inverse_transform::<wide::i16x8, _>(transform, bit_depth, out, stride);
    }
}

impl Sample for u16 {
    const PAIR_OFFSET: i32 = 8192;

    #[inline(always)]
    fn clip(value: i32, bit_depth: u8) -> Self {
        value.clamp(0, (1 << bit_depth) - 1) as u16
    }

    fn add_inverse_transform(transform: &InverseTransform<'_>, bit_depth: u8, out: &mut [Self], stride: usize) {
        add_inverse_transform::<wide::i32x8, _>(transform, bit_depth, out, stride);
    }
}
