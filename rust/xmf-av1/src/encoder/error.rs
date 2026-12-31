//! Errors of the encoder.

use std::{error, fmt};

use super::memory::OutOfMemory;

/// Why an encoder cannot be created.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ConfigError {
    /// The named setting is out of its range.
    OutOfRange(&'static str),
    /// There is not enough memory.
    OutOfMemory,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OutOfRange(setting) => write!(f, "{setting} out of range"),
            Self::OutOfMemory => f.write_str("out of memory"),
        }
    }
}

impl error::Error for ConfigError {}

impl From<OutOfMemory> for ConfigError {
    fn from(_: OutOfMemory) -> Self {
        Self::OutOfMemory
    }
}

/// Why a frame cannot be encoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum EncodeError {
    /// A plane has not enough samples for the size of the image.
    PlaneTooSmall,
    /// The image does not have the size of the configuration.
    WrongSize,
    /// There is not enough memory. The encoder can go on: its next frame is a key frame.
    OutOfMemory,
}

impl fmt::Display for EncodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::PlaneTooSmall => "plane too small for the size of the image",
            Self::WrongSize => "wrong image size",
            Self::OutOfMemory => "out of memory",
        })
    }
}

impl error::Error for EncodeError {}

impl From<OutOfMemory> for EncodeError {
    fn from(_: OutOfMemory) -> Self {
        Self::OutOfMemory
    }
}
