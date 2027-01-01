//! Writes and repairs MP4 files with a video, its sound, events and tags.
//!
//! - [`Muxer`] writes encoded frames to a seekable file, or to a live stream that cannot seek. An interrupted file can be
//!   played up to its last fragment, and a finished one is a plain MP4 file.
//! - [`Recording`] reads an existing file, including one that was cut short, and rewrites it as a plain MP4 file with its
//!   index at the start. [`remux_file`] does the same from one path to another, for any MP4 file.
//! - [`file::Reader`] reads any other file, with all its tracks and any codec. [`file::Movie`] copies, cuts, joins and splits it.
//!
//! The video is in H.264, AV1, VP9 or VP8, and the sound in Opus. `DESIGN.md` describes the files and the reasons behind
//! them. H.264 plays nearly everywhere. FFmpeg, Chrome and Windows play this sound, but old Apple devices cannot.
//!
//! # Examples
//!
//! ```
//! use std::io::Cursor;
//!
//! use xmf_mp4::{Codec, Colour, Frame, MovieHeader, Muxer, Recording, VideoTrack};
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let mut video = VideoTrack::new(Codec::H264);
//! video.colour = Some(Colour::full_range_bt709());
//!
//! // As an encoder gives them, here for a picture of 16x16 pixels.
//! let keyframe = b"\0\0\0\x01\x67\x42\xC0\x0A\xDA\x71\0\0\0\x01\x68\xCE\x3C\x80\0\0\0\x01\x65\x88\x84";
//! let delta = b"\0\0\0\x01\x41\x9A\x02";
//!
//! let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), MovieHeader::new(video))?;
//! muxer.write_frame(Frame::video(0, true, keyframe))?;
//! muxer.write_frame(Frame::video(40_000_000, false, delta))?;
//! let file = muxer.finalize_at(100_000_000)?;
//!
//! let recording = Recording::parse(file)?;
//! assert_eq!(recording.frame_count(), 2);
//! assert_eq!(recording.duration_ns(), 100_000_000);
//! # Ok(())
//! # }
//! ```

#![forbid(unsafe_code)]

mod av1;
mod boxes;
mod codec;
mod disk;
mod event;
pub mod file;
mod fragment;
mod h264;
mod header;
mod index;
mod movie;
mod mux;
mod opus;
mod parse;
mod remux;
mod tags;
mod vpx;

pub use codec::{AudioCodec, Codec};
pub use h264::{DecoderConfig, FramePacker};
pub use header::{AudioTrack, Colour, Dimensions, MovieHeader, VideoTrack};
pub use mux::{Frame, MuxError, Muxer, Track};
pub use parse::ParseError;
pub use remux::{remux_file, Frames, Recording, RemuxError};
