//! Pictures: the frames to encode, and those that the decoder makes.

use std::ops::Range;

use super::image::Image;
use super::macroblock::{Macroblock, MbRecord};
use super::slice::Target;
use crate::common::memory::filled;
use crate::common::plane::{Plane, CHROMA_PADDING, LUMA_PADDING};

/// A picture with a size in whole macroblocks.
#[derive(Debug, Clone)]
pub(super) struct Picture {
    pub(super) planes: [Plane; 3],
    pub(super) records: Vec<MbRecord>,
    /// Whether the picture is a key frame.
    pub(super) key: bool,
    /// Number of the frame.
    pub(super) number: u32,
    pub(super) average_quantizer: i32,
    /// Cost above which a longer search of the motion of a screen is worth it. It stays when the picture changes.
    pub(super) search_threshold: u32,
}

impl Picture {
    /// Creates a picture of this number of macroblocks. Returns `None` if there is not enough memory.
    pub(super) fn new(mb_width: usize, mb_height: usize) -> Option<Self> {
        let chroma = || Plane::new(mb_width * 8, mb_height * 8, CHROMA_PADDING);
        let count = mb_width.checked_mul(mb_height)?;
        Some(Picture {
            planes: [
                Plane::new(mb_width * 16, mb_height * 16, LUMA_PADDING)?,
                chroma()?,
                chroma()?,
            ],
            records: filled(MbRecord::default(), count)?,
            key: false,
            number: 0,
            average_quantizer: 0,
            search_threshold: u32::MAX,
        })
    }

    /// Strides of the luma and of the chroma.
    pub(super) fn strides(&self) -> [usize; 2] {
        [self.planes[0].stride(), self.planes[1].stride()]
    }

    /// Positions of the first samples of a macroblock, in the luma and in the chroma.
    pub(super) fn position(&self, mb_x: usize, mb_y: usize) -> [usize; 2] {
        [
            self.planes[0].position(16 * mb_x, 16 * mb_y),
            self.planes[1].position(8 * mb_x, 8 * mb_y),
        ]
    }

    pub(super) fn extend_borders(&mut self) {
        self.planes.iter_mut().for_each(Plane::extend_borders);
    }

    /// Extends the borders next to these rows of macroblocks.
    pub(super) fn extend_borders_of_rows(&mut self, rows: Range<usize>) {
        for (p, plane) in self.planes.iter_mut().enumerate() {
            let side = if p == 0 { 16 } else { 8 };
            plane.extend_borders_of_rows(side * rows.start..side * rows.end);
        }
    }

    /// Copies an image of this size. The rest of the macroblocks repeats its last column and row, or becomes black.
    pub(super) fn fill(&mut self, image: &Image<'_>, [width, height]: [usize; 2], repeat_edges: bool) {
        for (p, plane) in self.planes.iter_mut().enumerate() {
            let (width, height) = if p == 0 {
                (width, height)
            } else {
                (width / 2, height / 2)
            };
            let black = if p == 0 { 0 } else { 0x80 };
            let (stride, padding) = (plane.stride(), plane.padding());
            let (full_width, full_height) = (plane.width(), plane.height());
            let rows = plane.samples_mut()[padding * stride..].chunks_exact_mut(stride);
            for (y, row) in rows.take(full_height).enumerate() {
                let row = &mut row[padding..][..full_width];
                if y < height || repeat_edges {
                    row[..width].copy_from_slice(image.row(p, y.min(height - 1), width));
                    let last = if repeat_edges { row[width - 1] } else { black };
                    row[width..].fill(last);
                } else {
                    row.fill(black);
                }
            }
        }
    }

    /// The whole picture as a target, with its macroblocks.
    pub(super) fn target<'a>(&'a mut self, mbs: &'a mut [Macroblock]) -> Target<'a> {
        let start = self.position(0, 0);
        let strides = self.strides();
        let [y, u, v] = &mut self.planes;
        Target {
            planes: [y.samples_mut(), u.samples_mut(), v.samples_mut()],
            strides,
            start,
            mbs,
            records: &mut self.records,
            first_row: 0,
        }
    }
}
