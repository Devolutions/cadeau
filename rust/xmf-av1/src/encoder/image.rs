//! The pictures that the caller gives, and their copy in the encoder.

use super::analysis::SQUARE;
use super::changes::PictureView;
use super::error::EncodeError;
use super::memory::{filled, OutOfMemory};
use super::samples::Samples;

/// Samples of a plane, one byte each.
#[derive(Debug, Clone, Copy)]
pub struct ImagePlane<'a> {
    /// The rows, from top to bottom. The last one can end after its last sample.
    pub data: &'a [u8],
    /// Distance between the starts of two rows, in bytes.
    pub stride: usize,
}

impl ImagePlane<'_> {
    fn check(&self, (width, height): (usize, usize)) -> Result<(), EncodeError> {
        let len = height
            .checked_sub(1)
            .and_then(|last_row| last_row.checked_mul(self.stride)?.checked_add(width));
        if width == 0 || self.stride < width || len.is_none_or(|len| self.data.len() < len) {
            return Err(EncodeError::PlaneTooSmall);
        }
        Ok(())
    }
}

/// Picture in YCbCr 4:2:0, or gray.
#[derive(Debug, Clone, Copy)]
pub struct Image<'a> {
    width: u32,
    height: u32,
    luma: ImagePlane<'a>,
    /// The U and V planes. `None` when the picture is gray.
    chroma: Option<[ImagePlane<'a>; 2]>,
}

impl<'a> Image<'a> {
    /// Creates an image from its Y, U and V planes. The chroma planes have half of the size, rounded up.
    ///
    /// # Errors
    ///
    /// Returns an error if a plane is too small.
    pub fn new(width: u32, height: u32, planes: [ImagePlane<'a>; 3]) -> Result<Self, EncodeError> {
        let [luma, chroma @ ..] = planes;
        let size = plane_size((width as usize, height as usize), 1);
        chroma.iter().try_for_each(|plane| plane.check(size))?;
        Ok(Self {
            chroma: Some(chroma),
            ..Self::gray(width, height, luma)?
        })
    }

    /// Creates an image that has only a Y plane.
    ///
    /// # Errors
    ///
    /// Returns an error if the plane is too small.
    pub fn gray(width: u32, height: u32, luma: ImagePlane<'a>) -> Result<Self, EncodeError> {
        luma.check((width as usize, height as usize))?;
        Ok(Self {
            width,
            height,
            luma,
            chroma: None,
        })
    }

    /// Width, in pixels.
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Height, in pixels.
    pub fn height(&self) -> u32 {
        self.height
    }

    /// Whether the image has only a Y plane.
    pub fn is_gray(&self) -> bool {
        self.chroma.is_none()
    }

    fn plane(&self, plane: usize) -> Option<ImagePlane<'a>> {
        match plane.checked_sub(1) {
            None => Some(self.luma),
            Some(index) => self.chroma.map(|chroma| chroma[index]),
        }
    }
}

fn plane_size((width, height): (usize, usize), plane: usize) -> (usize, usize) {
    if plane == 0 {
        (width, height)
    } else {
        (width.div_ceil(2), height.div_ceil(2))
    }
}

/// Copy of an image. Its last samples are repeated, up to whole superblocks.
#[derive(Debug, Clone)]
pub struct Source {
    planes: [Vec<u8>; 3],
    size: (usize, usize),
}

impl Source {
    const SUPERBLOCK: usize = 64;

    /// Without chroma, `plane_count` is 1 and the other planes are empty.
    pub fn new(width: usize, height: usize, plane_count: usize) -> Result<Self, OutOfMemory> {
        let mut source = Self {
            planes: Default::default(),
            size: (width, height),
        };
        for plane in 0..plane_count {
            source.planes[plane] = filled(0, source.stride(plane) * source.allocated_rows(plane))?;
        }
        Ok(source)
    }

    fn stride(&self, plane: usize) -> usize {
        plane_size((self.size.0.next_multiple_of(Self::SUPERBLOCK), 0), plane).0
    }

