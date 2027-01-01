//! Any MP4 or QuickTime file, with all its tracks.
//!
//! [`Muxer`](crate::Muxer) and [`Recording`](crate::Recording) are for the recordings of XMF, whose frames they convert to what
//! encoders and decoders have. This module does not convert the packets. It works with any codec, also those that this crate
//! does not know.
//!
//! - [`Reader`] gives the [tracks](Track) of a file and their [packets](Packet).
//! - [`Movie`] copies them, with everything that the file tells about them. It can also cut, join and split files.
//! - [`MovieBuilder`] makes a movie from packets that come from an application, or from another type of file.
//! - [`copy_file`], [`cut_file`], [`join_files`] and [`split_file`] do this from paths to others.

mod assemble;
mod chapters;
mod codec;
mod description;
mod edit;
mod encode;
mod encryption;
mod entry;
mod files;
mod fragments;
mod manifest;
mod media_type;
mod metadata;
mod movie;
mod order;
mod parse;
mod protection;
mod reader;
mod role;
mod segments;
mod timeline;
mod track;

pub use assemble::{
    BuildError, Cue, CueDecoder, FormatError, MediaSettings, MovieBuilder, NewPacket, NewTrack, TrackFormat,
    VideoSettings,
};
pub use chapters::Chapter;
pub use codec::{CodecName, PcmFormat};
pub use description::Description;
pub use edit::{CutStart, Mismatch, Part, SplitLimits};
pub use entry::{AudioSettings, CleanAperture, ContentLight, MasteringDisplay, Ratio, SampleEntry, StereoLayout};
pub use files::{
    copy_file, copy_file_changed, cut_file, join_files, segment_file, split_file, CopyOptions, FileError, JoinError,
};
pub use metadata::{Cover, CoverFormat};
pub use movie::{Layout, Movie, WriteError};
pub use parse::MovieInfo;
pub use protection::{BlockCipher, Encryption, KeyId, Protection, Scheme};
pub use reader::{Packet, Reader};
pub use role::TrackRole;
pub use segments::SegmentOptions;
pub use track::{language_code, Display, Edit, MediaKind, Track};
