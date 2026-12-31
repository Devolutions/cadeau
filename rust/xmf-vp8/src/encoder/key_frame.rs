//! Encoding of a single picture.

use crate::encoder::config::EncoderConfig;
use crate::encoder::error::EncodeError;
use crate::encoder::frame_encoder::{FrameEncoder, FrameRequest};
use crate::encoder::speed::MIN_SPEED;
use crate::encoder::{FrameFlags, Image};

/// Encodes a picture as a key frame.
///
/// `q_index` is the quantizer in the stream, from 0, which is the best quality, to 127. This takes less memory than an
/// [`Encoder`](crate::Encoder), and gives the best quality of its speeds.
///
/// # Errors
///
/// Returns an error if the width or the height is more than 16383, if the quantizer is out of range, or if there is not
/// enough memory. [`EncodeError::TooManyModeBits`] is only possible close to the largest size.
pub fn encode_key_frame(image: &Image<'_>, q_index: u8) -> Result<Vec<u8>, EncodeError> {
    let config = EncoderConfig::new(image.width(), image.height());
    if config.check().is_err() {
        return Err(EncodeError::WrongSize);
    }
    if q_index > 127 {
        return Err(EncodeError::QuantizerOutOfRange);
    }
    let mut encoder = FrameEncoder::for_key_frame(&config, q_index).ok_or(EncodeError::OutOfMemory)?;
    let request = FrameRequest {
        image,
        flags: FrameFlags::default(),
        framerate: 30.0,
    };
    let mut packet = Vec::new();
    // Without a target bitrate to respect, the frame is never dropped.
    encoder.encode(&config, request, &mut packet, |_| MIN_SPEED)?;
    Ok(packet)
}
