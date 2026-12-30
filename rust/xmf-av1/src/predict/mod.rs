//! Prediction of the samples: section 7.11 of the specification.

pub mod blend;
pub mod inter;
pub mod intra;
pub mod warp;

/// The longest side of a block.
pub const MAX_BLOCK: usize = 128;

/// `Round2()`: divides by `1 << bits`, and rounds.
#[inline(always)]
pub(crate) const fn round2(value: i32, bits: u32) -> i32 {
    (value + ((1 << bits) >> 1)) >> bits
}

/// `Round2Signed()`: the same for the magnitude.
#[inline(always)]
pub(crate) const fn round2_signed(value: i32, bits: u32) -> i32 {
    if value < 0 {
        -round2(-value, bits)
    } else {
        round2(value, bits)
    }
}
