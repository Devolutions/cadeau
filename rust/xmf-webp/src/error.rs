use core::fmt;

/// Reason why a picture could not be decoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum DecodeError {
    /// The data does not start like a WebP file.
    NotWebP,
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
            Self::NotWebP => f.write_str("not a WebP file"),
            Self::Truncated => f.write_str("truncated file"),
            Self::Corrupt(message) => write!(f, "corrupt file: {message}"),
            Self::Unsupported(message) => write!(f, "unsupported file: {message}"),
            Self::BufferTooShort => f.write_str("the buffer for the pixels is too short"),
            Self::OutOfMemory => f.write_str("out of memory"),
        }
    }
}

impl std::error::Error for DecodeError {}

impl From<xmf_vp8::DecodeError> for DecodeError {
    fn from(error: xmf_vp8::DecodeError) -> Self {
        match error {
            xmf_vp8::DecodeError::Corrupt(message) => Self::Corrupt(message),
            xmf_vp8::DecodeError::Unsupported(message) => Self::Unsupported(message),
            xmf_vp8::DecodeError::OutOfMemory => Self::OutOfMemory,
            _ => Self::Corrupt("invalid VP8 frame"),
        }
    }
}

/// Reason why a picture could not be encoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum EncodeError {
    /// The width or the height is not between 1 and 16383.
    InvalidSize,
    /// The buffer of the pixels is too short, or its rows are.
    BufferTooShort,
    /// The file would be larger than the format allows.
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

impl From<xmf_vp8::EncodeError> for EncodeError {
    fn from(error: xmf_vp8::EncodeError) -> Self {
        match error {
            xmf_vp8::EncodeError::OutOfMemory => Self::OutOfMemory,
            xmf_vp8::EncodeError::TooManyModeBits => Self::TooLarge,
            // The size and the planes are checked before.
            _ => Self::InvalidSize,
        }
    }
}

/// There is not enough memory.
#[derive(Debug, Clone, Copy)]
pub(crate) struct OutOfMemory;

impl From<OutOfMemory> for DecodeError {
    fn from(_: OutOfMemory) -> Self {
        Self::OutOfMemory
    }
}

impl From<OutOfMemory> for EncodeError {
    fn from(_: OutOfMemory) -> Self {
        Self::OutOfMemory
    }
}
