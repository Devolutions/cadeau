use core::fmt;

/// Reason why a packet could not be decoded.
///
/// The decoder stays usable after an error, and tries to decode the next packets, as libvpx does. See
/// [`Decoder::decode`].
///
/// [`Decoder::decode`]: crate::Decoder::decode
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum DecodeError {
    /// The packet has no data.
    EmptyPacket,
    /// The data is not VP8.
    Unsupported(&'static str),
    /// The data is damaged or truncated.
    Corrupt(&'static str),
    /// The frame depends on earlier frames, and no key frame was decoded yet.
    KeyFrameRequired,
    /// The frame has more pixels than [`DecoderConfig::max_frame_pixels`] allows.
    ///
    /// [`DecoderConfig::max_frame_pixels`]: crate::DecoderConfig::max_frame_pixels
    FrameTooLarge {
        /// Width of the frame, in pixels.
        width: u32,
        /// Height of the frame, in pixels.
        height: u32,
    },
    /// There is not enough memory for the frame.
    OutOfMemory,
}

pub(crate) type Result<T> = core::result::Result<T, DecodeError>;

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DecodeError::EmptyPacket => f.write_str("empty packet"),
            DecodeError::Unsupported(message) => write!(f, "unsupported bitstream: {message}"),
            DecodeError::Corrupt(message) => write!(f, "corrupt frame: {message}"),
            DecodeError::KeyFrameRequired => f.write_str("a key frame is required"),
            DecodeError::FrameTooLarge { width, height } => write!(f, "frame too large: {width}x{height}"),
            DecodeError::OutOfMemory => f.write_str("out of memory"),
        }
    }
}

impl std::error::Error for DecodeError {}
