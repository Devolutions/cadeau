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
    /// A copy of an image with an odd size, with one more column or row.
    padded: Vec<u8>,
}

const BYTES_PER_PIXEL: usize = 4;

impl ConvertedImage {
    /// Converts an image, whose planes stay valid until the next one. The error is a [`codec_error`].
    ///
    /// The conversion to 4:2:0 gives pale colors to the last column or row of an odd size, as in libxpp. So the image first gets a
    /// copy of it.
    pub(super) fn convert(
        &mut self,
        bgra: Plane<'_>,
        size: Size,
        format: ImageFormat,
    ) -> Result<[PlaneData<'_>; 3], c_int> {
        let is_odd = size.width % 2 != 0 || size.height % 2 != 0;
        let (bgra, size) = if format == ImageFormat::I420 && is_odd {
            let size = pad(bgra, size, &mut self.padded)?;
            let stride = size.width * BYTES_PER_PIXEL;
            let data = self.padded.as_slice();
            (Plane { data, stride }, size)
        } else {
            (bgra, size)
        };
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
        Ok([(y, size.width), (u, chroma.width), (v, chroma.width)])
    }
}

/// Copies an image that is not empty, and repeats the last column and row to get an even size. Returns this size.
fn pad(bgra: Plane<'_>, size: Size, padded: &mut Vec<u8>) -> Result<Size, c_int> {
    let even = Size {
        width: size.width.next_multiple_of(2),
        height: size.height.next_multiple_of(2),
    };
    let stride = even.width * BYTES_PER_PIXEL;
    let len = stride.checked_mul(even.height).ok_or(codec_error::MEM_ERROR)?;
    padded.clear();
    padded.try_reserve_exact(len).map_err(|_| codec_error::MEM_ERROR)?;
    for row in bgra.data.chunks(bgra.stride).take(size.height) {
        let row = &row[..size.width * BYTES_PER_PIXEL];
        padded.extend_from_slice(row);
        if even.width > size.width {
            padded.extend_from_slice(&row[row.len() - BYTES_PER_PIXEL..]);
        }
    }
    if even.height > size.height {
        padded.extend_from_within(padded.len() - stride..);
    }
    Ok(even)
}
