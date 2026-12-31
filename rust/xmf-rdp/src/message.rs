//! Reads and writes the messages, without decoding the pictures.

use core::fmt;

use xmf_color::Rect;

/// Size of the number of regions at the start of a view.
const COUNT_LEN: usize = 4;
/// Size of the rectangle of a region: four edges with 16 bits.
const RECT_LEN: usize = 8;
/// Size of the quantizer and the quality of a region.
const QUALITY_LEN: usize = 2;

const QUANTIZER_BITS: u8 = 0x3F;
const PROGRESSIVE_BIT: u8 = 0x80;
const MAX_QUALITY: u8 = 100;

/// Size of the field before the views of AVC444. It has the size of the first view, and in its two highest bits which
/// views there are.
const VIEWS_LEN: usize = 4;
const VIEW_SIZE_BITS: u32 = 30;
const VIEW_SIZE_MASK: u32 = (1 << VIEW_SIZE_BITS) - 1;
const BOTH_VIEWS: u32 = 0;
const MAIN_VIEW: u32 = 1;
const AUXILIARY_VIEW: u32 = 2;

/// The formats with H.264 pictures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Codec {
    /// One 4:2:0 picture: `RFX_AVC420_BITMAP_STREAM`.
    Avc420,
    /// 4:4:4 as two 4:2:0 pictures, in the first layout: `RFX_AVC444_BITMAP_STREAM`.
    Avc444,
    /// 4:4:4 as two 4:2:0 pictures, in the second layout, which compresses better: `RFX_AVC444V2_BITMAP_STREAM`.
    Avc444V2,
}

impl Codec {
    /// Returns the codec with this number in `RDPGFX_WIRE_TO_SURFACE_PDU_1`, or `None` for those without H.264.
    pub fn from_id(id: u16) -> Option<Self> {
        match id {
            0x000B => Some(Self::Avc420),
            0x000E => Some(Self::Avc444),
            0x000F => Some(Self::Avc444V2),
            _ => None,
        }
    }

    /// The number of the codec in `RDPGFX_WIRE_TO_SURFACE_PDU_1`.
    pub fn id(self) -> u16 {
        match self {
            Self::Avc420 => 0x000B,
            Self::Avc444 => 0x000E,
            Self::Avc444V2 => 0x000F,
        }
    }
}

/// A part of the surface that a picture changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Region {
    /// Position in the surface.
    pub rect: Rect,
    /// H.264 quantizer of the region, from 0 to 63. Servers do not always tell it.
    pub quantizer: u8,
    /// Whether a better picture of the region follows.
    pub is_progressive: bool,
    /// Quality of the region, from 0 to 100. Servers do not always tell it.
    pub quality: u8,
}

/// The regions of a [`View`].
#[derive(Clone)]
pub struct Regions<'a> {
    rects: core::slice::ChunksExact<'a, u8>,
    qualities: core::slice::ChunksExact<'a, u8>,
}

impl Iterator for Regions<'_> {
    type Item = Region;

    fn next(&mut self) -> Option<Region> {
        let (rect, quality) = (self.rects.next()?, self.qualities.next()?);
        let edge = |i: usize| usize::from(u16::from_le_bytes([rect[2 * i], rect[2 * i + 1]]));
        let [left, top, right, bottom] = [edge(0), edge(1), edge(2), edge(3)];
        Some(Region {
            rect: Rect {
                x: left,
                y: top,
                width: right.saturating_sub(left),
                height: bottom.saturating_sub(top),
            },
            quantizer: quality[0] & QUANTIZER_BITS,
            is_progressive: quality[0] & PROGRESSIVE_BIT != 0,
            quality: quality[1],
        })
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.rects.size_hint()
    }
}

impl ExactSizeIterator for Regions<'_> {}

impl fmt::Debug for Regions<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.clone()).finish()
    }
}

/// A picture and the regions that it changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct View<'a> {
    rects: &'a [u8],
    qualities: &'a [u8],
    stream: &'a [u8],
}