    fn allocated_rows(&self, plane: usize) -> usize {
        plane_size((0, self.size.1.next_multiple_of(Self::SUPERBLOCK)), plane).1
    }

    /// Copies an image of the same size. A gray image can also have chroma planes here.
    pub fn copy_from(&mut self, image: &Image<'_>) {
        for row in 0..self.size.1.div_ceil(SQUARE) {
            self.copy_row(image, row);
        }
    }

    /// Copies a row of squares of 8x8 luma samples. The last one also has the samples that are repeated.
    pub fn copy_row(&mut self, image: &Image<'_>, row: usize) {
        /// Chroma of gray samples.
        const NO_COLOUR: u8 = 128;

        debug_assert_eq!(self.size, (image.width as usize, image.height as usize));
        for p in 0..self.planes.len() {
            let (width, height) = plane_size(self.size, p);
            let stride = self.stride(p);
            let side = plane_size((0, SQUARE), p).1;
            let (start, end) = (row * side, (row + 1) * side);
            let copy = &mut self.planes[p];
            if copy.is_empty() {
                continue;
            }
            let lines = copy[start * stride..].chunks_exact_mut(stride).take(side);
            if let Some(plane) = image.plane(p) {
                let from = plane.data[start * plane.stride..].chunks(plane.stride);
                for (line, from) in lines.zip(from).take(height - start) {
                    line[..width].copy_from_slice(&from[..width]);
                    line[width..].fill(from[width - 1]);
                }
            } else {
                lines.for_each(|line| line.fill(NO_COLOUR));
            }
            if end < height {
                continue;
            }
            let end = height * stride;
            for start in (end..copy.len()).step_by(stride) {
                copy.copy_within(end - stride..end, start);
            }
        }
    }

    pub fn plane(&self, plane: usize) -> Samples<'_> {
        Samples::new(&self.planes[plane], self.stride(plane))
    }

    /// The planes, with sizes rounded up to whole blocks of 8x8.
    pub fn view(&self) -> PictureView<'_> {
        PictureView {
            planes: std::array::from_fn(|plane| self.plane(plane)),
            width: self.size.0.next_multiple_of(8),
            height: self.size.1.next_multiple_of(8),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn last_samples_are_repeated() {
        let luma: Vec<u8> = (0..7 * 3).collect();
        let chroma = [50, 51, 52, 0, 53, 54, 55];
        let planes = [(&luma[..], 7), (&chroma, 4), (&chroma, 4)].map(|(data, stride)| ImagePlane { data, stride });
        let image = Image::new(5, 3, planes).expect("the planes are large enough");
        let mut source = Source::new(5, 3, 3).unwrap();
        source.copy_from(&image);

        assert_eq!(source.plane(0).row(1, 8), [7, 8, 9, 10, 11, 11, 11, 11]);
        assert_eq!(source.plane(0).row(63, 6), [14, 15, 16, 17, 18, 18]);
        assert_eq!(source.plane(2).row(0, 4), [50, 51, 52, 52]);
        assert_eq!(source.plane(1).row(31, 32)[..4], [53, 54, 55, 55]);
    }

    #[test]
    fn planes_must_be_large_enough() {
        let plane = |len: usize, stride| ImagePlane {
            data: &[0; 100][..len],
            stride,
        };
        let error = Some(EncodeError::PlaneTooSmall);
        let create = |planes| Image::new(5, 3, planes).err();
        assert_eq!(create([plane(19, 7), plane(7, 4), plane(6, 3)]), None);
        assert_eq!(create([plane(18, 7), plane(7, 4), plane(6, 3)]), error);
        assert_eq!(create([plane(19, 4), plane(7, 4), plane(6, 3)]), error);
        assert_eq!(create([plane(19, 7), plane(7, 4), plane(5, 3)]), error);
        assert_eq!(create([plane(19, usize::MAX), plane(7, 4), plane(6, 3)]), error);
        assert_eq!(Image::new(0, 0, [plane(100, 10); 3]).err(), error);
    }
}
