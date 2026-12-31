use core::fmt;

use xmf_color::{
    bgra_to_yuv420, bgra_to_yuv444, ChromaFormat, Matrix, Plane, PlaneMut, Range, Size, Yuv420Mut, Yuv444Mut,
};

use crate::encoder::Frame;
use crate::Picture;

/// How many samples the colors of a picture to encode have.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Chroma {
    /// One for 2x2 pixels.
    #[default]
    I420,
    /// One for each pixel.
    I444,
}

/// Picture for a [`VideoEncoder`](crate::VideoEncoder), in YCbCr with BT.709 and the full range.
pub struct EncoderInput {
    width: u32,
    height: u32,
    size: Size,
    chroma: Chroma,
    chroma_width: usize,
    y: Vec<u8>,
    u: Vec<u8>,
    v: Vec<u8>,
}

impl fmt::Debug for EncoderInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EncoderInput")
            .field("size", &self.size)
            .field("chroma", &self.chroma)
            .finish_non_exhaustive()
    }
}

impl EncoderInput {
    /// Creates a 4:2:0 picture. Returns `None` if there is not enough memory.
    #[must_use]
    pub fn new(size: Size) -> Option<Self> {
        Self::with_chroma(size, Chroma::I420)
    }

    /// Creates a picture of any format. Returns `None` if there is not enough memory.
    #[must_use]
    pub fn with_chroma(size: Size, chroma: Chroma) -> Option<Self> {
        let (width, height) = (u32::try_from(size.width).ok()?, u32::try_from(size.height).ok()?);
        let (chroma_width, chroma_height) = match chroma {
            Chroma::I420 => (size.width.div_ceil(2), size.height.div_ceil(2)),
            Chroma::I444 => (size.width, size.height),
        };
        Some(Self {
            width,
            height,
            size,
            chroma,
            chroma_width,
            y: zeros(size.width, size.height)?,
            u: zeros(chroma_width, chroma_height)?,
            v: zeros(chroma_width, chroma_height)?,
        })
    }

    /// Creates a picture whose size is even, for a frame of this size. Returns `None` if there is not enough memory.
    #[must_use]
    pub fn even(size: Size, chroma: Chroma) -> Option<Self> {
        let size = Size {
            width: size.width.checked_next_multiple_of(2)?,
            height: size.height.checked_next_multiple_of(2)?,
        };
        Self::with_chroma(size, chroma)
    }

    /// Whether [`Self::even`] would give a picture of the same size.
    #[must_use]
    pub fn is_even_size_of(&self, size: Size) -> bool {
        size.width.checked_next_multiple_of(2) == Some(self.size.width)
            && size.height.checked_next_multiple_of(2) == Some(self.size.height)
    }

    /// Whether [`Self::update_all`] and [`Self::copy_from`] can take a frame of this size.
    #[must_use]
    pub fn is_for(&self, size: Size) -> bool {
        size == self.size || self.is_even_size_of(size)
    }

    /// Replaces the whole picture, whose size is the one of the frame or of [`Self::even`], with a frame in BGRA. Returns `false`
    /// if the frame is invalid.
    ///
    /// A column and a row that the frame does not have are a copy of its last one. The chroma planes of 4:2:0 always have them.
    #[must_use]
    pub fn update_all(&mut self, frame: Plane<'_>, size: Size) -> bool {
        if !self.update(frame, size) {
            return false;
        }
        self.repeat_edges(size);
        true
    }

    /// Fills the column and the row that a frame of this size does not have.
    fn repeat_edges(&mut self, size: Size) {
        let stride = self.size.width;
        if size.width == 0 || size.height == 0 {
            return;
        }
        let planes = match self.chroma {
            Chroma::I420 => 1,
            Chroma::I444 => 3,
        };
        for plane in [&mut self.y, &mut self.u, &mut self.v].into_iter().take(planes) {
            if size.width < stride {
                for row in plane.chunks_exact_mut(stride) {
                    row[size.width] = row[size.width - 1];
                }
            }
            if size.height < self.size.height {
                let last = (size.height - 1) * stride;
                plane.copy_within(last..last + stride, last + stride);
            }
        }
    }

    /// Does the same as [`Self::update_all`] with a decoded picture.
    ///
    /// Returns `false` without a change if its samples are not those of a 4:2:0 picture to encode: it then has to be converted to
    /// BGRA before.
    #[must_use]
    pub fn copy_from(&mut self, picture: &Picture<'_>) -> bool {
        let has_same_samples = self.chroma == Chroma::I420
            && picture.chroma == ChromaFormat::I420
            && picture.bit_depth == 8
            && picture.colors.for_conversion() == Some((Matrix::Bt709, Range::Full));
        let (Ok(width), Ok(height)) = (usize::try_from(picture.width), usize::try_from(picture.height)) else {
            return false;
        };
        let size = Size { width, height };
        has_same_samples && self.copy_planes(picture.planes, size)
    }

