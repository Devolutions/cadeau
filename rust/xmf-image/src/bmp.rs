use std::io::{Read, Seek, SeekFrom};

use crate::image::{allocate, decoded_len, packed_row_len};
use crate::{DecodeOptions, Image, ImageError, ImageFormat, ImageView};

const SIGNATURE: &[u8; 2] = b"BM";
const FILE_HEADER_LEN: u32 = 14;
const INFO_HEADER_LEN: u32 = 40;
/// Size of both headers.
const HEADERS_LEN: usize = 54;
const BITS_PER_PIXEL: u16 = 32;
/// Uncompressed pixels, `BI_RGB` in the Windows headers.
const COMPRESSION_NONE: u32 = 0;

// Offsets of the fields from the start of the file, named after the Windows headers.
const BF_OFF_BITS: usize = 10;
const BI_SIZE: usize = 14;
const BI_WIDTH: usize = 18;
const BI_HEIGHT: usize = 22;
const BI_BIT_COUNT: usize = 28;
const BI_COMPRESSION: usize = 30;
const BI_SIZE_IMAGE: usize = 34;

fn malformed(reason: &'static str) -> ImageError {
    ImageError::malformed(ImageFormat::Bmp, reason)
}

fn unsupported(feature: &'static str) -> ImageError {
    ImageError::Unsupported {
        format: ImageFormat::Bmp,
        feature,
    }
}

fn u32_at(headers: &[u8; HEADERS_LEN], offset: usize) -> u32 {
    u32::from_le_bytes([
        headers[offset],
        headers[offset + 1],
        headers[offset + 2],
        headers[offset + 3],
    ])
}

fn i32_at(headers: &[u8; HEADERS_LEN], offset: usize) -> i32 {
    i32::from_le_bytes(u32_at(headers, offset).to_le_bytes())
}

pub(crate) fn decode(mut reader: impl Read + Seek, options: &DecodeOptions) -> Result<Image, ImageError> {
    let read_error = |error| ImageError::from_read(ImageFormat::Bmp, error);

    let file_len = reader.seek(SeekFrom::End(0))?;
    reader.rewind()?;

    let mut headers = [0; HEADERS_LEN];
    reader.read_exact(&mut headers).map_err(read_error)?;

    if !headers.starts_with(SIGNATURE) {
        return Err(malformed("missing signature"));
    }

    let info_header_len = u32_at(&headers, BI_SIZE);
    if info_header_len < INFO_HEADER_LEN {
        return Err(unsupported("OS/2 header"));
    }

    if u32_at(&headers, BI_COMPRESSION) != COMPRESSION_NONE {
        return Err(unsupported("compression or color masks"));
    }

    if u16::from_le_bytes([headers[BI_BIT_COUNT], headers[BI_BIT_COUNT + 1]]) != BITS_PER_PIXEL {
        return Err(unsupported("not 32 bits per pixel"));
    }

    let width = u32::try_from(i32_at(&headers, BI_WIDTH)).map_err(|_| malformed("negative width"))?;

    // A negative height means that the rows go from top to bottom.
    let signed_height = i32_at(&headers, BI_HEIGHT);
    if signed_height > 0 {
        return Err(unsupported("rows stored from bottom to top"));
    }
    let height = signed_height.unsigned_abs();

    let row_len = packed_row_len(width, height)?;

    // Rows are not supposed to be padded at 32 bits per pixel, but the native implementation pads them when it saves
    // an image whose step is larger than a row. The image size, which may be zero otherwise, is the only sign of it.
    let step = match u32_at(&headers, BI_SIZE_IMAGE) {
        0 => row_len,
        image_size => image_size / height,
    };
    if step < row_len {
        return Err(malformed("image size too small for the dimensions"));
    }

    let len = decoded_len(height, step, options)?;

    let pixels_offset = u32_at(&headers, BF_OFF_BITS);
    if u64::from(pixels_offset) < u64::from(FILE_HEADER_LEN) + u64::from(info_header_len) {
        return Err(malformed("pixels overlap the headers"));
    }

    // Checked before allocating, so that a small file cannot ask for a large buffer.
    let available = file_len.saturating_sub(u64::from(pixels_offset));
    if available < len as u64 {
        return Err(malformed("truncated pixels"));
    }

    let mut data = allocate(len)?;
    data.resize(len, 0);
    reader.seek(SeekFrom::Start(u64::from(pixels_offset)))?;
    reader.read_exact(&mut data).map_err(read_error)?;

    Ok(Image::from_parts(data, width, height, step))
}

/// Writes the rows without padding, as expected at 32 bits per pixel.
pub(crate) fn encode(view: &ImageView<'_>) -> Result<Vec<u8>, ImageError> {
    let too_large = || unsupported("larger than 4 GiB");

    let pixels_len = view.packed_len();
    let file_len = pixels_len.checked_add(HEADERS_LEN).ok_or_else(too_large)?;
    let bf_size = u32::try_from(file_len).map_err(|_| too_large())?;
    let bi_size_image = u32::try_from(pixels_len).map_err(|_| too_large())?;
    let bi_width = i32::try_from(view.width()).map_err(|_| too_large())?;
    let bi_height = i32::try_from(view.height()).map_err(|_| too_large())?;

    let mut encoded = allocate(file_len)?;

    encoded.extend_from_slice(SIGNATURE);
    encoded.extend_from_slice(&bf_size.to_le_bytes());
    encoded.extend_from_slice(&[0; 4]); // Reserved.
    encoded.extend_from_slice(&(FILE_HEADER_LEN + INFO_HEADER_LEN).to_le_bytes());

    encoded.extend_from_slice(&INFO_HEADER_LEN.to_le_bytes());
    encoded.extend_from_slice(&bi_width.to_le_bytes());
    encoded.extend_from_slice(&(-bi_height).to_le_bytes()); // Negative for rows going from top to bottom.
    encoded.extend_from_slice(&1u16.to_le_bytes()); // Planes.
    encoded.extend_from_slice(&BITS_PER_PIXEL.to_le_bytes());
    encoded.extend_from_slice(&COMPRESSION_NONE.to_le_bytes());
    encoded.extend_from_slice(&bi_size_image.to_le_bytes());
    encoded.extend_from_slice(&[0; 16]); // Resolution and palette size.

    for row in view.rows() {
        encoded.extend_from_slice(row);
    }

    Ok(encoded)
}
