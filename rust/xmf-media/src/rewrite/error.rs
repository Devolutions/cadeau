use core::fmt;
use std::{error, io};

use crate::Error;

/// Error returned when a picture cannot be encoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum EncodeError {
    /// There is no encoder for the format of the pictures.
    Unsupported(&'static str),
    /// The encoder cannot use a time so far from the first picture.
    TimeOutOfRange,
    /// The encoder failed, or left out the picture.
    Failed,
}

impl fmt::Display for EncodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported(reason) => write!(f, "the format of the pictures cannot be encoded: {reason}"),
            Self::TimeOutOfRange => f.write_str("the time of a picture is too far from the first one"),
            Self::Failed => f.write_str("the encoder failed"),
        }
    }
}

impl error::Error for EncodeError {}

/// Error returned when a recording cannot be [rewritten](crate::rewrite_file).
#[derive(Debug)]
#[non_exhaustive]
pub enum RewriteError {
    /// The recording cannot be read, or has no picture that can be decoded.
    Input(Error),
    /// The recording has something that a copy with other pictures cannot have.
    Unsupported(&'static str),
    /// The output cannot be created, or cannot get its name.
    Create(io::Error),
    /// The WebM file cannot be written.
    Webm(xmf_webm::MuxError),
    /// The MP4 file cannot be written.
    Mp4(xmf_mp4::MuxError),
    /// A picture cannot be encoded.
    Encode(EncodeError),
    /// The recording changed while it was read.
    InputChanged,
    /// [`Rewrite::progress`](crate::Rewrite::progress) stopped the copy.
    Cancelled,
}

impl fmt::Display for RewriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Input(_) => f.write_str("failed to read the recording"),
            Self::Unsupported(reason) => write!(f, "the recording cannot be encoded again: {reason}"),
            Self::Create(_) => f.write_str("failed to create the copy"),
            Self::Webm(_) => f.write_str("failed to write the WebM file"),
            Self::Mp4(_) => f.write_str("failed to write the MP4 file"),
            Self::Encode(_) => f.write_str("failed to encode a picture"),
            Self::InputChanged => f.write_str("the recording changed while it was read"),
            Self::Cancelled => f.write_str("the copy was cancelled"),
        }
    }
}

impl error::Error for RewriteError {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        match self {
            Self::Input(error) => Some(error),
            Self::Create(error) => Some(error),
            Self::Webm(error) => Some(error),
            Self::Mp4(error) => Some(error),
            Self::Encode(error) => Some(error),
            Self::Unsupported(_) | Self::InputChanged | Self::Cancelled => None,
        }
    }
}

impl From<Error> for RewriteError {
    fn from(error: Error) -> Self {
        Self::Input(error)
    }
}

impl From<xmf_webm::MuxError> for RewriteError {
    fn from(error: xmf_webm::MuxError) -> Self {
        Self::Webm(error)
    }
}

impl From<xmf_mp4::MuxError> for RewriteError {
    fn from(error: xmf_mp4::MuxError) -> Self {
        Self::Mp4(error)
    }
}

impl From<EncodeError> for RewriteError {
    fn from(error: EncodeError) -> Self {
        Self::Encode(error)
    }
}