impl<'a> View<'a> {
    /// The regions, which can overlap.
    pub fn regions(&self) -> Regions<'a> {
        Regions {
            rects: self.rects.chunks_exact(RECT_LEN),
            qualities: self.qualities.chunks_exact(QUALITY_LEN),
        }
    }

    /// The H.264 picture, with start codes. It can be empty: there is then no picture.
    pub fn stream(&self) -> &'a [u8] {
        self.stream
    }

    fn parse(data: &'a [u8]) -> Result<Self, ParseError> {
        let (count, rest) = split_u32(data)?;
        let count = usize::try_from(count).map_err(|_| ParseError::Truncated)?;
        let split = |data: &'a [u8], len: usize| {
            let len = count.checked_mul(len).filter(|&len| len <= data.len());
            len.map(|len| data.split_at(len)).ok_or(ParseError::Truncated)
        };
        let (rects, rest) = split(rest, RECT_LEN)?;
        let (qualities, stream) = split(rest, QUALITY_LEN)?;
        let is_inverted = |rect: &[u8]| {
            let edge = |i: usize| u16::from_le_bytes([rect[2 * i], rect[2 * i + 1]]);
            edge(0) > edge(2) || edge(1) > edge(3)
        };
        if rects.chunks_exact(RECT_LEN).any(is_inverted) {
            return Err(ParseError::InvertedRegion);
        }
        Ok(Self {
            rects,
            qualities,
            stream,
        })
    }

    /// Appends a view to `output`.
    ///
    /// # Errors
    ///
    /// Fails without writing anything if a region cannot be written.
    fn write(regions: &[Region], stream: &[u8], output: &mut Vec<u8>) -> Result<(), WriteError> {
        let count = u32::try_from(regions.len()).map_err(|_| WriteError::TooLong)?;
        let is_valid = |region: &Region| {
            let rect = region.rect;
            let fits = |start: usize, len: usize| start.checked_add(len).is_some_and(|end| u16::try_from(end).is_ok());
            fits(rect.x, rect.width)
                && fits(rect.y, rect.height)
                && region.quantizer <= QUANTIZER_BITS
                && region.quality <= MAX_QUALITY
        };
        if let Some(&region) = regions.iter().find(|region| !is_valid(region)) {
            return Err(WriteError::InvalidRegion { region });
        }
        output.reserve(COUNT_LEN + regions.len() * (RECT_LEN + QUALITY_LEN) + stream.len());
        output.extend(count.to_le_bytes());
        for Region { rect, .. } in regions {
            for edge in [rect.x, rect.y, rect.x + rect.width, rect.y + rect.height] {
                let edge = u16::try_from(edge).expect("the regions were checked");
                output.extend(edge.to_le_bytes());
            }
        }
        for region in regions {
            let progressive = if region.is_progressive { PROGRESSIVE_BIT } else { 0 };
            output.extend([region.quantizer | progressive, region.quality]);
        }
        output.extend(stream);
        Ok(())
    }
}

