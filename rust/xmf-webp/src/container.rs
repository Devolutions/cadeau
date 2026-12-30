//! The RIFF container.

use crate::error::{DecodeError, Result};
use crate::lossless;

const CHUNK_HEADER_LEN: usize = 8;
/// Largest size of a chunk, so that its padded size with its header fits in 32 bits.
const MAX_CHUNK_LEN: u32 = u32::MAX - CHUNK_HEADER_LEN as u32 - 1;
/// Size of the parameters of a frame of an animation.
const FRAME_HEADER_LEN: usize = 16;

const ANIMATION_FLAG: u8 = 0x02;
const ALPHA_FLAG: u8 = 0x10;

/// How the pixels are compressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compression {
    /// VP8.
    Lossy,
    /// VP8L.
    Lossless,
}

/// What is in a file.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Container<'a> {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) has_alpha: bool,
    pub(crate) is_animated: bool,
    /// The picture, or the first frame of an animation.
    pub(crate) picture: Picture<'a>,
}

/// A compressed picture.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Picture<'a> {
    pub(crate) compression: Compression,
    /// Position in the file.
    pub(crate) x: u32,
    pub(crate) y: u32,
    pub(crate) width: u32,
    pub(crate) height: u32,
    /// The VP8 or VP8L data.
    pub(crate) data: &'a [u8],
    /// The transparency of a VP8 picture.
    pub(crate) alpha: Option<&'a [u8]>,
}

impl<'a> Container<'a> {
    pub(crate) fn parse(data: &'a [u8]) -> Result<Self> {
        let is_webp = |start: &[u8]| start.starts_with(b"RIFF") && start[8..].starts_with(b"WEBP");
        let (header, rest) = match data.get(..12) {
            Some(header) if is_webp(header) => (header, &data[12..]),
            Some(_) => return Err(DecodeError::NotWebP),
            None => return Err(DecodeError::Truncated),
        };
        // This size includes `WEBP`.
        let len = read_u32(&header[4..]).wrapping_sub(4) as usize;
        if len > rest.len() {
            return Err(DecodeError::Truncated);
        }
        let mut chunks = Chunks(&rest[..len]);
        let first = chunks.next()?;
        if &first.name != b"VP8X" {
            let picture = Picture::parse(&mut Chunks(&rest[..len]), true)?;
            return Ok(Self {
                width: picture.width,
                height: picture.height,
                has_alpha: picture.compression == Compression::Lossless && lossless::has_alpha(picture.data),
                is_animated: false,
                picture,
            });
        }

        let &[flags, _, _, _, ref size @ ..] = first.data else {
            return Err(DecodeError::Corrupt("invalid extended header"));
        };
        if size.len() != 6 {
            return Err(DecodeError::Corrupt("invalid extended header"));
        }
        let (width, height) = (read_u24(size) + 1, read_u24(&size[3..]) + 1);
        if u64::from(width) * u64::from(height) >= 1 << 32 {
            return Err(DecodeError::Corrupt("invalid size"));
        }
        let is_animated = flags & ANIMATION_FLAG != 0;
        let picture = if is_animated {
            Self::first_frame(chunks)?
        } else {
            Picture::parse(&mut chunks, false)?
        };
        let is_inside = if is_animated {
            // None of these numbers has more than 25 bits.
            picture.x + picture.width <= width && picture.y + picture.height <= height
        } else {
            (picture.width, picture.height) == (width, height)
        };
        if !is_inside {
            return Err(DecodeError::Corrupt("the picture does not have the size of the file"));
        }
        Ok(Self {
            width,
            height,
            has_alpha: flags & ALPHA_FLAG != 0
                || picture.alpha.is_some()
                || (picture.compression == Compression::Lossless && lossless::has_alpha(picture.data)),
            is_animated,
            picture,
        })
    }

    fn first_frame(mut chunks: Chunks<'a>) -> Result<Picture<'a>> {
        let frame = loop {
            let chunk = chunks.next()?;
            if &chunk.name == b"ANMF" {
                break chunk.data;
            }
        };
        if frame.len() < FRAME_HEADER_LEN {
            return Err(DecodeError::Corrupt("invalid frame of an animation"));
        }
        let (header, data) = frame.split_at(FRAME_HEADER_LEN);
        let picture = Picture::parse(&mut Chunks(data), false)?;
        if (picture.width, picture.height) != (read_u24(&header[6..]) + 1, read_u24(&header[9..]) + 1) {
            return Err(DecodeError::Corrupt("the picture does not have the size of the frame"));
        }
        Ok(Picture {
            x: read_u24(header) * 2,
            y: read_u24(&header[3..]) * 2,
            ..picture
        })
    }
}

impl<'a> Picture<'a> {
    /// Finds the picture in the next chunks. If `is_first`, it must be in the first one.
    fn parse(chunks: &mut Chunks<'a>, is_first: bool) -> Result<Self> {
        let mut alpha = None;
        loop {
            let chunk = chunks.next()?;
            let compression = match &chunk.name {
                b"VP8 " => Compression::Lossy,
                b"VP8L" => Compression::Lossless,
                _ if is_first => return Err(DecodeError::Unsupported("unknown first chunk")),
                b"ALPH" => {
                    alpha = Some(chunk.data);
                    continue;
                }
                _ => continue,
            };
            let (width, height) = match compression {
                Compression::Lossy => lossy_size(chunk.data)?,
                Compression::Lossless => lossless::size(chunk.data)?,
            };
            return Ok(Self {
                compression,
                x: 0,
                y: 0,
                width,
                height,
                data: chunk.data,
                alpha: alpha.filter(|_| compression == Compression::Lossy),
            });
        }
    }
}

/// Size of a VP8 picture. The decoder checks the rest of the header.
fn lossy_size(data: &[u8]) -> Result<(u32, u32)> {
    let header = data.get(..10).ok_or(DecodeError::Truncated)?;
    if header[0] & 1 != 0 || header[3..6] != [0x9d, 0x01, 0x2a] {
        return Err(DecodeError::Corrupt("invalid VP8 header"));
    }
    let size = |i: usize| u32::from(u16::from_le_bytes([header[i], header[i + 1]]) & 0x3fff);
    match (size(6), size(8)) {
        (0, _) | (_, 0) => Err(DecodeError::Corrupt("empty picture")),
        size => Ok(size),
    }
}

struct Chunk<'a> {
    name: [u8; 4],
    data: &'a [u8],
}

/// Chunks that follow each other.
struct Chunks<'a>(&'a [u8]);

impl<'a> Chunks<'a> {
    fn next(&mut self) -> Result<Chunk<'a>> {
        let &[a, b, c, d, ref rest @ ..] = self.0 else {
            return Err(DecodeError::Truncated);
        };
        if rest.len() < 4 {
            return Err(DecodeError::Truncated);
        }
        let (len, rest) = (read_u32(rest), &rest[4..]);
        if len > MAX_CHUNK_LEN {
            return Err(DecodeError::Corrupt("invalid size of a chunk"));
        }
        let len = len as usize;
        let data = rest.get(..len).ok_or(DecodeError::Truncated)?;
        // The padding of the last chunk can be missing.
        self.0 = rest.get(len + len % 2..).unwrap_or_default();
        Ok(Chunk {
            name: [a, b, c, d],
            data,
        })
    }
}

fn read_u24(data: &[u8]) -> u32 {
    u32::from_le_bytes([data[0], data[1], data[2], 0])
}

fn read_u32(data: &[u8]) -> u32 {
    u32::from_le_bytes([data[0], data[1], data[2], data[3]])
}
