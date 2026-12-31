//! VP9: packets are frames or superframes, as encoders return them.
//!
//! This follows the VP9 bitstream specification, and "VP Codec ISO Media File Format Binding".

use crate::bits::Bits;
use crate::{Colour, Size, UNSPECIFIED};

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

/// Returns ten times the lowest level that allows pictures of a size, at up to `frames_per_second`.
///
/// The bit rate is not checked. Returns `None` when the pictures are too large or too fast for all the levels.
#[must_use]
pub fn level_of(size: Size, frames_per_second: u32) -> Option<u8> {
    let samples = u64::from(size.width) * u64::from(size.height);
    let sample_rate = samples.saturating_mul(frames_per_second.into());
    let is_allowed = |level: &&Level| {
        samples <= level.max_samples
            && sample_rate <= level.max_sample_rate
            && size.width.max(size.height) <= level.max_side
    };
    LEVELS.iter().find(is_allowed).map(|level| level.code)
}

/// How many luma samples share the chroma ones. The numbers are those that files have.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Subsampling {
    /// 4:2:0. Frames do not tell where the chroma samples are: this is at the place of a luma sample.
    Yuv420 = 1,
    /// 4:2:2.
    Yuv422 = 2,
    /// 4:4:4.
    Yuv444 = 3,
}

/// What a key frame tells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct KeyFrame {
    /// Profile: 0 to 3.
    pub profile: u8,
    /// Size of the picture.
    pub size: Size,
    /// Number of bits of each sample: 8, 10 or 12.
    pub bit_depth: u8,
    /// Format of the samples. Absent for 4:4:0, for which files have no value.
    pub subsampling: Option<Subsampling>,
    /// Meaning of the samples. The stream only tells the matrix and the range.
    pub colour: Colour,
}

impl KeyFrame {
    /// Reads a packet that starts with a key frame. Returns `None` for the other ones.
    #[must_use]
    pub fn parse(packet: &[u8]) -> Option<Self> {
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
        let (bit_depth, subsampling, colour) = read_sample_format(&mut bits, profile)?;
        let size = Size {
            width: bits.read(16)? + 1,
            height: bits.read(16)? + 1,
        };
        Some(Self {
            profile,
            size,
            bit_depth,
            subsampling,
            colour,
        })
    }
}

/// Follows `color_config` of the specification.
fn read_sample_format(bits: &mut Bits<'_>, profile: u8) -> Option<(u8, Option<Subsampling>, Colour)> {
    const RGB: u32 = 7;
    /// Matrix for each value of the stream, with the numbers of H.273.
    const MATRICES: [u8; 8] = [UNSPECIFIED, 6, 1, 6, 7, 9, UNSPECIFIED, 0];

    let bit_depth = match profile {
        0 | 1 => 8,
        _ if bits.flag()? => 12,
        _ => 10,
    };
    let has_other_subsampling = profile == 1 || profile == 3;
    let color_space = bits.read(3)?;
    let is_rgb = color_space == RGB;
    let (is_full_range, subsampling) = if is_rgb {
        if !has_other_subsampling {
            return None;
        }
        (true, (false, false))
    } else {
        let is_full_range = bits.flag()?;
        let subsampling = if has_other_subsampling {
            (bits.flag()?, bits.flag()?)
        } else {
            (true, true)
        };
        (is_full_range, subsampling)
    };
    if has_other_subsampling {
        bits.skip(1)?; // reserved_zero
    }
    let subsampling = match subsampling {
        (true, true) => Some(Subsampling::Yuv420),
        (true, false) => Some(Subsampling::Yuv422),
        (false, false) => Some(Subsampling::Yuv444),
        (false, true) => None,
    };
    let colour = Colour {
        primaries: UNSPECIFIED,
        transfer: UNSPECIFIED,
        matrix: MATRICES[usize::try_from(color_space).ok()?],
        is_full_range,
    };
    Some((bit_depth, subsampling, colour))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_frames_are_described() {
        // What an encoder returns for the first frame, 640x360 pixels.
        let packet = [0x82, 0x49, 0x83, 0x42, 0, 0x27, 0xF0, 0x16, 0x76, 0x06];
        let frame = KeyFrame::parse(&packet).expect("a key frame");
        let size = Size {
            width: 640,
            height: 360,
        };
        assert_eq!((frame.profile, frame.size, frame.bit_depth), (0, size, 8));
        assert_eq!(frame.subsampling, Some(Subsampling::Yuv420));
        assert_eq!((frame.colour.matrix, frame.colour.is_full_range), (2, false));
        for len in 0..9 {
            assert_eq!(KeyFrame::parse(&packet[..len]), None);
        }
        assert_eq!(KeyFrame::parse(&[&[0x86], &packet[1..]].concat()), None, "inter frame");
        // BT.709 and full range.
        let packet = [0x82, 0x49, 0x83, 0x42, 0x50, 0x27, 0xF0, 0x16, 0x76, 0x06];
        let colour = KeyFrame::parse(&packet).expect("a key frame").colour;
        assert_eq!((colour.matrix, colour.is_full_range), (1, true));
    }

    #[test]
    fn levels_depend_on_the_size_and_the_rate() {
        let level = |width, height, rate| level_of(Size { width, height }, rate);
        assert_eq!(level(256, 144, 15), Some(10));
        assert_eq!(level(1920, 1080, 30), Some(40));
        assert_eq!(level(1920, 1080, 60), Some(41));
        assert_eq!(level(3840, 2160, 60), Some(51));
        assert_eq!(level(16_832, 100, 30), Some(60));
        assert_eq!(level(16_833, 100, 30), None);
        assert_eq!(level(u32::MAX, u32::MAX, u32::MAX), None);
    }
}
