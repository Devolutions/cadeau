//! Writes and remuxes the WebM files produced by XMF, without any C++ dependency.
//!
//! - [`Muxer`] writes encoded frames to a seekable file, or to a live stream that cannot seek.
//! - [`Recording`] reads an existing file, including one that was cut short, and rewrites it as a seekable file.
//!   [`remux_file`] does the same from one path to another.
//! - [`Reader`] returns the frames of a file, from the start or from any time, even while the file is being written.
//! - [`LiveStream`] lets a player join a live stream after its start.
//! - [`Track::text`], [`Chapter`] and [`Tag`] add subtitles or events, marks and information.
//! - [`Av1Config`] reads the settings that the track of an AV1 stream needs, and [`Vp9Config`] those of a VP9 stream.
//!
//! The output matches what libwebm produces for the same input. This crate is derived from libwebm, which is distributed
//! under the license in `LICENSE-libwebm`.
//!
//! # Examples
//!
//! ```
//! use std::io::Cursor;
//!
//! use xmf_webm::{CodecId, Colour, Dimensions, Frame, Muxer, SegmentHeader, Track};
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let mut track = Track::video(CodecId::Vp8, Dimensions::new(1920, 1080));
//! if let Some(video) = track.video_settings_mut() {
//!     video.colour = Some(Colour::full_range_bt709());
//! }
//!
//! let mut header = SegmentHeader::new("xmf");
//! let video = header.add_track(track)?;
//!
//! let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header)?;
//! muxer.write_frame(Frame {
//!     track: video,
//!     timestamp_ns: 0,
//!     is_keyframe: true,
//!     discard_padding_ns: None,
//!     data: b"encoded frame",
//! })?;
//! let file = muxer.finalize()?.into_inner();
//! # assert!(!file.is_empty());
//! # Ok(())
//! # }
//! ```

#![forbid(unsafe_code)]

#[cfg(test)]
use libloading as _; // Only used by the integration tests.

mod attachment;
mod av1;
mod bits;
mod chapters;
mod ebml;
mod edit;
mod encoding;
mod encryption;
mod event_list;
#[cfg(feature = "matroska")]
mod extract;
mod header;
mod journal;
mod live;
mod metadata;
mod mux;
mod opus;
mod order;
mod parse;
mod reader;
mod remux;
mod signature;
#[cfg(feature = "matroska")]
mod sound;
mod srt;
mod text;
mod vorbis;
mod vp9;
mod webvtt;

pub use attachment::Attachment;
pub use av1::Av1Config;
pub use chapters::{ChapterList, Edition, FileIds};
pub use edit::{
    check_checksums, check_file, convert_file_to_webm, convert_to_webm, copy_header, cut, cut_file, cut_file_with,
    join, join_files, join_files_with, left_out_of_webm, repair_file, repair_file_and_check_pictures, repair_file_with,
    repair_file_without_invalid_pictures, shorten, shorten_file, shorten_file_with, split, split_file, split_file_with,
    ChangeError, Changes, CopyWriter, FileOptions, InvalidPictures, JoinError, Part, Problem, ProblemKind, Recovery,
    SplitLimits, UnsupportedTracks,
};
pub use encoding::{TrackEncoding, ZlibDecoder};
pub use encryption::{Encryption, FrameCipher};
pub use event_list::{check_event_list, EventList, EventListCheck};
#[cfg(feature = "matroska")]
pub use extract::{extract_track, extract_track_to_file, ExtractError, RawFormat};
pub use header::{
    AspectRatioType, AudioSettings, BlockAddition, BlockAdditionMapping, Chromaticity, CodecId, Colour, Cropping,
    Dimensions, DisplayUnit, Interlacing, MasteringMetadata, OtherElement, Projection, SegmentHeader, StereoMode,
    Track, TrackNumber, TrackPurpose, TrackSettings, VideoSettings,
};
pub use live::{LiveStart, LiveStream};
pub use metadata::{Chapter, ChapterTitle, SimpleTag, Tag, TagTarget};
pub use mux::{Frame, MuxError, Muxer};
pub use parse::ParseError;
pub use reader::{Packet, Reader};
pub use remux::{
    remux_file, remux_file_changed, remux_file_with, Frames, LeftOutTrack, Mismatch, Recording, RemuxError,
    RemuxOptions, TrackKind,
};
pub use signature::{check_signatures, FrameHasher, FrameSigner, SignatureCheck, SignatureResult, SignatureVerifier};
pub use text::{TextCue, TextKind};
pub use vp9::Vp9Config;
