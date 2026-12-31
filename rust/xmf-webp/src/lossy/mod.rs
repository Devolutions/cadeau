//! Compression with loss: a key frame of VP8, and the transparency without loss.

mod alpha;
mod planes;

use planes::Planes;

use crate::error::EncodeError;
use crate::pixels::Input;

/// The quantizer for each quality, which is the one of libwebp for a picture whose parts are all alike.
#[rustfmt::skip]
const QUANTIZERS: [u8; 101] = [
    127, 103, 96, 92, 89, 86, 83, 81, 79, 77, 75, 73, 72, 70, 69, 68,
    66, 65, 64, 63, 62, 61, 60, 59, 58, 57, 56, 55, 54, 53, 52, 51,
    51, 50, 49, 48, 48, 47, 46, 45, 45, 44, 43, 43, 42, 41, 41, 40,
    40, 39, 38, 38, 37, 37, 36, 36, 35, 35, 34, 33, 33, 32, 32, 31,
    31, 30, 30, 29, 29, 28, 28, 28, 27, 27, 26, 26, 24, 23, 22, 21,
    19, 18, 17, 16, 15, 14, 13, 12, 11, 10, 9, 8, 7, 6, 5, 4,
    3, 2, 1, 0, 0,
];

/// The parts of a file.
pub(crate) struct Encoded {
    pub(crate) frame: Vec<u8>,
    /// `None` if the picture is opaque.
    pub(crate) alpha: Option<Vec<u8>>,
}

/// Compresses a picture. `quality` is from 0 to 100.
pub(crate) fn encode(input: &Input<'_>, quality: u8) -> Result<Encoded, EncodeError> {
    let planes = Planes::new(input)?;
    let alpha = match planes.alpha() {
        Some(values) => Some(alpha::encode(values, input.width())?),
        None => None,
    };
    let frame = xmf_vp8::encode_key_frame(&planes.image()?, QUANTIZERS[usize::from(quality)])?;
    Ok(Encoded { frame, alpha })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quantizers_have_the_right_values() {
        for (percents, quantizer) in (0..).zip(QUANTIZERS) {
            let quality = f64::from(percents) / 100.0;
            let quality = if quality < 0.75 {
                quality * (2.0 / 3.0)
            } else {
                2.0 * quality - 1.0
            };
            assert_eq!(quantizer, (127.0 * (1.0 - quality.powf(1.0 / 3.0))) as u8, "{percents}");
        }
    }
}
