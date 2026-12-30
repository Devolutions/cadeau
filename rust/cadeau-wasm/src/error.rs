use core::fmt;
use std::error;

/// The reason why something could not be recorded, played or converted.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// An argument is not valid.
    InvalidArgument(&'static str),
    /// The file has nothing that this crate can decode.
    Unsupported(&'static str),
    /// A codec, the file or an image gave an error.
    Failed {
        what: &'static str,
        source: Box<dyn error::Error + Send + Sync>,
    },
}

impl Error {
    pub(crate) fn failed<E: Into<Box<dyn error::Error + Send + Sync>>>(what: &'static str) -> impl FnOnce(E) -> Self {
        move |source| Self::Failed {
            what,
            source: source.into(),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidArgument(reason) => write!(f, "invalid argument: {reason}"),
            Self::Unsupported(reason) => write!(f, "unsupported: {reason}"),
            // JavaScript only receives this text, not the source.
            Self::Failed { what, source } => write!(f, "failed to {what}: {source}"),
        }
    }
}

impl error::Error for Error {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        match self {
            Self::Failed { source, .. } => Some(source.as_ref()),
            _ => None,
        }
    }
}
