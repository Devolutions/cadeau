//! Pictures without bytes between their rows, as a canvas has them.

use xmf_color::{
    bgra_row_to_luma, bgra_rows_to_chroma, yuv420_to_bgra, yuv444_to_bgra, Plane, PlaneMut, Yuv420, Yuv444,
};
use xmf_xpp::{PlaneError, Rect, Size};

use crate::Error;

pub(crate) const BYTES_PER_PIXEL: usize = 4;

/// Order of the bytes of a pixel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PixelFormat {
    /// The order of a canvas.
    #[default]
    Rgba,
    /// The order of Windows, and of the rest of Cadeau.
    Bgra,
}

/// Swaps red and blue, which converts between both formats.
pub fn swap_red_blue(pixels: &mut [u8]) {
    for pixel in pixels.chunks_exact_mut(BYTES_PER_PIXEL) {
        pixel.swap(0, 2);
    }
}

/// Returns the area that contains all differences between two pictures, made of tiles of 16x16 pixels.
///
/// The format does not matter. Returns `None` if the pictures are equal.
///
/// # Errors
///
/// Fails if a picture does not have this size.
pub fn changed_area(first: &[u8], second: &[u8], width: u32, height: u32) -> Result<Option<Rect>, Error> {
    let size = check_size(first, width, height)?;
    check_size(second, width, height)?;
    let plane = |data| xmf_xpp::Plane::new(data, stride(size));
    xmf_xpp::compare32(plane(first), plane(second), size).map_err(Error::failed("compare"))
}

/// Multiplies the colors by alpha, in place.
///
/// # Errors
///
/// Fails if the picture does not have this size.
pub fn premultiply_alpha(pixels: &mut [u8], width: u32, height: u32) -> Result<(), Error> {
    in_place(pixels, width, height, xmf_xpp::multiply_alpha_in_place)
}

/// Divides the colors by alpha, in place.
///
/// # Errors
///
/// Fails if the picture does not have this size.
pub fn unpremultiply_alpha(pixels: &mut [u8], width: u32, height: u32) -> Result<(), Error> {
    in_place(pixels, width, height, xmf_xpp::unmultiply_alpha_in_place)
}

fn in_place(
    pixels: &mut [u8],
    width: u32,
    height: u32,
    convert: impl FnOnce(&mut xmf_xpp::PlaneMut<'_, u8>, Size) -> Result<(), PlaneError>,
) -> Result<(), Error> {
    let size = check_size(pixels, width, height)?;
    convert(&mut xmf_xpp::PlaneMut::new(pixels, stride(size)), size).map_err(Error::failed("convert"))
}

/// The size of a picture that was checked, so that a row fits in memory.
fn stride(size: Size) -> isize {
    isize::try_from(size.width * BYTES_PER_PIXEL).unwrap_or(isize::MAX)
}

fn check_size(pixels: &[u8], width: u32, height: u32) -> Result<Size, Error> {
    let len = u64::from(width) * u64::from(height);
    let len = len.checked_mul(BYTES_PER_PIXEL as u64);
    if width == 0 || height == 0 || len != u64::try_from(pixels.len()).ok() {
        return Err(Error::InvalidArgument("the pixels do not have the size of the picture"));
    }
    match (usize::try_from(width), usize::try_from(height)) {
        (Ok(width), Ok(height)) => Ok(Size { width, height }),
        _ => Err(Error::InvalidArgument("the picture is too large")),
    }
}

/// Makes the blocks of 8x8 pixels that are fully transparent black.
///
/// The hidden pixels of the other blocks keep their colors. Otherwise, the edges of what is visible would be larger to encode, and get
/// a dark border.
pub(crate) fn flatten_hidden(pixels: &mut [u8], width: usize) {
    /// Width and height of a block, in pixels.
    const BLOCK: usize = 8;

    let stride = width * BYTES_PER_PIXEL;
    for rows in pixels.chunks_mut(stride * BLOCK) {
        for start in (0..stride).step_by(BLOCK * BYTES_PER_PIXEL) {
            let block = start..stride.min(start + BLOCK * BYTES_PER_PIXEL);
            let is_hidden = rows.chunks_exact(stride).all(|row| {
                let mut pixels = row[block.clone()].chunks_exact(BYTES_PER_PIXEL);
                pixels.all(|pixel| pixel[3] == 0)
            });
            if is_hidden {
                for row in rows.chunks_exact_mut(stride) {
                    row[block.clone()].fill(0);
                }
            }
        }
    }
}

/// Copies the samples of a plane to the alpha of pixels that have the same size.
pub(crate) fn set_alpha(pixels: &mut [u8], width: usize, (alpha, stride): (&[u8], usize)) {
    let rows = pixels.chunks_exact_mut((width * BYTES_PER_PIXEL).max(1));
    for (pixels, alpha) in rows.zip(alpha.chunks(stride.max(1))) {
        for (pixel, alpha) in pixels.chunks_exact_mut(BYTES_PER_PIXEL).zip(alpha) {
            pixel[3] = *alpha;
        }
    }
}

/// Picture in full range BT.709 YCbCr 4:2:0, which the encoders take.
pub struct YuvPicture {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) size: Size,
    /// Y, U and V.
    planes: [Vec<u8>; 3],
    /// Two rows of pixels in BGRA.
    rows: Vec<u8>,
}

