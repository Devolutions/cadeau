//! Settings of the encoder, and their checks.

use super::error::ConfigError;
use super::store::MAX_REFERENCES;

/// Largest frame of the H.264 levels, in macroblocks.
const MAX_FRAME_MACROBLOCKS: i64 = 36_864;
const MAX_SLICES: u32 = 35;
/// A frame with at most this number of macroblocks has a single slice.
const MIN_MACROBLOCKS_FOR_SLICES: u32 = 48;

/// What the frames show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Content {
    /// Frames of a camera, or of a film.
    Camera,
    /// Frames of a computer screen: the encoder looks for areas that did not change or that were scrolled.
    Screen,
}

/// How the encoder chooses the quality of the frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RateControl {
    /// Every frame has the quantizer [`EncoderConfig::quantizer`].
    Constant,
    /// Keeps the quality, near the target bitrate.
    Quality,
    /// Keeps the target bitrate.
    Bitrate,
    /// Keeps the target bitrate, according to the times of the frames instead of the frame rate.
    Timestamp,
}

/// Time that the encoder spends to find smaller encodings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Complexity {
    /// Fastest.
    Low,
    /// Between the two others.
    Medium,
    /// Smallest output.
    High,
}

/// How the syntax elements are coded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntropyCoding {
    /// Variable length codes. The stream has the Baseline profile, that every player supports.
    Cavlc,
    /// Arithmetic coding: smaller, but slower. The stream has the High profile.
    Cabac,
}

/// Colors of the samples, written in the stream for the player.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColorDescription {
    /// Whether the samples use the full range from 0 to 255.
    pub full_range: bool,
    /// Color primaries, as numbered by H.264 and by ITU-T H.273.
    pub primaries: u8,
    /// Transfer characteristics, as numbered by H.264 and by ITU-T H.273.
    pub transfer: u8,
    /// Matrix coefficients, as numbered by H.264 and by ITU-T H.273.
    pub matrix: u8,
}

/// Settings of an [`Encoder`].
///
/// [`Encoder`]: crate::Encoder
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct EncoderConfig {
    /// Width of the frames, in pixels. An odd width loses its last column.
    pub width: u32,
    /// Height of the frames, in pixels. An odd height loses its last row.
    pub height: u32,
    /// What the frames show.
    pub content: Content,
    /// Number of frames per second, from 1 to 60.
    pub frame_rate: f32,
    /// How the quality is chosen.
    pub rate_control: RateControl,
    /// Target number of bits per second.
    pub bitrate: u32,
    /// Largest number of bits per second, or `None` for the limit of the level.
    pub max_bitrate: Option<u32>,
    /// Quantizer for [`RateControl::Constant`], from 0 (best) to 51.
    pub quantizer: u8,
    /// Lowest quantizer for the other rate controls, or `None` for the usual one of the content.
    pub min_quantizer: Option<u8>,
    /// Highest quantizer for the other rate controls, or `None` for the usual one of the content.
    pub max_quantizer: Option<u8>,
    /// Whether the rate control may skip frames.
    pub skip_frames: bool,
    /// Speed against size.
    pub complexity: Complexity,
    /// Entropy coding, which also selects the profile.
    pub entropy_coding: EntropyCoding,
    /// Largest number of frames between two key frames, or 0 to only write them when they are needed.
    pub key_frame_interval: u32,
    /// Whether to write a key frame when the scene changes. It is always so for [`Content::Screen`], except with
    /// [`EncoderConfig::long_term_references`].
    pub detect_scene_changes: bool,
    /// Whether to keep older frames as references, for [`Content::Screen`]. The return to an earlier window is then
    /// small, and a new scene does not need a key frame. The other contents ignore this.
    pub long_term_references: bool,
    /// Number of slices of a frame, which can be encoded and decoded at the same time.
    pub slices: u32,
    /// Largest number of threads. Each one encodes whole slices. With more than one thread and more than one slice, the
    /// edges between the slices are not filtered.
    pub threads: u32,
    /// Whether to filter the edges of the blocks.
    pub deblocking: bool,
    /// Colors of the samples, or `None` to not write them.
    pub color: Option<ColorDescription>,
    /// Whether the last column and row are repeated to complete the last macroblocks, when a size is not a multiple of 16.
    /// Decoders do not show these samples. Otherwise they are black, as in openh264, which can change the colors next to them.
    pub repeat_edges: bool,
}

