//! Arithmetic coding, and the probabilities that it uses: section 8.2 of the specification.

mod cdf;
mod default_cdfs;
mod range_decoder;
mod range_encoder;

pub use cdf::{Cdf, Cdfs, CoefCdfs, ModeCdfs, MvCdfs, MvComponentCdfs};
pub use range_decoder::RangeDecoder;
pub use range_encoder::RangeEncoder;

/// The least probability of a symbol.
const MIN_PROBABILITY: u32 = 4;

/// Returns the part of `range` that belongs to the symbols after one.
///
/// `probability` is the one of these symbols, and `after` is how many there are.
#[inline]
fn split(range: u32, probability: u16, after: usize) -> u32 {
    (((range >> 8) * u32::from(probability >> 6)) >> 1) + MIN_PROBABILITY * after as u32
}
