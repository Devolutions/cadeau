use xmf_color::{ChromaFormat, Plane, PlaneMut};

use crate::changes::is_same_plane;
use crate::{Colors, Picture};

/// Format of a [`PictureBuffer`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct PictureFormat {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Bits of a sample.
    pub bit_depth: u8,
    /// Size of the U and V planes.
    pub chroma: ChromaFormat,
    /// Colors that the stream tells.
    pub colors: Colors,
    /// Colors that the file tells. They can be wrong if the stream has its own.
    pub file_colors: Colors,
}

impl PictureFormat {
    /// Returns the colors of the stream, or those of the file if the stream does not tell them.
    #[must_use]
    pub fn known_colors(&self) -> Colors {
        self.colors.or(self.file_colors)
    }
}

/// Copy of a decoded picture, which can be changed.
#[derive(Debug, Clone)]
pub struct PictureBuffer {
    format: PictureFormat,
    /// Y, U and V. The rows have no distance between them.
    planes: [Vec<u8>; 3],
}

impl PictureBuffer {
    /// Copies a picture that has the colors of the stream.
    pub(crate) fn new(picture: &Picture<'_>, file_colors: Colors) -> Self {
        let format = PictureFormat {
            width: picture.width,
            height: picture.height,
            bit_depth: picture.bit_depth,
            chroma: picture.chroma,
            colors: picture.colors,
            file_colors,
        };
        let mut buffer = Self {
            format,
            planes: Default::default(),
        };
        for (index, plane) in picture.planes.iter().enumerate() {
            let (row_len, rows) = buffer.plane_size(index);
            let copy = &mut buffer.planes[index];
            copy.reserve_exact(row_len * rows);
            if row_len > 0 {
                let rows = plane.data.chunks(plane.stride.max(1)).take(rows);
                rows.for_each(|row| copy.extend_from_slice(&row[..row_len]));
            }
        }
        buffer
    }

    /// Returns the picture with the [colors](PictureFormat::known_colors) that are known, to convert it.
    ///
    /// `time_ns` is the time that it gets.
    #[must_use]
    pub fn picture(&self, time_ns: u64) -> Picture<'_> {
        Picture {
            width: self.format.width,
            height: self.format.height,
            bit_depth: self.format.bit_depth,
            chroma: self.format.chroma,
            colors: self.format.known_colors(),
            time_ns,
            planes: self.planes(),
            alpha: None,
        }
    }

    /// Returns the format of the picture.
    #[must_use]
    pub fn format(&self) -> &PictureFormat {
        &self.format
    }

    /// Returns Y, U and V. Above 8 bits, a sample has two bytes, in the order of the processor. The last two are empty if the picture
    /// is monochrome.
    #[must_use]
    pub fn planes(&self) -> [Plane<'_>; 3] {
        [0, 1, 2].map(|index| Plane {
            data: &self.planes[index],
            stride: self.plane_size(index).0,
        })
    }

    /// Returns the same planes as [`planes`](Self::planes), to change them.
    pub fn planes_mut(&mut self) -> [PlaneMut<'_>; 3] {
        let strides = [0, 1, 2].map(|index| self.plane_size(index).0);
        let [y, u, v] = &mut self.planes;
        [(y, strides[0]), (u, strides[1]), (v, strides[2])].map(|(data, stride)| PlaneMut { data, stride })
    }

    /// Tells whether two pictures of 8 bits are the same for a viewer. An encoder improves a part of what does not change with each
    /// picture, so they are not exactly the same.
    pub(crate) fn is_like(&self, other: &Self) -> bool {
        /// Largest difference of a block of 8x8 samples.
        ///
        /// Encoders rarely make more, except VP8 with the lowest quality. A text cursor makes at least 897, even when it is grey, and
        /// a letter 1208.
        const MAX_BLOCK_DIFFERENCE: u32 = 880;
        /// Largest average difference of the samples of a plane. Encoders make up to 2, and a screen that becomes darker more.
        const MAX_AVERAGE_DIFFERENCE: u64 = 2;

        if self.format != other.format || self.format.bit_depth != 8 {
            return false;
        }
        self.planes
            .iter()
            .zip(&other.planes)
            .enumerate()
            .all(|(index, (plane, other))| {
                let differences = plane.iter().zip(other).map(|(a, b)| u64::from(a.abs_diff(*b)));
                let row_len = self.plane_size(index).0;
                differences.sum::<u64>() <= MAX_AVERAGE_DIFFERENCE * plane.len() as u64
                    && is_same_plane(plane, row_len, other, row_len, 8, MAX_BLOCK_DIFFERENCE)
            })
    }

    /// Returns the number of bytes of a row, and the number of rows.
    fn plane_size(&self, index: usize) -> (usize, usize) {
        // The picture was in memory, so its size fits.
        let (width, height) = (self.format.width as usize, self.format.height as usize);
        let (width, height) = match (index, self.format.chroma) {
            (0, _) | (_, ChromaFormat::I444) => (width, height),
            (_, ChromaFormat::Monochrome) => (0, 0),
            (_, ChromaFormat::I420) => (width.div_ceil(2), height.div_ceil(2)),
            (_, ChromaFormat::I422) => (width.div_ceil(2), height),
            (_, ChromaFormat::I440) => (width, height.div_ceil(2)),
        };
        (width * if self.format.bit_depth > 8 { 2 } else { 1 }, height)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIDTH: u32 = 64;
    const HEIGHT: u32 = 48;

    fn grey(level: u8, width: u32) -> PictureBuffer {
        let luma = vec![level; (width * HEIGHT) as usize];
        let chroma = vec![128; (width / 2 * HEIGHT / 2) as usize];
        let plane = |data, stride: u32| Plane {
            data,
            stride: stride as usize,
        };
        let picture = Picture {
            width,
            height: HEIGHT,
            bit_depth: 8,
            chroma: ChromaFormat::I420,
            colors: Colors::SCREEN,
            time_ns: 0,
            planes: [
                plane(&luma, width),
                plane(&chroma, width / 2),
                plane(&chroma, width / 2),
            ],
            alpha: None,
        };
        PictureBuffer::new(&picture, Colors::SCREEN)
    }

    #[test]
    fn small_differences_are_not_seen() {
        let picture = grey(100, WIDTH);
        assert!(picture.is_like(&picture.clone()));
        assert!(picture.is_like(&grey(102, WIDTH)));
        // The whole screen becomes brighter.
        assert!(!picture.is_like(&grey(103, WIDTH)));
        assert!(!picture.is_like(&grey(100, WIDTH / 2)));
        for index in 0..3 {
            // Eight samples of a block, which are not in the first one.
            for (level, is_like) in [(110, true), (111, false)] {
                let mut other = picture.clone();
                let stride = other.plane_size(index).0;
                let start = other.planes[index][0];
                let level = start + level;
                other.planes[index][stride * 9 + 16..][..8].fill(level);
                assert_eq!(picture.is_like(&other), is_like, "plane {index}, {level}");
                assert_eq!(other.is_like(&picture), is_like, "plane {index}, {level}");
            }
        }
    }
}
