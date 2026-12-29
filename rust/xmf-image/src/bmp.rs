use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};

use crate::image::{allocate, decoded_len, packed_row_len};
use crate::{DecodeOptions, Image, ImageError, ImageFormat, ImageView, PixelBuffer};

const SIGNATURE: &[u8; 2] = b"BM";
const FILE_HEADER_LEN: u32 = 14;
const INFO_HEADER_LEN: u32 = 40;
/// Size of both headers.
const HEADERS_LEN: usize = 54;
const BITS_PER_PIXEL: u16 = 32;
/// Uncompressed pixels, `BI_RGB` in the Windows headers.
const COMPRESSION_NONE: u32 = 0;

/// Pixels up to this size are allocated without checking first that the file has them.
const UNCHECKED_LEN: usize = 1 << 20;

/// Pixels up to this size are copied to be written with the headers. Also the size of the writes for separate rows.
const WRITE_BLOCK_LEN: usize = 32 * 1024;

// Offsets of the fields from the start of the file, named after the Windows headers.
const BF_SIZE: usize = 2;
const BF_OFF_BITS: usize = 10;
const BI_SIZE: usize = 14;
const BI_WIDTH: usize = 18;
const BI_HEIGHT: usize = 22;
const BI_PLANES: usize = 26;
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

/// Decodes an image, whose first byte is the next one to read.
pub(crate) fn decode<B: PixelBuffer>(
    mut reader: impl Read + Seek,
    options: &DecodeOptions,
) -> Result<Image<B>, ImageError> {
    let read_error = |error| ImageError::from_read(ImageFormat::Bmp, error);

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
    if len > UNCHECKED_LEN {
        let available = reader.seek(SeekFrom::End(0))?.saturating_sub(u64::from(pixels_offset));
        if available < len as u64 {
            return Err(malformed("truncated pixels"));
        }
    }
    // A seek discards what was already read from a small file.
    if len > UNCHECKED_LEN || pixels_offset as usize != HEADERS_LEN {
        reader.seek(SeekFrom::Start(u64::from(pixels_offset)))?;
    }

    let mut data = B::allocate(len).ok_or(ImageError::OutOfMemory)?;
    reader.read_exact(data.prefix_mut(len)).map_err(read_error)?;

    Ok(Image::from_parts(data, width, height, step))
}

pub(crate) fn encode(view: &ImageView<'_>) -> Result<Vec<u8>, ImageError> {
    let headers = headers(view)?;
    let mut encoded = allocate(HEADERS_LEN + view.packed_len())?;
    encoded.extend_from_slice(&headers);
    for row in view.rows() {
        encoded.extend_from_slice(row);
    }
    Ok(encoded)
}

/// Writes the headers, then the rows without padding, as expected at 32 bits per pixel.
pub(crate) fn write(view: &ImageView<'_>, headers: &[u8; HEADERS_LEN], output: &mut impl Write) -> io::Result<()> {
    if let Some(pixels) = view.packed_pixels() {
        // A small file takes a single write, as a second one would take longer than the copy.
        if pixels.len() <= WRITE_BLOCK_LEN {
            return output.write_all(&[headers, pixels].concat());
        }
        output.write_all(headers)?;
        return output.write_all(pixels);
    }

    let mut output = BufWriter::with_capacity(WRITE_BLOCK_LEN, output);
    output.write_all(headers)?;
    for row in view.rows() {
        output.write_all(row)?;
    }
    output.flush()
}

/// Returns both headers. Fails if the image is too large for the format.
pub(crate) fn headers(view: &ImageView<'_>) -> Result<[u8; HEADERS_LEN], ImageError> {
    let too_large = || unsupported("larger than 4 GiB");

    let pixels_len = view.packed_len();
    let file_len = pixels_len.checked_add(HEADERS_LEN).ok_or_else(too_large)?;
    let bf_size = u32::try_from(file_len).map_err(|_| too_large())?;
    let bi_size_image = u32::try_from(pixels_len).map_err(|_| too_large())?;
    let bi_width = i32::try_from(view.width()).map_err(|_| too_large())?;
    let bi_height = i32::try_from(view.height()).map_err(|_| too_large())?;

    // The other fields are zero: compression, resolution and palette size.
    let mut headers = [0; HEADERS_LEN];
    let mut set = |offset: usize, value: &[u8]| headers[offset..offset + value.len()].copy_from_slice(value);
    set(0, SIGNATURE);
    set(BF_SIZE, &bf_size.to_le_bytes());
    set(BF_OFF_BITS, &(FILE_HEADER_LEN + INFO_HEADER_LEN).to_le_bytes());
    set(BI_SIZE, &INFO_HEADER_LEN.to_le_bytes());
    set(BI_WIDTH, &bi_width.to_le_bytes());
    set(BI_HEIGHT, &(-bi_height).to_le_bytes()); // Negative for rows going from top to bottom.
    set(BI_PLANES, &1u16.to_le_bytes());
    set(BI_BIT_COUNT, &BITS_PER_PIXEL.to_le_bytes());
    set(BI_SIZE_IMAGE, &bi_size_image.to_le_bytes());
    Ok(headers)
}
