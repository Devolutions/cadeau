//! Settings of the encoder.

use super::error::ConfigError;
use super::frame::StreamConfig;
use super::quantize::quantizer_to_qindex;
use super::ratecontrol::RateConfig;
use super::speed::Speed;
use crate::frame::{ChromaFormat, ColorRange, ColorSpace};

/// Unit of the timestamps, in seconds: `numerator / denominator`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timebase {
    /// From 1 to 1,000,000,000.
    pub numerator: u32,
    /// From 1 to 1,000,000,000.
    pub denominator: u32,
}

/// Settings of an [`Encoder`].
///
/// The encoder always keeps the bitrate constant, and expects the content of a screen. Its streams are error resilient:
/// losing a frame does not prevent the next ones from being decoded.
///
/// [`Encoder`]: crate::Encoder
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct EncoderConfig {
    /// Width of the frames, in pixels, from 1 to 65535.
    pub width: u32,
    /// Height of the frames, in pixels, from 1 to 65535.
    pub height: u32,
    /// Chroma subsampling of the frames: 4:2:0, or 4:4:4 for sharp colors.
    ///
    /// 4:4:4 streams have profile 1, which few hardware decoders support.
    pub chroma_format: ChromaFormat,
    /// Unit of the timestamps.
    pub timebase: Timebase,
    /// Target bitrate, in kbit/s.
    pub bitrate: u32,
    /// Lowest quantizer, which is the best quality, from 0 to 63.
    pub min_quantizer: u8,
    /// Highest quantizer, which is the worst quality, from the lowest one to 63.
    pub max_quantizer: u8,
    /// Level of the decoder buffer under which the encoder drops frames, in percents. 0 never drops frames.
    pub drop_frame_threshold: u8,
    /// Trade-off between speed and quality.
    pub speed: Speed,
    /// What the samples mean, from [`ColorSpace::Unknown`] to [`ColorSpace::Bt2020`]. The encoder only writes it in the
    /// stream, for the players: it does not convert anything.
    pub color_space: ColorSpace,
    /// Range of the samples. The encoder only writes it in the stream, like the color space.
    pub color_range: ColorRange,
    /// Base-2 logarithm of the number of tile columns, from 0 to 6. The width also limits this number: tiles have 256 to
    /// 4096 pixels.
    ///
    /// Decoders can use one thread for each tile column.
    pub tile_columns_log2: u8,
    /// Number of threads that share the tile columns, from 1 to 64.
    ///
    /// This includes the calling thread. The others only live during [`Encoder::encode`](crate::Encoder::encode). The
    /// estimates that libvpx keeps from one block to the next depend on the number, so the packets do too, a little.
    pub threads: u32,
}

impl EncoderConfig {
    /// The default settings of libvpx for frames of this size, with the slowest speed.
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            chroma_format: ChromaFormat::I420,
            timebase: Timebase {
                numerator: 1,
                denominator: 30,
            },
            bitrate: 256,
            min_quantizer: 0,
            max_quantizer: 63,
            drop_frame_threshold: 0,
            speed: Speed::Four,
            color_space: ColorSpace::Unknown,
            color_range: ColorRange::Studio,
            tile_columns_log2: 6,
            threads: 1,
        }
    }

    fn check(&self) -> Result<(), ConfigError> {
        let is_size = |size| (1..=65535).contains(&size);
        let is_time = |value| (1..=1_000_000_000).contains(&value);
        let checks = [
            (is_size(self.width) && is_size(self.height), "size"),
            (
                is_time(self.timebase.numerator) && is_time(self.timebase.denominator),
                "timebase",
            ),
            (
                self.min_quantizer <= self.max_quantizer && self.max_quantizer <= 63,
                "quantizer range",
            ),
            (self.drop_frame_threshold <= 100, "drop frame threshold"),
            (
                !matches!(self.color_space, ColorSpace::Reserved | ColorSpace::Srgb),
                "color space",
            ),
            (self.tile_columns_log2 <= 6, "tile columns"),
            ((1..=64).contains(&self.threads), "threads"),
        ];
        match checks.into_iter().find(|&(is_valid, _)| !is_valid) {
            Some((_, setting)) => Err(ConfigError::OutOfRange(setting)),
            None => Ok(()),
        }
    }

    /// Checks the settings, and converts them for the frame encoder.
    pub fn to_stream_config(&self) -> Result<StreamConfig, ConfigError> {
        self.check()?;
        let chroma_shift = match self.chroma_format {
            ChromaFormat::I420 => 1,
            ChromaFormat::I444 => 0,
            format => return Err(ConfigError::UnsupportedChromaFormat(format)),
        };
        // Until the first frames tell the true frame rate. A timebase that is too fine says nothing about it.
        let frame_rate = match f64::from(self.timebase.denominator) / f64::from(self.timebase.numerator) {
            rate if rate > 180.0 => 30.0,
            rate => rate,
        };
        let raw_bits = f64::from(self.width) * f64::from(self.height) * 24.0;
        let raw_kilobits = (raw_bits * frame_rate / 1000.0) as u32;
        let (width, height) = (self.width as usize, self.height as usize);
        Ok(StreamConfig {
            chroma_shift,
            rate: RateConfig {
                width,
                height,
                bandwidth: 1000 * i64::from(self.bitrate.min(raw_kilobits)),
                frame_rate,
                best: quantizer_to_qindex(u32::from(self.min_quantizer)),
                worst: quantizer_to_qindex(u32::from(self.max_quantizer)),
                drop_mark: i64::from(self.drop_frame_threshold),
                blocks: (width.div_ceil(16) * height.div_ceil(16)) as i32,
            },
            speed: self.speed,
            color: (self.color_space as u32) << 1 | self.color_range as u32,
            tile_columns_log2: u32::from(self.tile_columns_log2),
            threads: self.threads as usize,
        })
    }
}
