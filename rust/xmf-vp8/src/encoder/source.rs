//! The picture to encode.

use crate::common::predict::MbPosition;
use crate::common::rows::read_row;
use crate::encoder::image::Image;

/// Samples of a macroblock.
#[derive(Debug, Clone)]
pub(crate) struct SourceMb {
    pub(crate) y: [u8; 256],
    /// U then V.
    pub(crate) uv: [[u8; 64]; 2],
}

impl SourceMb {
    pub(crate) fn new() -> Self {
        Self {
            y: [0; 256],
            uv: [[0; 64]; 2],
        }
    }

    /// Reads a macroblock. The last samples of the image are repeated outside of it.
    ///
    /// This changes `self`, because returning the samples copies them once more.
    #[allow(clippy::inline_always)] // Several callers would make the compiler leave it out.
    #[inline(always)]
    pub(crate) fn read(&mut self, image: &Image<'_>, MbPosition { row, col }: MbPosition) {
        read_block::<16>(image, 0, row, col, &mut self.y);
        for (i, samples) in self.uv.iter_mut().enumerate() {
            read_block::<8>(image, 1 + i, row, col, samples);
        }
    }

    /// Samples of a 4x4 luma block.
    pub(crate) fn block(&self, block: usize) -> [[u8; 4]; 4] {
        let start = 16 * 4 * (block / 4) + 4 * (block % 4);
        core::array::from_fn(|y| read_row(&self.y, start + y * 16))
    }
}

/// Reads the `SIZE` x `SIZE` samples of a plane that are in a macroblock.
#[inline]
fn read_block<const SIZE: usize>(image: &Image<'_>, p: usize, row: usize, col: usize, samples: &mut [u8]) {
    // Most macroblocks. The position of each row then only needs an addition.
    if let Some((data, stride)) = image.block::<SIZE>(p, row, col) {
        for (y, samples) in samples.chunks_exact_mut(SIZE).enumerate() {
            samples.copy_from_slice(&data[y * stride..][..SIZE]);
        }
        return;
    }
    let start = col * SIZE;
    for (y, samples) in samples.chunks_exact_mut(SIZE).enumerate() {
        let src = &image.row(p, row * SIZE + y)[start..];
        if src.len() >= SIZE {
            samples.copy_from_slice(&src[..SIZE]);
        } else {
            let (inside, outside) = samples.split_at_mut(src.len());
            inside.copy_from_slice(src);
            outside.fill(src[src.len() - 1]);
        }
    }
}