impl EncoderConfig {
    /// Default settings for frames of this size.
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            content: Content::Screen,
            frame_rate: 30.0,
            rate_control: RateControl::Quality,
            bitrate: 2_000_000,
            max_bitrate: None,
            quantizer: 26,
            min_quantizer: None,
            max_quantizer: None,
            skip_frames: false,
            complexity: Complexity::Low,
            entropy_coding: EntropyCoding::Cavlc,
            key_frame_interval: 0,
            detect_scene_changes: true,
            long_term_references: false,
            slices: 1,
            threads: 1,
            deblocking: true,
            color: None,
            repeat_edges: false,
        }
    }
}

/// Limits of a level.
struct Level {
    /// Ten times the number of the level, or 9 for level 1b.
    idc: u8,
    macroblocks_per_second: u32,
    frame_macroblocks: u32,
    buffer_macroblocks: u32,
    /// In thousands of bits per second.
    max_bitrate: u32,
    /// Largest part of the vertical motion vectors, in quarters of a sample.
    max_vertical_mv: i32,
}

const fn level(
    idc: u8,
    macroblocks_per_second: u32,
    frame_macroblocks: u32,
    buffer_macroblocks: u32,
    max_bitrate: u32,
    vertical_mv: i32,
) -> Level {
    Level {
        idc,
        macroblocks_per_second,
        frame_macroblocks,
        buffer_macroblocks,
        max_bitrate,
        max_vertical_mv: vertical_mv - 1,
    }
}

const LEVELS: [Level; 17] = [
    level(10, 1485, 99, 396, 64, 256),
    level(9, 1485, 99, 396, 128, 256),
    level(11, 3000, 396, 900, 192, 512),
    level(12, 6000, 396, 2376, 384, 512),
    level(13, 11_880, 396, 2376, 768, 512),
    level(20, 11_880, 396, 2376, 2000, 512),
    level(21, 19_800, 792, 4752, 4000, 1024),
    level(22, 20_250, 1620, 8100, 4000, 1024),
    level(30, 40_500, 1620, 8100, 10_000, 1024),
    level(31, 108_000, 3600, 18_000, 14_000, 2048),
    level(32, 216_000, 5120, 20_480, 20_000, 2048),
    level(40, 245_760, 8192, 32_768, 20_000, 2048),
    level(41, 245_760, 8192, 32_768, 50_000, 2048),
    level(42, 522_240, 8704, 34_816, 50_000, 2048),
    level(50, 589_824, 22_080, 110_400, 135_000, 2048),
    level(51, 983_040, 36_864, 184_320, 240_000, 2048),
    level(52, 2_073_600, 36_864, 184_320, 240_000, 2048),
];

/// Longest motion vectors, in samples.
const MAX_SCREEN_MV: i32 = 504;
const MAX_VIDEO_MV: i32 = 64;

/// Bits per second for each unit of [`Level::max_bitrate`].
const BITRATE_UNIT: i32 = 1200;

/// Checked settings, in the form that the encoder uses.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Params {
    pub(super) screen: bool,
    /// Size of the frames, rounded down to an even number.
    pub(super) actual_width: usize,
    pub(super) actual_height: usize,
    pub(super) mb_width: usize,
    pub(super) mb_height: usize,
    pub(super) frame_rate: f32,
    pub(super) rate_control: RateControl,
    pub(super) bitrate: i32,
    pub(super) max_bitrate: i32,
    pub(super) quantizer: i32,
    pub(super) min_quantizer: i32,
    pub(super) max_quantizer: i32,
    pub(super) skip_frames: bool,
    pub(super) complexity: Complexity,
    pub(super) cabac: bool,
    pub(super) profile: Profile,
    pub(super) key_frame_interval: u32,
    pub(super) detect_scene_changes: bool,
    pub(super) detect_background: bool,
    /// Number of long term references, or 0 when they are not used.
    pub(super) long_term_count: usize,
    /// Number of reference frames in the stream.
    pub(super) reference_count: usize,
    /// Whether some numbers of frames can be missing.
    pub(super) has_gaps: bool,
    pub(super) level_idc: u8,
    /// Whether the stream is of level 1b, which `level_idc` does not tell.
    pub(super) level_1b: bool,
    /// Longest motion vector, in samples.
    pub(super) mv_limit: i32,
    /// Number of macroblocks of each slice.
    pub(super) slice_sizes: Vec<usize>,
    pub(super) threads: usize,
    pub(super) deblocking: Deblocking,
    pub(super) color: Option<ColorDescription>,
}

