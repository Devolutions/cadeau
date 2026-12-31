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
//! - [`AudioDecoder`] decodes sound, and removes what the encoder added. [`OpusDecoder`] also converts it.
//! - [`ActivityDetector`] also tells which sounds can be heard, to shorten a WebM file.
//! - [`StillFinder`] finds the parts of a file where nothing happens, so that a player can skip them.
//! - [`FileSource`] opens recordings that are not files, as in a browser.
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
mod clock;
mod codec;
mod colors;
mod convert;
mod decoder;
mod encoder;
mod encoder_input;
mod error;
mod file;
mod h264;
mod opus_decoder;
mod picture;
mod preview;
mod redact;
mod rewrite;
mod sound_clock;
mod source;
mod still;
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
pub use opus_decoder::OpusDecoder;
pub use picture::Picture;
pub use preview::{MaxSize, Preview, PreviewMode, PreviewPicture};
pub use redact::{RedactArea, RedactError, RedactStyle, RedactSummary, Redactor};
pub(crate) use rewrite::{add_to_webm, Mp4Extras};
pub use rewrite::{
    rewrite_file, rewrite_to, CopyEncoder, FileHeader, Group, Loss, Part, PartEncoders, Parts, PictureBuffer,
    PictureEncoder, PictureFormat, Progress, Rewrite, RewriteError, Summary,
};
pub use source::FileSource;
pub use still::{StillFinder, StillPart, StillParts};
