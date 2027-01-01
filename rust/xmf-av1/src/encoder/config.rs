//! Settings of the encoder.

use super::error::ConfigError;

/// Settings of an [`Encoder`](crate::Encoder).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct EncoderConfig {
    /// Width of the frames, in pixels, from 1 to 16384.
    pub width: u32,
    /// Height of the frames, in pixels, from 1 to 16384.
    pub height: u32,
    /// Target bitrate, in kbit/s, from 1 to 1,000,000.
    pub bitrate: u32,
    /// Matrix between the colours and the planes, with the values of ITU-T H.273: 1 for BT.709, 2 if it is not known,
    /// 5 or 6 for BT.601. Not 0, which is for planes that hold red, green and blue.
    pub matrix_coefficients: u8,
    /// Whether the samples go from 0 to 255, and not from 16 to 235.
    pub is_full_range: bool,
    /// Number of threads that encode a frame, the calling thread included, from 1 to 64. They only live during
    /// [`Encoder::encode`](crate::Encoder::encode). Frames with few changes use one.
    ///
    /// Several threads need several tiles, which make such frames a little larger. The packets are the same on any
    /// computer, but they are not the same with 1 thread, with 2 or 3, and with more, unless
    /// [`tile_threads`](Self::tile_threads) is set.
    pub threads: usize,
    /// Cuts the frames in tiles for this number of threads, from 1 to 64, and not for [`threads`](Self::threads): then
    /// the packets do not depend on `threads`. `None` by default.
    ///
    /// Only the number of tiles that `threads` needs lets it make the encoder faster. All tiles also help a decoder that
    /// has several threads.
    pub tile_threads: Option<usize>,
    /// The largest quantizer, from 1 to 255: the lowest quality that is accepted, whatever the bitrate. 255 by default,
    /// so that the frames keep the bitrate.
    ///
    /// It is `base_q_idx` of the specification. Without this limit, the encoder never uses less than 90, because better
    /// pictures only make the recordings larger. A smaller limit also allows them, for example to encode a recording
    /// again with little loss: then all frames have this quantizer.
    pub max_quantizer: u8,
}

impl EncoderConfig {
    const MAX_SIDE: u32 = 16384;
    const MAX_THREADS: usize = 64;
    const MAX_BITRATE: u32 = 1_000_000;

    /// Settings for frames of this size: 1000 kbit/s, BT.601, limited range and one thread, without a lowest
    /// quality.
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            bitrate: 1000,
            matrix_coefficients: 6,
            is_full_range: false,
            threads: 1,
            tile_threads: None,
            max_quantizer: u8::MAX,
        }
    }

    pub(super) fn check(&self) -> Result<(), ConfigError> {
        let is_thread_count = |count| (1..=Self::MAX_THREADS).contains(&count);
        let is_side = |side| (1..=Self::MAX_SIDE).contains(&side);
        let checks = [
            (is_side(self.width) && is_side(self.height), "size"),
            ((1..=Self::MAX_BITRATE).contains(&self.bitrate), "bitrate"),
            (self.matrix_coefficients != 0, "matrix coefficients"),
            (is_thread_count(self.threads), "threads"),
            (self.tile_threads.is_none_or(is_thread_count), "tile threads"),
            // 0 is for frames without loss, which are coded in another way.
            (self.max_quantizer != 0, "quantizer"),
        ];
        match checks.into_iter().find(|&(is_valid, _)| !is_valid) {
            Some((_, setting)) => Err(ConfigError::OutOfRange(setting)),
            None => Ok(()),
        }
    }
}
