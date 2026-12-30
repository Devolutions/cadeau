//! What a WebM file can tell about VP9: the codec private data.
//!
//! This follows the VP9 bitstream specification, and "VP9 Codec Feature Metadata" in the WebM container guidelines. It is
//! not part of libwebm.

use crate::bits::Bits;
use crate::header::Dimensions;

/// Features of the codec private data. Each one is stored as its ID, its length and its value.
mod feature {
    pub(super) const PROFILE: u8 = 1;
    pub(super) const LEVEL: u8 = 2;
    pub(super) const BIT_DEPTH: u8 = 3;
    pub(super) const CHROMA_SUBSAMPLING: u8 = 4;
}

/// Limits of a level.
struct Level {
    /// Ten times the number of the level.
    code: u8,
    /// Luma samples per second.
    max_sample_rate: u64,
    /// Luma samples per frame.
    max_samples: u64,
    /// Width and height.
    max_side: u32,
}

const fn level(code: u8, max_sample_rate: u64, max_samples: u64, max_side: u32) -> Level {
    Level {
        code,
        max_sample_rate,
        max_samples,
        max_side,
    }
}

const LEVELS: [Level; 14] = [
    level(10, 829_440, 36_864, 512),
    level(11, 2_764_800, 73_728, 768),
    level(20, 4_608_000, 122_880, 960),
    level(21, 9_216_000, 245_760, 1_344),
    level(30, 20_736_000, 552_960, 2_048),
    level(31, 36_864_000, 983_040, 2_752),
    level(40, 83_558_400, 2_228_224, 4_160),
    level(41, 160_432_128, 2_228_224, 4_160),
    level(50, 311_951_360, 8_912_896, 8_384),
    level(51, 588_251_136, 8_912_896, 8_384),
    level(52, 1_176_502_272, 8_912_896, 8_384),
    level(60, 1_176_502_272, 35_651_584, 16_832),
    level(61, 2_353_004_544, 35_651_584, 16_832),
    level(62, 4_706_009_088, 35_651_584, 16_832),
];

/// Settings of a VP9 stream, as its track describes them.
///
/// Players do not need them, but some use them to know early whether they can decode the stream.
///
/// # Examples
///
/// ```
/// use xmf_webm::{Track, Vp9Config};
///
/// // What an encoder returns for the first frame. Only its start is needed.
/// let packet = [0x82, 0x49, 0x83, 0x42, 0, 0x27, 0xF0, 0x16, 0x76, 0x06];
/// let config = Vp9Config::from_packet(&packet).expect("the packet is a key frame");
/// let track = Track::vp9(&config.with_frame_rate(30.0));
/// assert!(track.is_video());
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Vp9Config {
    size: Dimensions,
    profile: u8,
    bit_depth: u8,
    /// Value of the feature. Absent when it has no value for the format.
    chroma_subsampling: Option<u8>,
    level: Option<u8>,
}

impl Vp9Config {
    /// Reads the settings from a packet that starts with a key frame, such as the first one of a stream.
    ///
    /// The result is `None` when the packet is damaged, or when it does not start with a key frame.
    #[must_use]
    pub fn from_packet(packet: &[u8]) -> Option<Self> {
        const FRAME_MARKER: u32 = 2;
        const SYNC_CODE: u32 = 0x49_8342;

        let mut bits = Bits::new(packet);
        if bits.read(2)? != FRAME_MARKER {
            return None;
        }
        let profile = bits.byte(1)? | bits.byte(1)? << 1;
        let has_reserved_bit = profile == 3 && bits.flag()?;
        let shows_existing_frame = bits.flag()?;
        let is_inter_frame = bits.flag()?;
        if has_reserved_bit || shows_existing_frame || is_inter_frame {
            return None;
        }
        bits.skip(2)?; // show_frame, error_resilient_mode
        if bits.read(24)? != SYNC_CODE {
            return None;
        }
        let (bit_depth, chroma_subsampling) = read_sample_format(&mut bits, profile)?;
        let size = Dimensions {
            width: bits.read(16)? + 1,
            height: bits.read(16)? + 1,
        };
        Some(Self {
            size,
            profile,
            bit_depth,
            chroma_subsampling,
            level: None,
        })
    }

