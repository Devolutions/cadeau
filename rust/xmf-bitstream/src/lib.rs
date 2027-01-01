//! What a container must know about the packets that it stores: the size of the pictures, where decoding can start, how long a
//! sound lasts, and the record that a file has for the decoder.
//!
//! MP4 and Matroska have nearly the same records. This crate only reads the headers of the packets, and decodes nothing. It
//! has no dependency and no `unsafe` code. It accepts any bytes: what is damaged gives `None`.
//!
//! Each codec has its module, and a program only contains those that it uses.

#![forbid(unsafe_code)]

pub mod aac;
pub mod ac3;
pub mod alac;
pub mod av1;
mod bits;
pub mod dts;
pub mod flac;
pub mod mlp;
pub mod mpeg_audio;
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

/// How much sound a packet has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Sound {
    /// Samples per second, never 0.
    pub sample_rate: u32,
    /// Number of samples, for each channel.
    pub samples: u32,
}

impl Sound {
    /// Returns the duration in nanoseconds, rounded down.
    #[must_use]
    pub fn duration_ns(&self) -> u64 {
        u64::from(self.samples) * 1_000_000_000 / u64::from(self.sample_rate.max(1))
    }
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