    /// Copies the planes of a decoded picture that has 8 bits and the same chroma. Returns `false` if its size is not for this one.
    pub(crate) fn copy_planes(&mut self, planes: [Plane<'_>; 3], size: Size) -> bool {
        if !self.is_for(size) {
            return false;
        }
        let Size { width, height } = size;
        let chroma_size = match self.chroma {
            Chroma::I420 => (width.div_ceil(2), height.div_ceil(2)),
            Chroma::I444 => (width, height),
        };
        let [y, u, v] = planes;
        copy_plane(y, (width, height), &mut self.y, self.size.width);
        copy_plane(u, chroma_size, &mut self.u, self.chroma_width);
        copy_plane(v, chroma_size, &mut self.v, self.chroma_width);
        self.repeat_edges(size);
        true
    }

    /// Replaces the top left corner of the picture with a frame in BGRA. Returns `false` if the frame is too large or invalid.
    #[must_use]
    pub fn update(&mut self, frame: Plane<'_>, size: Size) -> bool {
        if size.width > self.size.width || size.height > self.size.height {
            return false;
        }
        let plane = |data, stride| PlaneMut { data, stride };
        let y = plane(&mut self.y, self.size.width);
        let u = plane(&mut self.u, self.chroma_width);
        let v = plane(&mut self.v, self.chroma_width);
        match self.chroma {
            Chroma::I420 => bgra_to_yuv420(frame, &mut Yuv420Mut { y, u, v }, size).is_ok(),
            Chroma::I444 => bgra_to_yuv444(frame, &mut Yuv444Mut { y, u, v }, size).is_ok(),
        }
    }

    /// Format of the colors.
    #[must_use]
    pub fn chroma(&self) -> Chroma {
        self.chroma
    }

    /// Width in pixels.
    #[must_use]
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Height in pixels.
    #[must_use]
    pub fn height(&self) -> u32 {
        self.height
    }

    pub(crate) fn frame(&self) -> Frame<'_> {
        Frame {
            width: self.width,
            height: self.height,
            chroma: self.chroma,
            planes: self.planes(),
        }
    }

    /// The Y, U and V planes, with the distance between their rows.
    #[must_use]
    pub fn planes(&self) -> [(&[u8], usize); 3] {
        [
            (&self.y, self.size.width),
            (&self.u, self.chroma_width),
            (&self.v, self.chroma_width),
        ]
    }
}

/// Copies the rows of a decoded picture. The decoder gives planes that have them all.
fn copy_plane(source: Plane<'_>, (width, height): (usize, usize), target: &mut [u8], stride: usize) {
    let rows = source.data.chunks(source.stride.max(1)).take(height);
    for (from, to) in rows.zip(target.chunks_exact_mut(stride.max(1))) {
        to[..width].copy_from_slice(&from[..width]);
    }
}

fn zeros(width: usize, height: usize) -> Option<Vec<u8>> {
    let len = width.checked_mul(height)?;
    let mut plane = Vec::new();
    plane.try_reserve_exact(len).ok()?;
    plane.resize(len, 0);
    Some(plane)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)] // Tests can panic.

    use super::*;
    use crate::Colors;

    /// Picture of 5x3 whose samples are all different.
    fn odd_picture<'a>(y: &'a [u8], u: &'a [u8], v: &'a [u8]) -> Picture<'a> {
        let plane = |data, stride| Plane { data, stride };
        Picture {
            width: 5,
            height: 3,
            bit_depth: 8,
            chroma: ChromaFormat::I420,
            colors: Colors {
                matrix: 1,
                range: Some(Range::Full),
            },
            time_ns: 0,
            planes: [plane(y, 7), plane(u, 4), plane(v, 3)],
            alpha: None,
        }
    }

    #[test]
    fn a_decoded_picture_is_copied_with_its_edges() {
        let y: Vec<u8> = (0..21).collect();
        let (u, v): (Vec<u8>, Vec<u8>) = ((100..108).collect(), (200..206).collect());
        let picture = odd_picture(&y, &u, &v);

        let mut even = EncoderInput::even(Size { width: 5, height: 3 }, Chroma::I420).unwrap();
        assert!(even.copy_from(&picture));
        let [luma, blue, red] = even.planes();
        let rows = [
            [0, 1, 2, 3, 4, 4],
            [7, 8, 9, 10, 11, 11],
            [14, 15, 16, 17, 18, 18],
            [14, 15, 16, 17, 18, 18],
        ];
        assert_eq!(luma, (rows.concat().as_slice(), 6));
        assert_eq!(blue, ([100, 101, 102, 104, 105, 106].as_slice(), 3));
        assert_eq!(red, ([200, 201, 202, 203, 204, 205].as_slice(), 3));

        let mut same = EncoderInput::new(Size { width: 5, height: 3 }).unwrap();
        assert!(same.copy_from(&picture));
        assert_eq!(same.planes()[0].0[..10], [0, 1, 2, 3, 4, 7, 8, 9, 10, 11]);
    }

    #[test]
    fn a_picture_with_other_samples_is_not_copied() {
        let samples = [90; 64];
        let picture = odd_picture(&samples, &samples, &samples);
        let size = Size { width: 5, height: 3 };
        let mut input = EncoderInput::new(size).unwrap();

        let mut studio = picture;
        studio.colors.range = Some(Range::Studio);
        let mut deep = picture;
        deep.bit_depth = 10;
        let mut full = picture;
        full.chroma = ChromaFormat::I444;
        let mut large = picture;
        large.width = 9;
        for other in [studio, deep, full, large] {
            assert!(!input.copy_from(&other), "{other:?}");
        }
        assert_eq!(input.planes()[0].0, [0; 15]);
        let mut colors = EncoderInput::with_chroma(size, Chroma::I444).unwrap();
        assert!(!colors.copy_from(&picture));
    }
}
