//! H.264 pictures of remote desktops.
//!
//! An application that shows the screen of another computer sends areas of it, as H.264 pictures. This crate makes and draws
//! these pictures. How they travel is up to the application: nothing here reads or writes messages.
//!
//! - [`Encoder`] gets images of the screen, and gives H.264 packets with the areas that they change.
//! - [`Joiner`] draws these areas, from the pictures of any decoder.
//! - [`PacketInfo`] says what the decoder of a browser must know before it gets a packet.
//!
//! # Colors
//!
//! Most decoders only support 4:2:0: four pixels share a color, which blurs colored text. With [`Colors::Yuv444`] and
//! [`Colors::Yuv444V2`], two 4:2:0 pictures have all the colors. The main one is a normal picture. The auxiliary one has the
//! colors that the main one leaves out. Both use the same encoder and the same decoder, and the joiner puts them together.
//!
//! # WebAssembly
//!
//! Everything works in a browser, with one thread.

#![forbid(unsafe_code)]

mod blocks;
mod encoder;
mod join;
mod packet_info;
mod picture;
mod size;
mod split;
mod units;
mod views;

pub use encoder::{AuxiliaryPicture, EncodeError, EncodeOptions, Encoder, EncoderConfig, MovedRect, Packet, Source};
pub use join::{JoinError, Joiner, MainChroma, Surface};
pub use packet_info::PacketInfo;
pub use picture::{Picture, PictureFormat, Planes};
pub use xmf_color::{Plane, Rect};
pub use xmf_h264::{ConfigError, EncodeError as CodecError, EntropyCoding, View};

/// Most threads that work on an image. Each one takes memory, also if it has nothing to do.
const MAX_THREADS: u32 = 64;

/// The colors of the pictures. The encoder and the joiner must have the same.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Colors {
    /// One picture, in which 2x2 pixels share a color.
    #[default]
    Yuv420,
    /// Two pictures with all the colors. The auxiliary one has the colors of the odd rows in blocks of 8 rows.
    Yuv444,
    /// Two pictures with all the colors. The auxiliary one has the colors of the odd columns side by side. It needs fewer bits,
    /// since text and things that move stay in one piece.
    Yuv444V2,
}

impl Colors {
    fn layout(self) -> Option<xmf_color::Avc444Layout> {
        match self {
            Self::Yuv420 => None,
            Self::Yuv444 => Some(xmf_color::Avc444Layout::V1),
            Self::Yuv444V2 => Some(xmf_color::Avc444Layout::V2),
        }
    }
}
