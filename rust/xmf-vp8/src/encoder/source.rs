//! The picture to encode.

use crate::common::frame::FrameBuffer;
use crate::common::predict::MbPosition;

/// Samples of a macroblock.
#[derive(Debug, Clone)]
pub(crate) struct SourceMb {
    pub(crate) y: [u8; 256],
    /// U then V.
    pub(crate) uv: [[u8; 64]; 2],
}

impl SourceMb {
    pub(crate) fn read(frame: &FrameBuffer, MbPosition { row, col }: MbPosition) -> Self {
        fn read<const LEN: usize>(
            plane: &crate::common::frame::PlaneBuffer,
            x: usize,
            y: usize,
            size: usize,
        ) -> [u8; LEN] {
            let mut samples = [0; LEN];
            let rows = plane.data[plane.at(x, y)..].chunks(plane.stride);
            for (samples, row) in samples.chunks_exact_mut(size).zip(rows) {
                samples.copy_from_slice(&row[..size]);
            }
            samples
        }
        Self {
            y: read(&frame.planes[0], col * 16, row * 16, 16),
            uv: [1, 2].map(|p| read(&frame.planes[p], col * 8, row * 8, 8)),
        }
    }

    /// Samples of a 4x4 luma block.
    pub(crate) fn block(&self, block: usize) -> [[u8; 4]; 4] {
        let start = 16 * 4 * (block / 4) + 4 * (block % 4);
        core::array::from_fn(|y| core::array::from_fn(|x| self.y[start + y * 16 + x]))
    }
}
