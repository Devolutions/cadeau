//! The H.264 graphics of the Remote Desktop Protocol (RDP).
//!
//! The graphics channel of RDP (MS-RDPEGFX) sends the changes of a surface as H.264 pictures, in one of three formats:
//! see [`Codec`]. This crate has what is around the pictures:
//!
//! - [`Message`] reads and writes the format: the regions that changed, and one or two H.264 pictures.
//! - [`Client`] decodes the messages of a surface, and draws the regions in a BGRA image.
//!
//! The messages are the bitmap data of `RDPGFX_WIRE_TO_SURFACE_PDU_1`. The rest of the channel is not here.
//!
//! # 4:4:4
//!
//! H.264 decoders usually only have 4:2:0: a sample of U and V for 2x2 pixels. This makes colored text blurred. So AVC444
//! sends the other samples of U and V as a second 4:2:0 picture, the *auxiliary view*. It can come together with the first
//! one, the *main view*, or later. Both go through the same decoder, one after the other.

#![forbid(unsafe_code)]

mod client;
mod message;
mod views;

pub use client::{Client, ClientConfig, ClientError, MainChroma, Surface};
pub use message::{Codec, Message, ParseError, Region, Regions, View, WriteError};
pub use xmf_color::Rect;
