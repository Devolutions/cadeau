use std::{error, fmt, io};

/// The reason why a [`BipBuffer`](crate::BipBuffer) operation failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum BufferError {
    /// A buffer cannot be created with a capacity of zero.
    ZeroCapacity,
    /// There is no room for even one byte.
    Full,
    /// The memory could not be allocated, or its size is not representable.
    OutOfMemory,
}

impl fmt::Display for BufferError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::ZeroCapacity => "buffer capacity is zero",
            Self::Full => "buffer is full",
            Self::OutOfMemory => "failed to allocate the buffer",
        })
    }
}

impl error::Error for BufferError {}

impl From<BufferError> for io::Error {
    fn from(error: BufferError) -> Self {
        let kind = match error {
            BufferError::ZeroCapacity => io::ErrorKind::InvalidInput,
            BufferError::Full => io::ErrorKind::WriteZero,
            BufferError::OutOfMemory => io::ErrorKind::OutOfMemory,
        };
        Self::new(kind, error)
    }
}
