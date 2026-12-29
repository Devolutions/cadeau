//! The picture to encode.

use crate::common::frame::{FrameBuffer, PlaneBuffer};
use crate::common::predict::MbPosition;
use crate::common::rows::{read_row, write_row};

/// Samples of a macroblock.
#[derive(Debug, Clone)]
pub(crate) struct SourceMb {
    pub(crate) y: [u8; 256],
    /// U then V.
    pub(crate) uv: [[u8; 64]; 2],
}

impl SourceMb {
    pub(crate) fn read(frame: &FrameBuffer, MbPosition { row, col }: MbPosition) -> Self {
        /// Reads `SIZE` x `SIZE` samples.
        #[inline]
        fn read<const SIZE: usize, const LEN: usize>(plane: &PlaneBuffer, row: usize, col: usize) -> [u8; LEN] {
            let start = plane.at(col * SIZE, row * SIZE);
            let mut samples = [0; LEN];
            for y in 0..SIZE {
                write_row::<SIZE>(&mut samples, y * SIZE, &read_row(&plane.data, start + y * plane.stride));
            }
            samples
        }
        let [y, u, v] = &frame.planes;
        Self {
            y: read::<16, 256>(y, row, col),
            uv: [u, v].map(|plane| read::<8, 64>(plane, row, col)),
        }
    }

    /// Samples of a 4x4 luma block.
    pub(crate) fn block(&self, block: usize) -> [[u8; 4]; 4] {
        let start = 16 * 4 * (block / 4) + 4 * (block % 4);
        core::array::from_fn(|y| read_row(&self.y, start + y * 16))
    }
}