    /// Adds the level, which tells how fast a decoder must be.
    ///
    /// This is the lowest level that allows the size of the frames, at up to `frames_per_second`. The bit rate is not
    /// checked. There is no level when the frames are too large or too fast for all of them.
    #[must_use]
    pub fn with_frame_rate(mut self, frames_per_second: f64) -> Self {
        let Dimensions { width, height } = self.size;
        let samples = u64::from(width) * u64::from(height);
        #[allow(clippy::cast_precision_loss)] // Both are far below 2^53.
        let is_fast_enough = |level: &Level| samples as f64 * frames_per_second <= level.max_sample_rate as f64;
        self.level = LEVELS
            .iter()
            .find(|level| samples <= level.max_samples && width.max(height) <= level.max_side && is_fast_enough(level))
            .map(|level| level.code);
        self
    }

    /// Reads the codec private data of a track. The size is not in it.
    pub(crate) fn from_codec_private(mut data: &[u8], size: Dimensions) -> Option<Self> {
        let mut config = Self {
            size,
            profile: 0,
            bit_depth: 8,
            chroma_subsampling: None,
            level: None,
        };
        let mut has_profile = false;
        while let [id, len, rest @ ..] = data {
            let value = rest.get(..usize::from(*len))?;
            data = &rest[value.len()..];
            match (*id, value) {
                (feature::PROFILE, [profile]) => {
                    config.profile = *profile;
                    has_profile = true;
                }
                (feature::LEVEL, [level]) => config.level = Some(*level),
                (feature::BIT_DEPTH, [depth]) => config.bit_depth = *depth,
                (feature::CHROMA_SUBSAMPLING, [subsampling]) => config.chroma_subsampling = Some(*subsampling),
                _ => {}
            }
        }
        has_profile.then_some(config)
    }

    /// Returns whether the samples of two streams have the same format, as far as this is known.
    pub(crate) fn has_same_format(&self, other: &Self) -> bool {
        // Both positions of the samples of 4:2:0 are the same for a decoder.
        let subsampling = |config: &Self| config.chroma_subsampling.map(|value| value.max(1));
        let is_subsampling_same = match (subsampling(self), subsampling(other)) {
            (Some(first), Some(second)) => first == second,
            _ => true,
        };
        self.profile == other.profile && self.bit_depth == other.bit_depth && is_subsampling_same
    }

    /// Changes the level so that a decoder of this level can also decode `other`. It is unknown if one of them is.
    pub(crate) fn include_level_of(&mut self, other: &Self) {
        self.level = self.level.zip(other.level).map(|(first, second)| first.max(second));
    }

    /// Returns the size of the first frame.
    #[must_use]
    pub fn size(&self) -> Dimensions {
        self.size
    }

    /// Returns the codec private data of the track: the profile, the level if it is known, the bit depth and the chroma
    /// subsampling.
    #[must_use]
    pub fn codec_private(&self) -> Vec<u8> {
        [
            (feature::PROFILE, Some(self.profile)),
            (feature::LEVEL, self.level),
            (feature::BIT_DEPTH, Some(self.bit_depth)),
            (feature::CHROMA_SUBSAMPLING, self.chroma_subsampling),
        ]
        .into_iter()
        .filter_map(|(id, value)| Some([id, 1, value?]))
        .flatten()
        .collect()
    }
}

/// Follows `color_config` of the specification. Returns the bit depth and the value of the chroma subsampling feature.
fn read_sample_format(bits: &mut Bits<'_>, profile: u8) -> Option<(u8, Option<u8>)> {
    const RGB: u32 = 7;
    // The frames do not tell where the chroma samples are. FFmpeg also uses this value then, rather than 0.
    const YUV420: u8 = 1;
    const YUV422: u8 = 2;
    const YUV444: u8 = 3;

    let bit_depth = match profile {
        0 | 1 => 8,
        _ if bits.flag()? => 12,
        _ => 10,
    };
    let has_other_subsampling = profile == 1 || profile == 3;
    let is_rgb = bits.read(3)? == RGB;
    let subsampling = if is_rgb {
        if !has_other_subsampling {
            return None;
        }
        (false, false)
    } else {
        bits.skip(1)?; // color_range
        if has_other_subsampling {
            (bits.flag()?, bits.flag()?)
        } else {
            (true, true)
        }
    };
    if has_other_subsampling {
        bits.skip(1)?; // reserved_zero
    }
    let chroma_subsampling = match subsampling {
        (true, true) => Some(YUV420),
        (true, false) => Some(YUV422),
        (false, false) => Some(YUV444),
        (false, true) => None, // The guidelines have no value for 4:4:0.
    };
    Some((bit_depth, chroma_subsampling))
}
