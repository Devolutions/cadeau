use core::fmt;
use std::error::Error;
use std::io;

use crate::ImageFormat;

/// The reason why an image could not be loaded or saved.
#[derive(Debug)]
#[non_exhaustive]
pub enum ImageError {
    /// The file extension does not match a supported format.
    UnknownExtension,
    /// The width or the height is zero, or the width is too large for a row size to fit in 32 bits.
    InvalidDimensions { width: u32, height: u32 },
    /// The step is smaller than a row of pixels.
    StepTooSmall { step: u32, minimum: u32 },
    /// The pixel buffer is shorter than its dimensions require.
    BufferTooShort { len: usize, required: usize },
    /// The image needs more memory than allowed.
    LimitExceeded,
    /// The memory for the image could not be allocated.
    OutOfMemory,
    /// The image is valid, but uses a feature that is not supported.
    Unsupported { format: ImageFormat, feature: &'static str },
    /// The encoded image is corrupt or truncated.
    Malformed {
        format: ImageFormat,
        source: Box<dyn Error + Send + Sync>,
    },
    /// Reading or writing the file failed.
    Io(io::Error),
}

impl ImageError {
    pub(crate) fn malformed(format: ImageFormat, source: impl Into<Box<dyn Error + Send + Sync>>) -> Self {
        Self::Malformed {
            format,
            source: source.into(),
        }
    }

    /// The error for a format whose feature is off.
    pub(crate) fn not_in_build(format: ImageFormat) -> Self {
        Self::Unsupported {
            format,
            feature: "the format is not in this build",
        }
    }

    /// Converts an error raised while reading an encoded image, whose data ending too early means it is truncated.
    pub(crate) fn from_read(format: ImageFormat, error: io::Error) -> Self {
        if error.kind() == io::ErrorKind::UnexpectedEof {
            Self::malformed(format, error)
        } else {
            Self::Io(error)
        }
    }
}

impl fmt::Display for ImageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownExtension => write!(f, "unknown image file extension"),
            Self::InvalidDimensions { width, height } => write!(f, "invalid image dimensions: {width}x{height}"),
            Self::StepTooSmall { step, minimum } => {
                write!(f, "step of {step} bytes is smaller than a row of {minimum} bytes")
            }
            Self::BufferTooShort { len, required } => {
                write!(f, "buffer of {len} bytes is too short, {required} bytes are required")
            }
            Self::LimitExceeded => write!(f, "image exceeds the memory limit"),
            Self::OutOfMemory => write!(f, "not enough memory for the image"),
            Self::Unsupported { format, feature } => write!(f, "unsupported {format} image: {feature}"),
            Self::Malformed { format, .. } => write!(f, "malformed {format} image"),
            Self::Io(_) => write!(f, "image file access failed"),
        }
    }
}

impl Error for ImageError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Malformed { source, .. } => Some(source.as_ref()),
            Self::Io(source) => Some(source),
            _ => None,
        }
    }
}

impl From<io::Error> for ImageError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}
