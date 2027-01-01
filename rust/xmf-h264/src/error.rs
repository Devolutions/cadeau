use core::fmt;

/// Reason why an access unit could not be decoded.
///
/// The decoder stays usable after an error, but drops its reference pictures. So [`Decoder::decode`] then fails with
/// [`DecodeError::KeyFrameRequired`] until an IDR picture or a recovery point. [`DecodeError::EmptyPacket`] changes nothing.
///
/// [`Decoder::decode`]: crate::Decoder::decode
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum DecodeError {
    /// The packet has no data.
    EmptyPacket,
    /// The stream uses a part of H.264 that this decoder does not have.
    Unsupported(&'static str),
    /// The data is damaged or truncated.
    Corrupt(&'static str),
    /// The picture depends on earlier pictures that are missing or were not decoded.
    KeyFrameRequired,
    /// The picture has more pixels than [`DecoderConfig::max_frame_pixels`] allows.
    ///
    /// [`DecoderConfig::max_frame_pixels`]: crate::DecoderConfig::max_frame_pixels
    FrameTooLarge {
        /// Width of the picture, in pixels.
        width: u32,
        /// Height of the picture, in pixels.
        height: u32,
    },
    /// There is not enough memory for the picture.
    OutOfMemory,
}

pub(crate) type Result<T> = core::result::Result<T, DecodeError>;

pub(crate) const fn corrupt(message: &'static str) -> DecodeError {
    DecodeError::Corrupt(message)
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DecodeError::EmptyPacket => f.write_str("empty packet"),
            DecodeError::Unsupported(message) => write!(f, "unsupported bitstream: {message}"),
            DecodeError::Corrupt(message) => write!(f, "corrupt picture: {message}"),
            DecodeError::KeyFrameRequired => f.write_str("an IDR picture is required"),
            DecodeError::FrameTooLarge { width, height } => write!(f, "picture too large: {width}x{height}"),
            DecodeError::OutOfMemory => f.write_str("out of memory"),
        }
    }
}

impl std::error::Error for DecodeError {}