/// The content of a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Message<'a> {
    /// The main view. It is the only one of [`Codec::Avc420`]. In the other formats, the auxiliary view of the regions can
    /// follow later.
    Main(View<'a>),
    /// The auxiliary view. The main one was in an earlier message.
    Auxiliary(View<'a>),
    /// Both views, which are decoded in this order. They can have different regions.
    Both {
        /// The main view.
        main: View<'a>,
        /// The auxiliary view.
        auxiliary: View<'a>,
    },
}

impl<'a> Message<'a> {
    /// Reads the bitmap data of `RDPGFX_WIRE_TO_SURFACE_PDU_1`.
    ///
    /// # Errors
    ///
    /// Fails if the message is truncated or has impossible values. The H.264 pictures are not checked.
    pub fn parse(codec: Codec, data: &'a [u8]) -> Result<Self, ParseError> {
        if codec == Codec::Avc420 {
            return View::parse(data).map(Self::Main);
        }
        let (field, rest) = split_u32(data)?;
        let len = usize::try_from(field & VIEW_SIZE_MASK).map_err(|_| ParseError::Truncated)?;
        if len > rest.len() {
            return Err(ParseError::Truncated);
        }
        let (first, second) = rest.split_at(len);
        // The size must be 0 without a main view, but servers of Microsoft write the one of the auxiliary view.
        let only = if len == 0 { rest } else { first };
        match field >> VIEW_SIZE_BITS {
            BOTH_VIEWS => Ok(Self::Both {
                main: View::parse(first)?,
                auxiliary: View::parse(second)?,
            }),
            MAIN_VIEW => View::parse(only).map(Self::Main),
            AUXILIARY_VIEW => View::parse(only).map(Self::Auxiliary),
            _ => Err(ParseError::InvalidViews),
        }
    }

    /// Appends the message with only a main view to `output`. `stream` is an H.264 picture with start codes.
    ///
    /// # Errors
    ///
    /// Fails without writing anything if a region cannot be written, or if the message is too long.
    pub fn write_main(codec: Codec, regions: &[Region], stream: &[u8], output: &mut Vec<u8>) -> Result<(), WriteError> {
        if codec == Codec::Avc420 {
            return View::write(regions, stream, output);
        }
        write_views(
            output,
            MAIN_VIEW,
            |output| View::write(regions, stream, output),
            |_| Ok(()),
        )
    }

    /// Appends the message with only an auxiliary view to `output`, for the formats with 4:4:4.
    ///
    /// # Errors
    ///
    /// Fails without writing anything if a region cannot be written, or if the format has no auxiliary view.
    pub fn write_auxiliary(
        codec: Codec,
        regions: &[Region],
        stream: &[u8],
        output: &mut Vec<u8>,
    ) -> Result<(), WriteError> {
        if codec == Codec::Avc420 {
            return Err(WriteError::NoAuxiliaryView);
        }
        write_views(
            output,
            AUXILIARY_VIEW,
            |_| Ok(()),
            |output| View::write(regions, stream, output),
        )
    }

    /// Appends the message with both views to `output`, for the formats with 4:4:4. Each one is its regions and its
    /// H.264 picture.
    ///
    /// # Errors
    ///
    /// Fails without writing anything if a region cannot be written, if the message is too long, or if the format has no
    /// auxiliary view.
    pub fn write_both(
        codec: Codec,
        main: (&[Region], &[u8]),
        auxiliary: (&[Region], &[u8]),
        output: &mut Vec<u8>,
    ) -> Result<(), WriteError> {
        if codec == Codec::Avc420 {
            return Err(WriteError::NoAuxiliaryView);
        }
        write_views(
            output,
            BOTH_VIEWS,
            |output| View::write(main.0, main.1, output),
            |output| View::write(auxiliary.0, auxiliary.1, output),
        )
    }
}

/// Appends the views and the field before them, or nothing after an error.
fn write_views(
    output: &mut Vec<u8>,
    views: u32,
    main: impl FnOnce(&mut Vec<u8>) -> Result<(), WriteError>,
    auxiliary: impl FnOnce(&mut Vec<u8>) -> Result<(), WriteError>,
) -> Result<(), WriteError> {
    let start = output.len();
    output.extend([0; VIEWS_LEN]);
    let written = main(output).and_then(|()| {
        let len = output.len() - start - VIEWS_LEN;
        let len = u32::try_from(len).ok().filter(|&len| len <= VIEW_SIZE_MASK);
        auxiliary(output)?;
        len.ok_or(WriteError::TooLong)
    });
    match written {
        Ok(len) => {
            output[start..start + VIEWS_LEN].copy_from_slice(&(views << VIEW_SIZE_BITS | len).to_le_bytes());
            Ok(())
        }
        Err(error) => {
            output.truncate(start);
            Err(error)
        }
    }
}

fn split_u32(data: &[u8]) -> Result<(u32, &[u8]), ParseError> {
    let Some((&[a, b, c, d], rest)) = data.get(..4).map(|start| {
        let start: &[u8; 4] = start.try_into().expect("the slice has 4 bytes");
        (start, &data[4..])
    }) else {
        return Err(ParseError::Truncated);
    };
    Ok((u32::from_le_bytes([a, b, c, d]), rest))
}

/// Why a message cannot be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ParseError {
    /// The message ends before its regions or its views.
    Truncated,
    /// The right or the bottom edge of a region is before the other one.
    InvertedRegion,
    /// The field that tells which views there are has the only value without a meaning.
    InvalidViews,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Truncated => "the message is truncated",
            Self::InvertedRegion => "a region has inverted edges",
            Self::InvalidViews => "the message does not tell which views it has",
        })
    }
}

impl std::error::Error for ParseError {}

/// Why a message cannot be written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum WriteError {
    /// An edge of the region is above 65,535, its quantizer above 63, or its quality above 100.
    InvalidRegion {
        /// The region that was given.
        region: Region,
    },
    /// The format does not have enough bits for the size of the message.
    TooLong,
    /// [`Codec::Avc420`] has no auxiliary view.
    NoAuxiliaryView,
}

impl fmt::Display for WriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRegion { region } => write!(f, "{region:?} cannot be written"),
            Self::TooLong => f.write_str("the message is too long"),
            Self::NoAuxiliaryView => f.write_str("AVC420 has no auxiliary view"),
        }
    }
}

impl std::error::Error for WriteError {}
