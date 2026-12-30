//! What a macroblock is made of, without regard to the two ways to write it in the stream.

use crate::error::Result;

/// `mb_type` of a macroblock with samples in the stream, among those of I slices.
pub const PCM_TYPE: u32 = 25;

/// Number of samples of a macroblock.
pub const PCM_LEN: usize = 384;

/// Count of coefficients of a block that is not in the slice.
pub const NO_BLOCK: u8 = 0x80;

/// A kind of transform block. The discriminant is `ctxBlockCat`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum BlockKind {
    /// The first coefficients of the blocks of an intra 16x16 macroblock.
    LumaDc = 0,
    /// Their other coefficients.
    LumaAc = 1,
    Luma4x4 = 2,
    ChromaDc = 3,
    ChromaAc = 4,
    Luma8x8 = 5,
}

/// Reads the elements of a slice. The numbers are those of the specification.
///
/// The arguments called `context` say what is around the macroblock. Only CABAC uses them.
pub trait Syntax {
    const IS_CABAC: bool;

    /// Whether the next macroblock is skipped, in P and B slices.
    fn is_skipped(&mut self, is_b: bool, context: impl FnOnce() -> usize) -> bool;

    /// Whether there is a macroblock after this one.
    fn has_more(&mut self, was_skipped: bool) -> bool;

    /// `mb_type` in I slices.
    fn i_type(&mut self, context: usize) -> u32;

    /// `mb_type` in P slices. The types of I slices start at 5.
    fn p_type(&mut self) -> u32;

    /// `mb_type` in B slices. The types of I slices start at 23.
    fn b_type(&mut self, context: usize) -> u32;

    fn p_sub_type(&mut self) -> u32;

    fn b_sub_type(&mut self) -> u32;

    fn has_transform_8x8(&mut self, context: usize) -> bool;

    /// The intra mode of a block among those that are not the predicted one, or `None` for the predicted one.
    fn intra_mode(&mut self) -> Option<u8>;

    fn chroma_mode(&mut self, context: usize) -> u32;

    /// `near` has the patterns of the macroblocks on the left and above.
    fn coded_block_pattern(&mut self, is_intra: bool, near: [u8; 2]) -> u32;

    fn qp_difference(&mut self, context: usize) -> i32;

    /// The index in a list of `count` references.
    fn reference(&mut self, context: usize, count: u32) -> u32;

    /// A difference with the predicted vector. `sums` has the sizes of the differences of the blocks around.
    fn vector_difference(&mut self, sums: [u16; 2]) -> [i16; 2];

    /// The context of a transform block, by the number of coefficients of the blocks on the left and above.
    fn block_context(counts: [u8; 2], is_intra: bool) -> usize;

    /// Reads a transform block of at most `len` coefficients.
    ///
    /// `place` gets the index of each one in the scan, and its value. Returns their number.
    fn block(&mut self, kind: BlockKind, context: usize, len: usize, place: impl FnMut(usize, i32)) -> Result<u8>;

    /// Reads samples that are not coded.
    fn samples(&mut self, out: &mut [u8; PCM_LEN]) -> Result<()>;

    /// Fails if more data was read than there is.
    fn check(&self) -> Result<()>;
}