/// What the decoder needs to support.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Profile {
    /// Constrained Baseline.
    Baseline,
    Main,
    /// Constrained High.
    High,
}

/// Which edges of the macroblocks are filtered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Deblocking {
    None,
    /// All of them.
    Frame,
    /// All except those between two slices, so that the slices do not depend on each other.
    Slices,
}

impl Params {
    pub(super) fn mb_count(&self) -> usize {
        self.mb_width * self.mb_height
    }

    pub(super) fn new(config: &EncoderConfig) -> Result<Self, ConfigError> {
        let screen = config.content == Content::Screen;
        let (width, height) = (i64::from(config.width), i64::from(config.height));
        if width < 16 || height < 16 {
            return Err(ConfigError::Size);
        }
        let (mb_width, mb_height) = ((width + 15) / 16, (height + 15) / 16);
        if mb_width
            .checked_mul(mb_height)
            .map_or(true, |count| count > MAX_FRAME_MACROBLOCKS)
        {
            return Err(ConfigError::Size);
        }
        let mb_count = (mb_width * mb_height) as u32;

        if !config.frame_rate.is_finite() || config.frame_rate <= 0.0 {
            return Err(ConfigError::FrameRate);
        }
        let frame_rate = config.frame_rate.clamp(1.0, 60.0);

        if config.quantizer > 51 {
            return Err(ConfigError::Quantizer);
        }
        let constant = config.rate_control == RateControl::Constant;
        let top = &LEVELS[LEVELS.len() - 1];
        let top_bitrate = top.max_bitrate as i32 * BITRATE_UNIT;
        let bitrate = i32::try_from(config.bitrate).map_err(|_| ConfigError::Bitrate)?;
        let mut max_bitrate = match config.max_bitrate {
            Some(value) if i64::from(value) <= i64::from(top_bitrate) && value > 0 => value as i32,
            _ => top_bitrate,
        };
        if constant {
            max_bitrate = max_bitrate.max(bitrate);
        } else if bitrate <= 0 || (bitrate as f32) < frame_rate || max_bitrate < bitrate {
            return Err(ConfigError::Bitrate);
        }

        let (min_default, max_default) = if screen { (26, 35) } else { (12, 42) };
        let (min_quantizer, max_quantizer) = match (config.min_quantizer, config.max_quantizer) {
            _ if constant => (0, 51),
            (None, None) => (min_default, max_default),
            (min, max) => {
                let min = min.map_or(min_default, i32::from).clamp(12, 51);
                (min, max.map_or(max_default, i32::from).clamp(min, 51))
            }
        };

        let long_term_count = if config.long_term_references && screen {
            MAX_REFERENCES
        } else {
            0
        };
        let reference_count = if config.key_frame_interval == 1 {
            1
        } else {
            1 + long_term_count
        };

        let cabac = config.entropy_coding == EntropyCoding::Cabac;
        let level = LEVELS
            .iter()
            .find(|level| {
                let side = level.frame_macroblocks << 3;
                level.macroblocks_per_second >= (mb_count as f32 * frame_rate) as u32
                    && level.frame_macroblocks >= mb_count
                    && i64::from(side) >= mb_width * mb_width
                    && i64::from(side) >= mb_height * mb_height
                    && level.buffer_macroblocks >= reference_count as u32 * mb_count
                    && (bitrate == 0 || level.max_bitrate as i32 * BITRATE_UNIT >= bitrate)
            })
            .unwrap_or(&LEVELS[15]);
        let level_1b = level.idc == 9 && !cabac;

        let slice_sizes = slice_sizes(config.slices, mb_width as usize, mb_height as usize, constant)?;
        let threads = slice_sizes.len().min(config.threads.max(1) as usize);

        Ok(Self {
            screen,
            actual_width: config.width as usize & !1,
            actual_height: config.height as usize & !1,
            mb_width: mb_width as usize,
            mb_height: mb_height as usize,
            frame_rate,
            rate_control: config.rate_control,
            bitrate,
            max_bitrate,
            quantizer: i32::from(config.quantizer),
            min_quantizer,
            max_quantizer,
            skip_frames: config.skip_frames,
            complexity: config.complexity,
            cabac,
            profile: if cabac { Profile::High } else { Profile::Baseline },
            key_frame_interval: config.key_frame_interval,
            detect_scene_changes: screen || config.detect_scene_changes,
            detect_background: !screen,
            long_term_count,
            reference_count,
            has_gaps: reference_count != 1,
            level_idc: if level_1b { 11 } else { level.idc },
            level_1b,
            mv_limit: (level.max_vertical_mv >> 2).min(if screen { MAX_SCREEN_MV } else { MAX_VIDEO_MV }),
            slice_sizes,
            threads,
            deblocking: match config.deblocking {
                false => Deblocking::None,
                true if threads > 1 => Deblocking::Slices,
                true => Deblocking::Frame,
            },
            color: config.color,
        })
    }
}

