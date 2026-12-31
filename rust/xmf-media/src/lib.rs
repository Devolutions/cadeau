//! Reads the pictures and the sound of recordings, whatever their container and their codec are.
//!
//! The other crates only have one part each. This one puts them together, without `unsafe`:
//!
//! - [`Preview`] makes pictures of a file, at any time and of any size.
//! - [`VideoFile`] gives the encoded pictures of a WebM or MP4 file.
//! - [`VideoDecoder`] decodes them, and [`Picture::to_bgra`] converts the result.
//! - [`PictureChecker`] tells whether the pictures of a WebM file can be decoded.
//! - [`ChangeDetector`] tells which pictures are not like the ones before.
//! - [`rewrite_file`] copies a file with other pictures, and encodes only the parts that change.
//! - [`AudioDecoder`] decodes sound, and removes what the encoder added. [`OpusDecoder`] also converts it.
//! - [`ActivityDetector`] also tells which sounds can be heard, to shorten a WebM file.
//!
//! # Examples
//!
//! ```no_run
//! use xmf_media::{MaxSize, Preview, PreviewMode};
//!
//! # fn main() -> Result<(), xmf_media::Error> {
//! let mut preview = Preview::open("recording.webm")?;
//! let one_minute = 60_000_000_000;
//! let picture = preview.picture(one_minute, PreviewMode::Exact, MaxSize::default())?;
//! println!("{}x{} at {} ns", picture.width, picture.height, picture.time_ns);
//! # Ok(())
//! # }
//! ```

#![forbid(unsafe_code)]

mod activity;
mod audio_decoder;
mod changes;
mod checker;
mod codec;
mod colors;
mod decoder;
mod error;
mod file;
mod h264;
mod opus_decoder;
mod picture;
mod preview;
mod rewrite;
mod sound_clock;
mod vorbis_decoder;

pub use activity::{ActivityDetector, Silence};
pub use audio_decoder::{AudioCodec, AudioDecoder, AudioSample, Sound};
pub use changes::ChangeDetector;
pub use checker::PictureChecker;
pub use codec::VideoCodec;
pub use colors::Colors;
pub use decoder::VideoDecoder;
pub use error::{DecodeError, Error};
pub use file::{Container, VideoFile, VideoPacket, VideoTrack};
pub use opus_decoder::OpusDecoder;
pub use picture::Picture;
pub use preview::{MaxSize, Preview, PreviewMode, PreviewPicture};
pub use rewrite::{
    rewrite_file, EncodeError, EncodedPicture, FileHeader, Group, Loss, PictureBuffer, PictureEncoder, PictureFormat,
    Progress, Rewrite, RewriteError, Summary,
};