impl YuvPicture {
    /// Creates a black picture.
    ///
    /// # Errors
    ///
    /// Fails if there is not enough memory.
    pub fn new(width: u32, height: u32) -> Result<Self, Error> {
        let too_large = || Error::InvalidArgument("the picture is too large");
        let size = Size {
            width: usize::try_from(width).map_err(|_| too_large())?,
            height: usize::try_from(height).map_err(|_| too_large())?,
        };
        let plane = |width: usize, height: usize, sample| {
            let len = width.checked_mul(height).ok_or_else(too_large)?;
            let mut plane = Vec::new();
            plane.try_reserve_exact(len).map_err(|_| too_large())?;
            plane.resize(len, sample);
            Ok(plane)
        };
        let (chroma_width, chroma_height) = (size.width.div_ceil(2), size.height.div_ceil(2));
        let row_len = size.width.checked_mul(BYTES_PER_PIXEL).ok_or_else(too_large)?;
        Ok(Self {
            width,
            height,
            size,
            planes: [
                plane(size.width, size.height, 0)?,
                plane(chroma_width, chroma_height, 128)?,
                plane(chroma_width, chroma_height, 128)?,
            ],
            rows: plane(row_len, 2, 0)?,
        })
    }

    /// Replaces the picture.
    ///
    /// # Errors
    ///
    /// Fails if the pixels do not have the size of the picture.
    pub fn set(&mut self, pixels: &[u8], format: PixelFormat) -> Result<(), Error> {
        let Size { width, .. } = check_size(pixels, self.width, self.height)?;
        let row_len = width * BYTES_PER_PIXEL;
        let chroma_width = width.div_ceil(2);
        let [y, u, v] = &mut self.planes;
        let luma = y.chunks_mut(2 * width);
        let chroma = u.chunks_exact_mut(chroma_width).zip(v.chunks_exact_mut(chroma_width));
        // Two rows at a time, so that they stay in the cache.
        for ((pixels, luma), (u, v)) in pixels.chunks(2 * row_len).zip(luma).zip(chroma) {
            let pixels = match format {
                PixelFormat::Bgra => pixels,
                PixelFormat::Rgba => {
                    let rows = &mut self.rows[..pixels.len()];
                    rows.copy_from_slice(pixels);
                    swap_red_blue(rows);
                    rows
                }
            };
            let (top, bottom) = pixels.split_at(row_len);
            for (pixels, luma) in pixels.chunks_exact(row_len).zip(luma.chunks_exact_mut(width)) {
                bgra_row_to_luma(pixels, luma).map_err(Error::failed("convert the picture"))?;
            }
            bgra_rows_to_chroma(top, bottom, u, v).map_err(Error::failed("convert the picture"))?;
        }
        Ok(())
    }

    /// Replaces the luma by the alpha of the pixels, whose format does not matter. The chroma does not change.
    ///
    /// # Errors
    ///
    /// Fails if the pixels do not have the size of the picture.
    pub(crate) fn set_to_alpha(&mut self, pixels: &[u8]) -> Result<(), Error> {
        check_size(pixels, self.width, self.height)?;
        let [luma, _, _] = &mut self.planes;
        for (pixel, luma) in pixels.chunks_exact(BYTES_PER_PIXEL).zip(luma) {
            *luma = pixel[3];
        }
        Ok(())
    }

    /// The samples and the stride of each plane.
    pub fn planes(&self) -> [(&[u8], usize); 3] {
        let chroma_width = self.size.width.div_ceil(2);
        let [y, u, v] = &self.planes;
        [(y, self.size.width), (u, chroma_width), (v, chroma_width)]
    }
}

/// How many pixels share a sample of U and V.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Chroma {
    /// 2x2 pixels (4:2:0).
    Subsampled,
    /// None: each pixel has its own (4:4:4).
    Full,
}

