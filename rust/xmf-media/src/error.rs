use core::fmt;
use std::{error, io};

use xmf_color::ConvertError;

/// Error returned when a packet cannot be decoded, for any codec.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum DecodeError {
    /// The packet has no data.
    EmptyPacket,
    /// The stream needs something that the decoder does not have.
    Unsupported(&'static str),
    /// The packet is damaged or cut short.
    Damaged(&'static str),
    /// The picture needs earlier ones that were not decoded. Decoding can start at the next key frame.
    KeyFrameNeeded,
    /// The picture has too many pixels.
    TooLarge {
        /// Width in pixels.
        width: u32,
        /// Height in pixels.
        height: u32,
    },
    /// The headers of the sound ask for too much memory. Those of encoders are far below the limit.
    HeadersTooLarge,
    /// The output is shorter than the sound of the packet.
    BufferTooSmall,
    /// There is not enough memory.
    OutOfMemory,
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyPacket => f.write_str("the packet is empty"),
            Self::Unsupported(feature) => write!(f, "the stream is not supported: {feature}"),
            Self::Damaged(reason) => write!(f, "the packet is damaged: {reason}"),
            Self::KeyFrameNeeded => f.write_str("the picture needs earlier ones that are missing"),
            Self::TooLarge { width, height } => write!(f, "the picture is too large: {width}x{height}"),
            Self::HeadersTooLarge => f.write_str("the headers ask for too much memory"),
            Self::BufferTooSmall => f.write_str("the output is shorter than the sound of the packet"),
            Self::OutOfMemory => f.write_str("there is not enough memory for the picture"),
        }
    }
}

impl error::Error for DecodeError {}

impl DecodeError {
    /// The feature of the codec is off.
    pub(crate) const NOT_IN_BUILD: Self = Self::Unsupported("the codec is not in this build");
}

/// Converts the error of a crate. They have the same names in the crates, but not the same type.
macro_rules! from_codec {
    ($crate_name:ident, $needs_key_frame:pat) => {
        impl From<$crate_name::DecodeError> for DecodeError {
            fn from(error: $crate_name::DecodeError) -> Self {
                match error {
                    $crate_name::DecodeError::EmptyPacket => Self::EmptyPacket,
                    $crate_name::DecodeError::Corrupt(reason) => Self::Damaged(reason),
                    $crate_name::DecodeError::Unsupported(feature) => Self::Unsupported(feature),
                    $needs_key_frame => Self::KeyFrameNeeded,
                    $crate_name::DecodeError::FrameTooLarge { width, height } => Self::TooLarge { width, height },
                    _ => Self::OutOfMemory,
                }
            }
        }
    };
}

from_codec!(xmf_vp8, xmf_vp8::DecodeError::KeyFrameRequired);
from_codec!(xmf_vp9, xmf_vp9::DecodeError::KeyFrameRequired);
#[cfg(feature = "av1")]
from_codec!(xmf_av1, xmf_av1::DecodeError::MissingReference);
#[cfg(feature = "h264")]
from_codec!(xmf_h264, xmf_h264::DecodeError::KeyFrameRequired);

/// Error returned when the pictures of a file cannot be read.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// The file cannot be opened.
    Open(io::Error),
    /// The start of the file cannot be read.
    Read(io::Error),
    /// The file is too short to tell what it is.
    TooShort,
    /// The file is neither WebM nor MP4.
    UnknownFormat,
    /// The WebM file cannot be read.
    Webm(xmf_webm::ParseError),
    /// The MP4 file cannot be read.
    Mp4(xmf_mp4::ParseError),
    /// The file has no video, or no picture where one is needed.
    NoVideo,
    /// The video has another codec than those of [`VideoCodec`](crate::VideoCodec).
    UnsupportedCodec,
    /// A picture cannot be decoded.
    Decode(DecodeError),
    /// The colors of the picture are not known.
    UnsupportedColors,
    /// The picture cannot be converted or scaled.
    Convert(ConvertError),
    /// There is not enough memory for the pixels.
    OutOfMemory,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Open(_) => "failed to open the file",
            Self::Read(_) => "failed to read the file",
            Self::TooShort => "the file is too short",
            Self::UnknownFormat => "the file is neither WebM nor MP4",
            Self::Webm(_) => "failed to read the WebM file",
            Self::Mp4(_) => "failed to read the MP4 file",
            Self::NoVideo => "the file has no picture",
            Self::UnsupportedCodec => "the codec of the video is not supported",
            Self::Decode(_) => "failed to decode a picture",
            Self::UnsupportedColors => "the colors of the picture are not supported",
            Self::Convert(_) => "failed to convert a picture",
            Self::OutOfMemory => "there is not enough memory for the picture",
        })
    }
}

impl error::Error for Error {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        match self {
            Self::Open(error) | Self::Read(error) => Some(error),
            Self::Webm(error) => Some(error),
            Self::Mp4(error) => Some(error),
            Self::Decode(error) => Some(error),
            Self::Convert(error) => Some(error),
            _ => None,
        }
    }
}

impl From<xmf_webm::ParseError> for Error {
    fn from(error: xmf_webm::ParseError) -> Self {
        Self::Webm(error)
    }
}

impl From<xmf_mp4::ParseError> for Error {
    fn from(error: xmf_mp4::ParseError) -> Self {
        Self::Mp4(error)
    }
}

impl From<DecodeError> for Error {
    fn from(error: DecodeError) -> Self {
        Self::Decode(error)
    }
}

impl From<ConvertError> for Error {
    fn from(error: ConvertError) -> Self {
        Self::Convert(error)
    }
}
