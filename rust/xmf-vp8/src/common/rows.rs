//! Access to short rows of samples.
//!
//! Positions are faster than `chunks`, which divides by the stride.

use wide::u8x16;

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

/// Changes the `N` samples from a position.
#[inline]
pub(crate) fn write_row<const N: usize>(samples: &mut [u8], position: usize, row: &[u8; N]) {
    samples[position..position + N].copy_from_slice(row);
}