/// Converts full range BT.709 YCbCr to `pixels`, which is replaced.
pub(crate) fn to_pixels(
    planes: [(&[u8], usize); 3],
    chroma: Chroma,
    (width, height): (u32, u32),
    format: PixelFormat,
    pixels: &mut Vec<u8>,
) -> Result<(), Error> {
    let too_large = || Error::InvalidArgument("the picture is too large");
    let size = Size {
        width: usize::try_from(width).map_err(|_| too_large())?,
        height: usize::try_from(height).map_err(|_| too_large())?,
    };
    let stride = size.width.checked_mul(BYTES_PER_PIXEL).ok_or_else(too_large)?;
    let len = stride.checked_mul(size.height).ok_or_else(too_large)?;
    pixels
        .try_reserve_exact(len.saturating_sub(pixels.len()))
        .map_err(|_| too_large())?;
    pixels.resize(len, 0);
    let [y, u, v] = planes.map(|(data, stride)| Plane { data, stride });
    let mut target = PlaneMut { data: pixels, stride };
    match chroma {
        Chroma::Subsampled => yuv420_to_bgra(Yuv420 { y, u, v }, &mut target, size),
        Chroma::Full => yuv444_to_bgra(Yuv444 { y, u, v }, &mut target, size),
    }
    .map_err(Error::failed("convert the picture"))?;
    if format == PixelFormat::Rgba {
        swap_red_blue(pixels);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Any pixels.
    fn pixels(width: u32, height: u32) -> Vec<u8> {
        (0..width * height * 4).map(|i| (i * 37 % 251) as u8).collect()
    }

    #[test]
    fn both_formats_give_the_same_samples_as_a_whole_conversion() {
        for (width, height) in [(1, 1), (2, 3), (17, 5), (64, 48), (33, 34)] {
            let bgra = pixels(width, height);
            let mut rgba = bgra.clone();
            swap_red_blue(&mut rgba);
            let picture = |pixels: &[u8], format| {
                let mut picture = YuvPicture::new(width, height).expect("small picture");
                picture.set(pixels, format).expect("the size is right");
                picture
            };
            let (first, second) = (picture(&bgra, PixelFormat::Bgra), picture(&rgba, PixelFormat::Rgba));
            assert_eq!(first.planes, second.planes);

            let mut expected = YuvPicture::new(width, height).expect("small picture");
            let (size, stride) = (expected.size, expected.size.width);
            let [y, u, v] = &mut expected.planes;
            let plane = |data, stride| PlaneMut { data, stride };
            let mut planes = xmf_color::Yuv420Mut {
                y: plane(y, stride),
                u: plane(u, stride.div_ceil(2)),
                v: plane(v, stride.div_ceil(2)),
            };
            let source = Plane {
                data: &bgra,
                stride: stride * 4,
            };
            xmf_color::bgra_to_yuv420(source, &mut planes, size).expect("the size is right");
            assert_eq!(first.planes, expected.planes);

            let (mut bgra, mut rgba) = (Vec::new(), Vec::new());
            to_pixels(
                first.planes(),
                Chroma::Subsampled,
                (width, height),
                PixelFormat::Bgra,
                &mut bgra,
            )
            .expect("the size is right");
            to_pixels(
                first.planes(),
                Chroma::Subsampled,
                (width, height),
                PixelFormat::Rgba,
                &mut rgba,
            )
            .expect("the size is right");
            swap_red_blue(&mut rgba);
            assert_eq!(bgra, rgba);
        }
    }

    #[test]
    fn wrong_sizes_are_refused() {
        let mut picture = YuvPicture::new(4, 2).expect("small picture");
        assert!(picture.set(&[0; 31], PixelFormat::Rgba).is_err());
        assert!(picture.set(&[0; 33], PixelFormat::Rgba).is_err());
        assert!(changed_area(&[0; 32], &[0; 31], 4, 2).is_err());
        assert!(changed_area(&[], &[], 0, 2).is_err());
        assert!(premultiply_alpha(&mut [0; 32], u32::MAX, u32::MAX).is_err());
    }

    #[test]
    fn only_blocks_that_are_fully_hidden_are_flattened() {
        // Blocks of 8, 8 and 4 pixels per row, and of 8 and 2 rows. One pixel is visible, in the second one.
        let (width, height) = (20, 10);
        let mut picture: Vec<u8> = [10, 20, 30, 0].repeat(width * height);
        picture[4 * (7 * width + 8) + 3] = 1;
        flatten_hidden(&mut picture, width);
        for (i, pixel) in picture.chunks_exact(4).enumerate() {
            let is_kept = (8..16).contains(&(i % width)) && i / width < 8;
            let expected = if is_kept { [10, 20, 30] } else { [0; 3] };
            assert_eq!(pixel[..3], expected, "pixel {i}");
        }
    }

    #[test]
    fn the_changed_area_is_found() {
        let first = pixels(40, 20);
        let mut second = first.clone();
        assert_eq!(changed_area(&first, &second, 40, 20).expect("the size is right"), None);
        second[4 * (3 * 40 + 17)] ^= 1;
        let expected = Rect {
            x: 16,
            y: 0,
            width: 16,
            height: 16,
        };
        assert_eq!(
            changed_area(&first, &second, 40, 20).expect("the size is right"),
            Some(expected)
        );
    }
}
