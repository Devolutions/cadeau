//! Reads the pictures and the sound of recordings, and encodes pictures, whatever their container and their codec are.
//!
//! The other crates only have one part each. This one puts them together, without `unsafe`:
//!
//! - [`Preview`] makes pictures of a file, at any time and of any size.
//! - [`Converter`] encodes the video of a file again, with another codec.
//! - [`VideoFile`] gives the encoded pictures of a WebM or MP4 file.
//! - [`VideoDecoder`] decodes them, and [`Picture::to_bgra`] converts the result.
//! - [`VideoEncoder`] encodes the pictures of an [`EncoderInput`], and [`CopyEncoder`] those of a file that is copied.
//! - [`PictureChecker`] tells whether the pictures of a WebM file can be decoded.
//! - [`ChangeDetector`] tells which pictures are not like the ones before.
//! - [`rewrite_file`] copies a file with other pictures, and encodes only the parts that change. [`rewrite_to`] does not need a path.
//! - [`Redactor`] hides areas of the pictures, sound, texts and tags in a copy.
//! - [`AudioDecoder`] decodes sound, and removes what the encoder added. `OpusDecoder` also converts it.
//! - [`ActivityDetector`] also tells which sounds can be heard, to shorten a WebM file.
//! - [`matroska_to_movie`] and [`movie_to_matroska`] copy a file to the other container, without encoding it again.
//! - [`StillFinder`] finds the parts of a file where nothing happens, so that a player can skip them.
//! - [`FileSource`] opens recordings that are not files, as in a browser.
//!
//! AV1, H.264, Opus and Vorbis each have a feature, on by default. Without it, the types are the same, and the codec is
//! [`DecodeError::Unsupported`] or [`EncodeError::Unsupported`]. Only `OpusDecoder` needs the feature `opus`.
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

#[cfg(test)]
use {xmf_av1 as _, xmf_h264 as _, xmf_opus as _, xmf_vorbis as _}; // Used by the integration tests.

#[cfg(not(all(feature = "opus", feature = "vorbis")))]
mod absent;
mod activity;
mod audio_decoder;
mod changes;
mod checker;
mod clock;
mod codec;
mod colors;
mod convert;
mod decoder;
mod encoder;
mod encoder_input;
mod error;
mod file;
#[cfg(feature = "h264")]
mod h264;
#[cfg(feature = "opus")]
mod opus_decoder;
mod picture;
mod preview;
mod redact;
mod repackage;
mod rewrite;
#[cfg(any(feature = "opus", feature = "vorbis"))]
mod sound_clock;
#[cfg(feature = "opus")]
mod sound_meter;
mod source;
mod still;
#[cfg(feature = "vorbis")]
mod vorbis_decoder;

pub use activity::{ActivityDetector, Silence};
pub use audio_decoder::{AudioCodec, AudioDecoder, AudioSample, Sound};
pub use changes::ChangeDetector;
pub use checker::PictureChecker;
pub use codec::VideoCodec;
pub use colors::Colors;
pub use convert::{Converter, ConverterSettings, Losses};
pub use decoder::VideoDecoder;
pub use encoder::{screen_bitrate, webm_track, EncodeError, EncodedPicture, EncoderSettings, VideoEncoder};
pub use encoder_input::{Chroma, EncoderInput};
pub use error::{DecodeError, Error};
pub use file::{Container, VideoFile, VideoPacket, VideoTrack};
#[cfg(feature = "opus")]
pub use opus_decoder::OpusDecoder;
pub use picture::Picture;
pub use preview::{MaxSize, Preview, PreviewMode, PreviewPicture};
pub use redact::{RedactArea, RedactError, RedactStyle, RedactSummary, Redactor};
pub use repackage::{
    matroska_to_movie, movie_to_matroska, repackage_file, segment_file, LeftOut, LeftOutReason, MatroskaOptions,
    RepackageError, RepackageFormat,
};
pub(crate) use rewrite::{add_to_webm, ForeignTracks, Mp4Extras};
pub use rewrite::{
    rewrite_file, rewrite_to, CopyEncoder, FileHeader, Group, Loss, Part, PartEncoders, Parts, PictureBuffer,
    PictureEncoder, PictureFormat, Progress, Rewrite, RewriteError, Summary,
};
pub use source::FileSource;
pub use still::{StillFinder, StillPart, StillParts};
