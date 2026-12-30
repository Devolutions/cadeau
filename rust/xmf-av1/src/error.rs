use std::{error, fmt};

/// Why a packet cannot be decoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum DecodeError {
    /// The packet is empty.
    EmptyPacket,
    /// The stream needs something that this decoder does not have, such as 12-bit samples.
    Unsupported(&'static str),
    /// The packet is damaged, or it is not AV1.
    Corrupt(&'static str),
    /// The frame needs others that were not decoded. Decoding can start at the next key frame.
    MissingReference,
    /// The frame has more pixels than the limit of the decoder.
    FrameTooLarge {
        /// Width in samples.
        width: u32,
        /// Height in samples.
        height: u32,
    },
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyPacket => f.write_str("the packet is empty"),
            Self::Unsupported(feature) => write!(f, "the stream is not supported: {feature}"),
            Self::Corrupt(reason) => write!(f, "the packet is damaged: {reason}"),
            Self::MissingReference => f.write_str("a reference frame is missing"),
            Self::FrameTooLarge { width, height } => write!(f, "the frame is too large: {width}x{height}"),
        }
    }
}

impl error::Error for DecodeError {}

pub(crate) type Result<T> = std::result::Result<T, DecodeError>;
