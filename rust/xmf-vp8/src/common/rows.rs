//! Access to short rows of samples.
//!
//! Positions are faster than `chunks`, which divides by the stride.

use wide::{i16x8, u8x16};

#[cfg(target_feature = "simd128")]
use crate::common::simd128;

/// Samples of a row with 16 bits. The second half is only used for more than 8 samples.
pub(crate) type Row = [i16x8; 2];

/// The `N` samples from a position.
#[inline]
pub(crate) fn read_row<const N: usize>(samples: &[u8], position: usize) -> [u8; N] {
    let mut row = [0; N];
    row.copy_from_slice(&samples[position..position + N]);
    row
}

/// Same as [`read_row`] in the first lanes of a vector. The other ones are zero.
#[inline]
pub(crate) fn load_row<const N: usize>(samples: &[u8], position: usize) -> u8x16 {
    let mut lanes = [0; 16];
    lanes[..N].copy_from_slice(&samples[position..position + N]);
    u8x16::new(lanes)
}

/// Converts samples to 16 bits.
#[inline]
pub(crate) fn widen(samples: u8x16) -> Row {
    [widen_first(samples), widen_last(samples)]
}

/// Converts the first 8 samples to 16 bits.
#[inline]
pub(crate) fn widen_first(samples: u8x16) -> i16x8 {
    #[cfg(target_feature = "simd128")]
    let first = simd128::widen_first(samples);
    #[cfg(not(target_feature = "simd128"))]
    let first = i16x8::from_u8x16_low(samples);
    first
}

/// Converts the last 8 samples to 16 bits.
#[inline]
fn widen_last(samples: u8x16) -> i16x8 {
    #[cfg(target_feature = "simd128")]
    let last = simd128::widen_last(samples);
    #[cfg(not(target_feature = "simd128"))]
    let last = i16x8::from_u8x16_high(samples);
    last
}

/// Changes the `N` samples from a position.
#[inline]
pub(crate) fn write_row<const N: usize>(samples: &mut [u8], position: usize, row: &[u8; N]) {
    samples[position..position + N].copy_from_slice(row);
}
