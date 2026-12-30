//! Errors of the encoder.

use std::{error, fmt};

/// Why an encoder cannot be created.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ConfigError {
    /// The named setting is out of its range.
    OutOfRange(&'static str),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OutOfRange(setting) => write!(f, "{setting} out of range"),
        }
    }
}

impl error::Error for ConfigError {}

/// Why a frame cannot be encoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum EncodeError {
    /// A plane has not enough samples for the size of the image.
    PlaneTooSmall,
    /// The image does not have the size of the configuration.
    WrongSize,
}

impl fmt::Display for EncodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::PlaneTooSmall => "plane too small for the size of the image",
            Self::WrongSize => "wrong image size",
        })
    }
}

impl error::Error for EncodeError {}
