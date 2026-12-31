//! The lossless format, VP8L.

mod bit_reader;
mod color_cache;
mod decoder;
mod encoder;
mod huffman;
mod inverse;
mod predict;

pub(crate) use decoder::{decode_alpha, decode_picture};
pub(crate) use encoder::{encode_alpha, encode_picture, Effort};

use crate::error::{DecodeError, Result};
use bit_reader::BitReader;

/// First byte of the data.
const SIGNATURE: u32 = 0x2f;
const HEADER_LEN: usize = 5;

/// Number of values of a color component.
const LITERALS: usize = 256;
/// Number of prefixes of lengths. They follow the literals in the alphabet of the green component.
const LENGTH_PREFIXES: usize = 24;
const DISTANCE_PREFIXES: usize = 40;

/// Largest logarithm of the number of colors in the cache.
const MAX_CACHE_BITS: u32 = 11;

/// Longest code of a symbol.
const MAX_CODE_LEN: usize = 15;

/// The order in which the lengths of the codes of the code lengths are stored.
const CODE_LENGTH_ORDER: [usize; 19] = [17, 18, 0, 1, 2, 3, 4, 5, 16, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];

/// Number of tiles of `1 << bits` pixels that cover `size` pixels.
fn tiles(size: usize, bits: u32) -> usize {
    (size + (1 << bits) - 1) >> bits
}

/// Reads the header. Returns the width, the height, and whether the picture can have transparent pixels.
fn read_header(reader: &mut BitReader<'_>) -> Result<(u32, u32, bool)> {
    if reader.read(8) != SIGNATURE {
        return Err(DecodeError::Corrupt("invalid VP8L signature"));
    }
    let (width, height) = (reader.read(14) + 1, reader.read(14) + 1);
    let has_alpha = reader.read(1) == 1;
    if reader.read(3) != 0 {
        return Err(DecodeError::Unsupported("unknown version of VP8L"));
    }
    Ok((width, height, has_alpha))
}

/// Size of a picture.
pub(crate) fn size(data: &[u8]) -> Result<(u32, u32)> {
    if data.len() < HEADER_LEN {
        return Err(DecodeError::Truncated);
    }
    let (width, height, _) = read_header(&mut BitReader::new(data))?;
    Ok((width, height))
}

/// Whether the header of a picture says that it can have transparent pixels.
pub(crate) fn has_alpha(data: &[u8]) -> bool {
    read_header(&mut BitReader::new(data)).is_ok_and(|(_, _, has_alpha)| has_alpha)
}
