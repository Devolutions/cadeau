use xmf_color::{ChromaFormat, Plane, PlaneMut};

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
    pub(super) fn new(picture: &Picture<'_>, file_colors: Colors) -> Self {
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
