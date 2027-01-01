//! Copies Matroska and WebM files to MP4, and back, without decoding anything.

mod codecs;
mod files;
mod metadata;
mod rate;
mod sound;
mod text;
mod to_matroska;
mod to_mp4;
mod video;

use std::{error, fmt, io};

pub use files::{repackage_file, segment_file, RepackageFormat};
pub(crate) use to_matroska::{cover_files, read_file, Plan as MatroskaPlan};
pub use to_matroska::{movie_to_matroska, MatroskaOptions};
pub use to_mp4::matroska_to_movie;
pub(crate) use to_mp4::{read_covers, MAX_COVER_LEN};
use xmf_webm::TrackKind;

/// Something that the copy to another type of file does not have.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum LeftOut {
    /// A whole track.
    Track {
        /// Its number in the input.
        number: u64,
        /// What it has.
        kind: TrackKind,
        /// Name of its codec. Those of Matroska files are like `S_TEXT/ASS`, and those of MP4 files like `prores`.
        codec: String,
        /// Why it cannot be copied.
        reason: LeftOutReason,
    },
    /// What goes with the pictures of a track, such as their transparency. This is the number of the track in the input.
    Additions(u64),
    /// A file that is inside the Matroska file. This is its name, which comes from the file.
    Attachment(String),
    /// The pictures that programs show for an MP4 file, which a WebM file cannot have.
    Covers,
}

/// Why a track is not in a copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum LeftOutReason {
    /// The other type of file cannot have this codec, or this crate does not know how.
    Codec,
    /// What the file tells about the codec is missing or not valid.
    Settings,
    /// Its packets are encrypted.
    Encrypted,
    /// Its packets are compressed in the file, and there is no [decoder](xmf_webm::Reader::set_zlib_decoder) for this.
    Compressed,
    /// Its packets are in another file.
    External,
    /// The settings of the codec change in the middle, which only MP4 files can have.
    Changes,
}

/// Error returned when a file cannot be copied to another type of file.
#[derive(Debug)]
#[non_exhaustive]
pub enum RepackageError {
    /// The input or the output file could not be opened.
    Open(io::Error),
    /// The input already is in the format of the output.
    SameFormat,
    /// The Matroska file cannot be read.
    ReadMatroska(xmf_webm::ParseError),
    /// The MP4 file cannot be read.
    ReadMp4(xmf_mp4::ParseError),
    /// The MP4 file cannot be made.
    Build(xmf_mp4::file::BuildError),
    /// The Matroska file cannot be written.
    Write(xmf_webm::MuxError),
    /// The MP4 file cannot be written.
    WriteMp4(xmf_mp4::file::WriteError),
    /// These video or audio tracks cannot be copied, and the options do not allow to leave them out.
    Unsupported(Vec<LeftOut>),
    /// There is no track to copy, or no packet.
    NothingToCopy,
    /// The index of the file uses the same data again and again, or its texts are too long.
    TooLarge,
}

impl fmt::Display for RepackageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Open(_) => "failed to open a file",
            Self::SameFormat => "the file already has this format",
            Self::ReadMatroska(_) => "failed to read the Matroska file",
            Self::ReadMp4(_) => "failed to read the MP4 file",
            Self::Build(_) => "failed to make the MP4 file",
            Self::Write(_) => "failed to write the Matroska file",
            Self::WriteMp4(_) => "failed to write the MP4 file",
            Self::Unsupported(_) => "the other type of file cannot have a track",
            Self::NothingToCopy => "there is nothing to copy",
            Self::TooLarge => "the copy would be too large",
        })
    }
}

impl error::Error for RepackageError {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        match self {
            Self::Open(error) => Some(error),
            Self::ReadMatroska(error) => Some(error),
            Self::ReadMp4(error) => Some(error),
            Self::Build(error) => Some(error),
            Self::Write(error) => Some(error),
            Self::WriteMp4(error) => Some(error),
            Self::SameFormat | Self::Unsupported(_) | Self::NothingToCopy | Self::TooLarge => None,
        }
    }
}

impl From<xmf_webm::ParseError> for RepackageError {
    fn from(error: xmf_webm::ParseError) -> Self {
        Self::ReadMatroska(error)
    }
}

impl From<xmf_mp4::ParseError> for RepackageError {
    fn from(error: xmf_mp4::ParseError) -> Self {
        Self::ReadMp4(error)
    }
}

impl From<xmf_mp4::file::BuildError> for RepackageError {
    fn from(error: xmf_mp4::file::BuildError) -> Self {
        Self::Build(error)
    }
}

impl From<xmf_webm::MuxError> for RepackageError {
    fn from(error: xmf_webm::MuxError) -> Self {
        match error {
            xmf_webm::MuxError::NoFrames => Self::NothingToCopy,
            error => Self::Write(error),
        }
    }
}

impl From<xmf_webm::RemuxError> for RepackageError {
    fn from(error: xmf_webm::RemuxError) -> Self {
        match error {
            xmf_webm::RemuxError::Parse(error) => error.into(),
            xmf_webm::RemuxError::Mux(error) => error.into(),
            xmf_webm::RemuxError::Open(error) => Self::Open(error),
            _ => Self::NothingToCopy,
        }
    }
}

impl From<xmf_mp4::file::WriteError> for RepackageError {
    fn from(error: xmf_mp4::file::WriteError) -> Self {
        use xmf_mp4::file::WriteError;

        match error {
            WriteError::Read(error) => Self::ReadMp4(error),
            WriteError::NoPackets => Self::NothingToCopy,
            error => Self::WriteMp4(error),
        }
    }
}

impl LeftOut {
    /// Returns whether a copy without this must be allowed: it is a video or a sound.
    fn is_refused(&self) -> bool {
        matches!(
            self,
            Self::Track {
                kind: TrackKind::Video | TrackKind::Audio,
                ..
            }
        )
    }
}

/// Converts a time to other units per second, rounded to the nearest one.
fn rescale(time: i64, from: u32, to: u32) -> i64 {
    let (product, from) = (i128::from(time) * i128::from(to), i128::from(from.max(1)));
    let rounded = (product + from / 2).div_euclid(from);
    i64::try_from(rounded).unwrap_or(if time < 0 { i64::MIN } else { i64::MAX })
}
