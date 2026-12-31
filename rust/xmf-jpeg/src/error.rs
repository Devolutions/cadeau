use core::fmt;

/// Reason why a picture could not be decoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum DecodeError {
    /// The data does not start like a JPEG file.
    NotJpeg,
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
            Self::NotJpeg => f.write_str("not a JPEG file"),
            Self::Truncated => f.write_str("truncated file"),
            Self::Corrupt(message) => write!(f, "corrupt file: {message}"),
            Self::Unsupported(message) => write!(f, "unsupported file: {message}"),
            Self::BufferTooShort => f.write_str("the buffer for the pixels is too short"),
            Self::OutOfMemory => f.write_str("out of memory"),
        }
    }
}

impl std::error::Error for DecodeError {}

/// There is not enough memory.
#[derive(Debug, Clone, Copy)]
pub(crate) struct OutOfMemory;

impl From<OutOfMemory> for DecodeError {
    fn from(_: OutOfMemory) -> Self {
        Self::OutOfMemory
    }
}
