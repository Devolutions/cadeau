use core::fmt;

/// Reason why a picture could not be decoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum DecodeError {
    /// The data does not start like an AVIF file.
    NotAvif,
    /// The data ends too early.
    Truncated,
    /// The data is damaged.
    Corrupt(&'static str),
    /// The file uses something that this crate does not know.
    Unsupported(&'static str),
    /// The buffer for the pixels is too short, or its rows are.
    BufferTooShort,
    /// There is not enough memory.
    OutOfMemory,
}

pub(crate) type Result<T> = core::result::Result<T, DecodeError>;

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAvif => f.write_str("not an AVIF file"),
            Self::Truncated => f.write_str("truncated file"),
            Self::Corrupt(message) => write!(f, "corrupt file: {message}"),
            Self::Unsupported(message) => write!(f, "unsupported file: {message}"),
            Self::BufferTooShort => f.write_str("the buffer for the pixels is too short"),
            Self::OutOfMemory => f.write_str("out of memory"),
        }
    }
}

impl std::error::Error for DecodeError {}

impl From<xmf_av1::DecodeError> for DecodeError {
    fn from(error: xmf_av1::DecodeError) -> Self {
        match error {
            xmf_av1::DecodeError::Corrupt(message) => Self::Corrupt(message),
            xmf_av1::DecodeError::Unsupported(message) => Self::Unsupported(message),
            xmf_av1::DecodeError::OutOfMemory => Self::OutOfMemory,
            // The limit is the size that the boxes give.
            xmf_av1::DecodeError::FrameTooLarge { .. } => WRONG_SIZE,
            _ => Self::Corrupt("invalid AV1 frame"),
        }
    }
}

/// A frame and its boxes do not agree.
pub(crate) const WRONG_SIZE: DecodeError = DecodeError::Corrupt("a frame does not have the size of its picture");

/// Reason why a picture could not be encoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum EncodeError {
    /// The width or the height is not between 1 and 16384.
    InvalidSize,
    /// The buffer of the pixels is too short, or its rows are.
    BufferTooShort,
    /// The file would be larger than 4 GiB.
    TooLarge,
    /// There is not enough memory.
    OutOfMemory,
}

impl fmt::Display for EncodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidSize => "the size of the picture is not supported",
            Self::BufferTooShort => "the buffer of the pixels is too short",
            Self::TooLarge => "the file would be too large",
            Self::OutOfMemory => "out of memory",
        })
    }
}

impl std::error::Error for EncodeError {}

impl From<xmf_av1::EncodeError> for EncodeError {
    fn from(error: xmf_av1::EncodeError) -> Self {
        match error {
            xmf_av1::EncodeError::OutOfMemory => Self::OutOfMemory,
            // The size and the planes are checked before.
            _ => Self::InvalidSize,
        }
    }
}