/// Number of macroblock rows that share a quantizer in the rate control, when it is allowed to vary the most.
pub(super) fn rate_control_rows(mb_width: usize) -> usize {
    if mb_width <= 30 {
        2
    } else {
        4
    }
}

/// Shares the macroblocks between the slices. With rate control, a slice has whole groups of rows.
fn slice_sizes(slices: u32, mb_width: usize, mb_height: usize, constant: bool) -> Result<Vec<usize>, ConfigError> {
    let mb_count = mb_width * mb_height;
    if slices <= 1 || mb_count <= MIN_MACROBLOCKS_FOR_SLICES as usize {
        return Ok(vec![mb_count]);
    }
    let mut slices = slices.min(MAX_SLICES) as usize;
    if constant {
        let size = mb_count / slices;
        if size == 0 {
            return Ok(vec![mb_count]);
        }
        let mut sizes = vec![size; slices];
        sizes[slices - 1] = mb_count - size * (slices - 1);
        return Ok(sizes);
    }

    let group = mb_width * rate_control_rows(mb_width);
    while mb_count < group * slices {
        slices = (slices - 1) & !1;
        if slices < 2 {
            return Err(ConfigError::Slices);
        }
    }
    let wanted = (100 * (mb_count / slices) + group * 50) / (group * 100) * group;
    let mut left = mb_count;
    let mut sizes = Vec::with_capacity(slices);
    for index in 0..slices - 1 {
        let largest = left - (slices - index - 1) * group;
        let size = if wanted < group {
            group
        } else if wanted > largest {
            largest / group * group
        } else {
            wanted
        };
        if size == 0 || size >= left {
            return Err(ConfigError::Slices);
        }
        left -= size;
        sizes.push(size);
    }
    if left < group {
        return Err(ConfigError::Slices);
    }
    sizes.push(left);
    Ok(sizes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chooses_the_level() {
        let params = Params::new(&EncoderConfig::new(1920, 1080)).expect("valid settings");
        assert_eq!(params.level_idc, 40);
        assert_eq!((params.mb_width, params.mb_height), (120, 68));
        let mut config = EncoderConfig::new(176, 144);
        config.frame_rate = 15.0;
        config.bitrate = 100_000;
        let params = Params::new(&config).expect("valid settings");
        assert_eq!((params.level_idc, params.level_1b), (11, true));
    }

    #[test]
    fn refuses_bad_settings() {
        for (width, height) in [(0, 0), (15, 100), (100, 15), (u32::MAX, u32::MAX), (100_000, 1000)] {
            assert_eq!(Params::new(&EncoderConfig::new(width, height)), Err(ConfigError::Size));
        }
        let mut config = EncoderConfig::new(64, 64);
        config.frame_rate = f32::NAN;
        assert_eq!(Params::new(&config), Err(ConfigError::FrameRate));
        config.frame_rate = 30.0;
        config.bitrate = 0;
        assert_eq!(Params::new(&config), Err(ConfigError::Bitrate));
    }

    #[test]
    fn shares_the_macroblocks() {
        for slices in 1..40 {
            for constant in [false, true] {
                if let Ok(sizes) = slice_sizes(slices, 120, 68, constant) {
                    assert_eq!(sizes.iter().sum::<usize>(), 120 * 68);
                    assert!(sizes.iter().all(|size| *size > 0));
                }
            }
        }
    }
}
