use core::ffi::c_int;

use xmf_color::{bgra_to_yuv420, bgra_to_yuv444, Plane, PlaneMut, Size, Yuv420Mut, Yuv444Mut};

use crate::vpx::codec_error;
use crate::vpx::encoder::ImageFormat;
use crate::vpx::image::PlaneData;

/// Memory for an image in the format of an encoder, made from BGRA.
#[derive(Debug, Default)]
pub(super) struct ConvertedImage {
    /// Y, U and V, without bytes between the rows or the planes.
    samples: Vec<u8>,
    /// A copy of an image with an odd size, with one more column or row, or whose hidden colors were replaced.
    copy: Vec<u8>,
    /// The transparency, then U and V, which have the same samples.
    alpha: Vec<u8>,
}

/// An image to convert.
#[derive(Clone, Copy)]
pub(super) struct BgraImage<'a> {
    pub(super) pixels: Plane<'a>,
    pub(super) size: Size,
    /// Whether to replace the colors that are fully transparent.
    pub(super) is_flat: bool,
}

/// The planes of the colors, and those of the transparency.
type ConvertedPlanes<'a> = ([PlaneData<'a>; 3], Option<[PlaneData<'a>; 3]>);

const BYTES_PER_PIXEL: usize = 4;

impl ConvertedImage {
    /// Converts an image, whose planes stay valid until the next one. The error is a [`codec_error`].
    ///
    /// If `has_alpha` is set, this also gives the transparency in 4:2:0, as the luma of an image without colors.
    ///
    /// The conversion to 4:2:0 gives pale colors to the last column or row of an odd size, as in libxpp. So the image first gets a
    /// copy of it.
    pub(super) fn convert(
        &mut self,
        image: BgraImage<'_>,
        format: ImageFormat,
        has_alpha: bool,
    ) -> Result<ConvertedPlanes<'_>, c_int> {
        let BgraImage {
            pixels: mut bgra,
            mut size,
            is_flat,
        } = image;
        let alpha_strides = has_alpha
            .then(|| extract_alpha(bgra, size, &mut self.alpha))
            .transpose()?;
        let is_odd = format == ImageFormat::I420 && (size.width % 2 != 0 || size.height % 2 != 0);
        if is_odd || is_flat {
            if is_odd {
                size = pad(bgra, size, &mut self.copy)?;
            } else {
                copy(bgra, size, size, &mut self.copy)?;
            }
            if is_flat {
                flatten(&mut self.copy, size.width * BYTES_PER_PIXEL);
            }
            bgra = Plane {
                data: &self.copy,
                stride: size.width * BYTES_PER_PIXEL,
            };
        }
        let chroma = match format {
            ImageFormat::I420 => Size {
                width: size.width.div_ceil(2),
                height: size.height.div_ceil(2),
            },
            ImageFormat::I444 => size,
        };
        let area = |size: Size| size.width.checked_mul(size.height);
        let lens = area(size).zip(area(chroma));
        let total = lens.and_then(|(luma, chroma)| chroma.checked_mul(2)?.checked_add(luma));
        let ((luma_len, chroma_len), total) = lens.zip(total).ok_or(codec_error::MEM_ERROR)?;
        if self.samples.len() != total {
            self.samples.clear();
            self.samples
                .try_reserve_exact(total)
                .map_err(|_| codec_error::MEM_ERROR)?;
            self.samples.resize(total, 0);
        }

        let (y, rest) = self.samples.split_at_mut(luma_len);
        let (u, v) = rest.split_at_mut(chroma_len);
        let [y, u, v] =
            [(y, size.width), (u, chroma.width), (v, chroma.width)].map(|(data, stride)| PlaneMut { data, stride });
        match format {
            ImageFormat::I420 => bgra_to_yuv420(bgra, &mut Yuv420Mut { y, u, v }, size),
            ImageFormat::I444 => bgra_to_yuv444(bgra, &mut Yuv444Mut { y, u, v }, size),
        }
        .map_err(|_| codec_error::INVALID_PARAM)?;

        let (y, rest) = self.samples.split_at(luma_len);
        let (u, v) = rest.split_at(chroma_len);
        let alpha = alpha_strides.map(|(stride, chroma_stride)| {
            let (alpha, chroma) = self.alpha.split_at(stride * image.size.height);
            [(alpha, stride), (chroma, chroma_stride), (chroma, chroma_stride)]
        });
        Ok(([(y, size.width), (u, chroma.width), (v, chroma.width)], alpha))
    }
}

/// Copies the transparency of an image, which is not empty, and adds samples for U and V. Returns the strides of both.
fn extract_alpha(bgra: Plane<'_>, size: Size, alpha: &mut Vec<u8>) -> Result<(usize, usize), c_int> {
    /// Chroma without color.
    const GREY: u8 = 128;

    let chroma_width = size.width.div_ceil(2);
    let chroma_len = chroma_width * size.height.div_ceil(2);
    let len = size
        .width
        .checked_mul(size.height)
        .and_then(|len| len.checked_add(chroma_len));
    let len = len.ok_or(codec_error::MEM_ERROR)?;
    if alpha.len() != len {
        alpha.clear();
        alpha.try_reserve_exact(len).map_err(|_| codec_error::MEM_ERROR)?;
        alpha.resize(len, GREY);
    }
    let rows = bgra.data.chunks(bgra.stride).take(size.height);
    for (row, alpha) in rows.zip(alpha.chunks_exact_mut(size.width)) {
        for (pixel, alpha) in row.chunks_exact(BYTES_PER_PIXEL).zip(alpha) {
            *alpha = pixel[3];
        }
    }
    Ok((size.width, chroma_width))
}

/// Makes the blocks that are fully transparent black.
///
/// The hidden pixels of the other blocks keep their colors. Otherwise, the edges of what is visible would be larger to encode, and get
/// a dark border.
fn flatten(bgra: &mut [u8], stride: usize) {
    /// Width and height of a block, in pixels.
    const BLOCK: usize = 8;

    for rows in bgra.chunks_mut(stride * BLOCK) {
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

/// Copies an image that is not empty, and repeats the last column and row to get an even size. Returns this size.
fn pad(bgra: Plane<'_>, size: Size, padded: &mut Vec<u8>) -> Result<Size, c_int> {
    let even = Size {
        width: size.width.next_multiple_of(2),
        height: size.height.next_multiple_of(2),
    };
    copy(bgra, size, even, padded)?;
    Ok(even)
}

/// Copies an image that is not empty. `new_size` can have one more column or row, which then repeats the last one.
fn copy(bgra: Plane<'_>, size: Size, new_size: Size, padded: &mut Vec<u8>) -> Result<(), c_int> {
    let stride = new_size.width * BYTES_PER_PIXEL;
    let len = stride.checked_mul(new_size.height).ok_or(codec_error::MEM_ERROR)?;
    padded.clear();
    padded.try_reserve_exact(len).map_err(|_| codec_error::MEM_ERROR)?;
    for row in bgra.data.chunks(bgra.stride).take(size.height) {
        let row = &row[..size.width * BYTES_PER_PIXEL];
        padded.extend_from_slice(row);
        if new_size.width > size.width {
            padded.extend_from_slice(&row[row.len() - BYTES_PER_PIXEL..]);
        }
    }
    if new_size.height > size.height {
        padded.extend_from_within(padded.len() - stride..);
    }
    Ok(())
}
