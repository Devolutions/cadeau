//! Any MP4 or QuickTime file, with all its tracks.
//!
//! [`Muxer`](crate::Muxer) and [`Recording`](crate::Recording) are for the recordings of XMF, whose frames they convert to what
//! encoders and decoders have. This module does not convert the packets. It works with any codec, also those that this crate
//! does not know.
//!
//! - [`Reader`] gives the [tracks](Track) of a file and their [packets](Packet).

mod codec;
mod entry;
mod movie;
mod reader;
mod track;

pub use codec::{CodecName, PcmFormat};
pub use entry::{AudioSettings, CleanAperture, ContentLight, MasteringDisplay, Ratio, SampleEntry};
pub use movie::MovieInfo;
pub use reader::{Packet, Reader};
pub use track::{Display, Edit, MediaKind, Track};
