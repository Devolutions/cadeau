use core::fmt;

/// Reason why the settings of an encoder were refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ConfigError {
    /// The frames are too small or too large.
    Size,
    /// The frame rate is not a positive number.
    FrameRate,
    /// The bitrate is too low, too high, or above the largest bitrate.
    Bitrate,
    /// The quantizer is above 51.
    Quantizer,
    /// The frames are too small for the number of slices.
    Slices,
    /// The largest size of a slice or of a frame is too small.
    PacketSize,
    /// There is not enough memory for the frames.
    OutOfMemory,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            ConfigError::Size => "unsupported frame size",
            ConfigError::FrameRate => "invalid frame rate",
            ConfigError::Bitrate => "invalid bitrate",
            ConfigError::Quantizer => "invalid quantizer",
            ConfigError::Slices => "too many slices for the frame size",
            ConfigError::PacketSize => "the limit of a slice or of a frame is too small",
            ConfigError::OutOfMemory => "out of memory",
        })
    }
}

impl std::error::Error for ConfigError {}

/// Reason why a frame could not be encoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum EncodeError {
    /// A plane is too small for the size of the image.
    PlaneTooSmall,
    /// The image does not have the size of the frames.
    WrongSize,
    /// The frame needs more bits than a level allows, even with the largest quantizers.
    TooLarge,
    /// There is not enough memory for the frame.
    ///
    /// The encoder can still be used. The next frame will be a key frame.
    OutOfMemory,
}

impl fmt::Display for EncodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            EncodeError::PlaneTooSmall => "a plane is too small for the size of the image",
            EncodeError::WrongSize => "the image does not have the size of the frames",
            EncodeError::TooLarge => "the frame needs too many bits",
            EncodeError::OutOfMemory => "out of memory",
        })
    }
}

impl std::error::Error for EncodeError {}
