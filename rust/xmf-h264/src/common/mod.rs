//! What the decoder and the encoder share: planes, sample predictions, inverse transforms, edge filters and tables.
//!
//! The functions work on slices of planes. A block is the slice that starts at its first sample, with the distance from
//! a row to the next one (`stride`). When a function also needs the samples before a block, it takes the whole plane and
//! the position `at` of the first sample.

pub mod cabac;
pub mod cavlc;
pub mod edge_filter;
pub mod interpolate;
pub(crate) mod interpolate_avx2;
pub mod intra;
pub(crate) mod lanes;
pub(crate) mod lanes_avx2;
pub(crate) mod memory;
pub mod plane;
#[cfg(target_feature = "simd128")]
pub(crate) mod simd128;
pub mod tables;
pub mod transform;

/// Samples for tests: noise, then only black and white.
#[cfg(test)]
pub(crate) fn test_samples(len: usize) -> [Vec<u8>; 2] {
    let mut state = 1u32;
    let mut noise = || {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (state >> 24) as u8
    };
    let gray: Vec<u8> = (0..len).map(|_| noise()).collect();
    let extreme = gray.iter().map(|&sample| if sample < 128 { 0 } else { 255 }).collect();
    [gray, extreme]
}
