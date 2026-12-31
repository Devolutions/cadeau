use core::fmt;

use crate::frame::ChromaFormat;

/// Reason why an encoder could not be created.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ConfigError {
    /// The named setting is out of its range.
    OutOfRange(&'static str),
    /// The encoder only supports 4:2:0 and 4:4:4.
    UnsupportedChromaFormat(ChromaFormat),
    /// There is not enough memory for the buffers that depend on the size of the frames.
    OutOfMemory,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConfigError::OutOfRange(setting) => write!(f, "{setting} out of range"),
            ConfigError::UnsupportedChromaFormat(format) => write!(f, "unsupported chroma format {format:?}"),
            ConfigError::OutOfMemory => f.write_str("out of memory"),
        }
    }
}

impl std::error::Error for ConfigError {}

/// Reason why a frame could not be encoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum EncodeError {
    /// A plane has not enough samples for the size of the image.
    PlaneTooSmall,
    /// The image does not have the size of the configuration.
    WrongSize,
    /// The image does not have the chroma format of the configuration.
    WrongChromaFormat,
    /// The duration of the frame is zero.
    ZeroDuration,
    /// The timestamp or the duration is too far from the first timestamp.
    TimeOutOfRange,
    /// A reference must be both kept and updated.
    ConflictingFlags,
    /// There is not enough memory.
    OutOfMemory,
}

impl fmt::Display for EncodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            EncodeError::PlaneTooSmall => "plane too small for the size of the image",
            EncodeError::WrongSize => "wrong image size",
            EncodeError::WrongChromaFormat => "wrong chroma format",
            EncodeError::ZeroDuration => "zero duration",
            EncodeError::TimeOutOfRange => "time out of range",
            EncodeError::ConflictingFlags => "conflicting flags",
            EncodeError::OutOfMemory => "out of memory",
        })
    }
}

impl std::error::Error for EncodeError {}
