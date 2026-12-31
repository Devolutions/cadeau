//! What a container must know about the packets that it stores: the size of the pictures, where decoding can start, and the
//! record that a file has for the decoder.
//!
//! MP4 and Matroska have nearly the same records. This crate only reads the headers of the packets, and decodes nothing. It
//! has no dependency and no `unsafe` code. It accepts any bytes: what is damaged gives `None`.
//!
//! Each codec has its module, and a program only contains those that it uses.

#![forbid(unsafe_code)]

pub mod av1;
mod bits;
pub mod vp8;
pub mod vp9;

/// Width and height of a picture, in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Size {
    /// Horizontal size.
    pub width: u32,
    /// Vertical size.
    pub height: u32,
}

/// Meaning of the samples, with the code points of ITU-T H.273. The value 2 is for what is not known.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Colour {
    /// Colour primaries.
    pub primaries: u8,
    /// Transfer characteristics.
    pub transfer: u8,
    /// Matrix used to derive luma and chroma.
    pub matrix: u8,
    /// Whether luma goes from 0 to 255, rather than from 16 to 235.
    pub is_full_range: bool,
}

/// Code point of what is not known.
const UNSPECIFIED: u8 = 2;
