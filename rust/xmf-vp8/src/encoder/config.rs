//! Settings of the encoder.

use crate::encoder::ConfigError;

/// Unit of the timestamps, in seconds: `numerator / denominator`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timebase {
    /// From 1 to 1,000,000,000.
    pub numerator: u32,
    /// From 1 to 1,000,000,000.
    pub denominator: u32,
}

/// How the encoder respects the bitrate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum RateControlMode {
    /// The size of the frames varies with their content. The bitrate is an average.
    #[default]
    Vbr,
    /// The size of the frames stays close to the average, as streaming requires.
    Cbr,
}

/// Trade-off between speed and quality.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Speed {
    /// The encoder measures its speed, and adapts to encode in real time.
    ///
    /// The value, from 0 to 16, is the share of the time to leave to the rest of the program, in sixteenths. The output
    /// depends on how fast the computer is.
    Automatic(u8),
    /// From 4 to 16. A higher speed gives a lower quality.
    Fixed(u8),
}

/// Whether the frames are those of a screen instead of a camera.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum ScreenContent {
    /// The content is natural video.
    #[default]
    Off,
    /// The content is a screen.
    On,
    /// The content is a screen, and frames that are much larger than what the bitrate allows are dropped.
    LimitOvershoot,
}

impl ScreenContent {
    pub(crate) fn limits_overshoot(self) -> bool {
        self == ScreenContent::LimitOvershoot
    }
}

/// Settings of an [`Encoder`].
///
/// [`Encoder`]: crate::Encoder
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct EncoderConfig {
    /// Width of the frames, in pixels, from 1 to 16383.
    pub width: u32,
    /// Height of the frames, in pixels, from 1 to 16383.
    pub height: u32,
    /// Unit of the timestamps.
    pub timebase: Timebase,
    /// Target bitrate, in kbit/s. 0 drops all frames.
    pub bitrate: u32,
    /// How to respect the bitrate.
    pub rate_control: RateControlMode,
    /// Lowest quantizer, which is the best quality, from 0 to 63.
    pub min_quantizer: u8,
    /// Highest quantizer, which is the worst quality, from the lowest one to 63.
    pub max_quantizer: u8,
    /// Level of the decoder buffer under which the encoder drops frames, in percents. 0 never drops frames.
    pub drop_frame_threshold: u8,
    /// Longest distance between key frames, in frames. 0 disables automatic key frames.
    pub max_key_frame_interval: u32,
    /// Trade-off between speed and quality.
    pub speed: Speed,
    /// Whether the frames are those of a screen.
    pub screen_content: ScreenContent,
    /// Difference under which macroblocks are not updated. 0 lets the encoder decide.
    pub static_threshold: u32,
    /// Largest number of threads. More than 8 count as 8, and 0 as 1. Small frames use fewer.
    ///
    /// The packets do not depend on it, except with [`Speed::Automatic`], which measures the time.
    pub threads: u32,
}

impl EncoderConfig {
    /// The default settings of libvpx in real-time mode, for frames of this size.
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            timebase: Timebase {
                numerator: 1,
                denominator: 30,
            },
            bitrate: 256,
            rate_control: RateControlMode::Vbr,
            min_quantizer: 4,
            max_quantizer: 63,
            drop_frame_threshold: 0,
            max_key_frame_interval: 128,
            speed: Speed::Automatic(0),
            screen_content: ScreenContent::Off,
            static_threshold: 0,
            threads: 1,
        }
    }

    pub(crate) fn check(&self) -> Result<(), ConfigError> {
        let is_size = |size| (1..=16383).contains(&size);
        let is_time = |value| (1..=1_000_000_000).contains(&value);
        let is_speed = match self.speed {
            Speed::Automatic(share) => share <= 16,
            Speed::Fixed(speed) => (4..=16).contains(&speed),
        };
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
            (is_speed, "speed"),
        ];
        match checks.into_iter().find(|&(is_valid, _)| !is_valid) {
            Some((_, setting)) => Err(ConfigError::OutOfRange(setting)),
            None => Ok(()),
        }
    }
}
