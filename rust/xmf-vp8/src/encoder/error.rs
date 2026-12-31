use core::fmt;

/// Reason why an encoder could not be created.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ConfigError {
    /// The named setting is out of its range.
    OutOfRange(&'static str),
    /// There is not enough memory for frames of this size.
    OutOfMemory,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConfigError::OutOfRange(setting) => write!(f, "{setting} out of range"),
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
    /// The image does not have the size of the configuration, or a size that the format allows.
    WrongSize,
    /// The duration of the frame is zero.
    ZeroDuration,
    /// The timestamp or the duration is too far from the first timestamp.
    TimeOutOfRange,
    /// A reference must be both kept and updated.
    ConflictingFlags,
    /// The modes and the vectors of the frame do not fit in the format, even with the ones that take the least space.
    TooManyModeBits,
    /// The quantizer is more than 127.
    QuantizerOutOfRange,
    /// There is not enough memory.
    OutOfMemory,
}

impl fmt::Display for EncodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            EncodeError::PlaneTooSmall => "plane too small for the size of the image",
            EncodeError::WrongSize => "wrong image size",
            EncodeError::ZeroDuration => "zero duration",
            EncodeError::TimeOutOfRange => "time out of range",
            EncodeError::ConflictingFlags => "conflicting flags",
            EncodeError::TooManyModeBits => "the modes of the frame are too large for the format",
            EncodeError::QuantizerOutOfRange => "quantizer out of range",
            EncodeError::OutOfMemory => "out of memory",
        })
    }
}

impl std::error::Error for EncodeError {}
