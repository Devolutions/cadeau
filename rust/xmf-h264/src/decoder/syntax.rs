//! What a macroblock is made of, without regard to the two ways to write it in the stream.

use crate::error::{corrupt, Result};

/// `mb_type` of a macroblock with samples in the stream, among those of I slices.
pub const PCM_TYPE: u32 = 25;

/// Largest number of samples of a macroblock.
pub const MAX_PCM_LEN: usize = 768;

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

/// Context of a luma block of 8x8 in 4:4:4, which has a bit that tells if it is coded.
pub const MAYBE_CODED: usize = 0x80;

/// Reads samples with any number of bits from the start of `bytes`: those of the luma, then those of the chroma. Returns
/// the number of bytes.
pub fn read_samples(bytes: &[u8], depths: [u8; 2], out: &mut [u16]) -> Result<usize> {
    let (luma, chroma) = out.split_at_mut(256);
    let mut start = 0;
    for (samples, depth) in [(luma, depths[0]), (chroma, depths[1])] {
        // Each part has a whole number of bytes.
        let len = samples.len() * usize::from(depth) / 8;
        let mut bytes = bytes
            .get(start..start + len)
            .ok_or(corrupt("truncated samples"))?
            .iter();
        let (mut bits, mut count) = (0u32, 0);
        for sample in samples {
            while count < depth {
                bits = bits << 8 | u32::from(*bytes.next().unwrap_or(&0));
                count += 8;
            }
            count -= depth;
            *sample = (bits >> count & ((1 << depth) - 1)) as u16;
        }
        start += len;
    }
    Ok(start)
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

    /// `near` has the patterns of the macroblocks on the left and above. `has_chroma` is whether the pattern has a value
    /// for the chroma.
    fn coded_block_pattern(&mut self, is_intra: bool, near: [u8; 2], has_chroma: bool) -> u32;

    fn qp_difference(&mut self, context: usize) -> i32;

    /// The index in a list of `count` references.
    fn reference(&mut self, context: usize, count: u32) -> u32;

    /// A difference with the predicted vector. `sums` has the sizes of the differences of the blocks around.
    fn vector_difference(&mut self, sums: [u16; 2]) -> [i16; 2];

    /// The context of a transform block, by the number of coefficients of the blocks on the left and above.
    fn block_context(counts: [u8; 2], is_intra: bool) -> usize;

    /// Reads a transform block of at most `len` coefficients.
    ///
    /// `plane` is the one that the block is for in 4:4:4, and 0 in the other formats. `place` gets the index of each
    /// coefficient in the scan, and its value. Returns their number.
    fn block(
        &mut self,
        kind: BlockKind,
        plane: usize,
        context: usize,
        len: usize,
        place: impl FnMut(usize, i32),
    ) -> Result<u8>;

    /// Reads samples that are not coded: those of the luma, then those of the chroma. `depths` has their numbers of bits.
    fn samples(&mut self, depths: [u8; 2], out: &mut [u16]) -> Result<()>;

    /// Fails if more data was read than there is.
    fn check(&self) -> Result<()>;
}
