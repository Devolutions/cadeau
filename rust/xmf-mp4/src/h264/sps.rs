//! Reads the sequence parameter sets of H.264.

use crate::header::Dimensions;

/// Profiles whose parameter sets describe the format of the samples.
const HIGH_PROFILES: [u8; 13] = [100, 110, 122, 244, 44, 83, 86, 118, 128, 138, 139, 134, 135];

const MONOCHROME: u32 = 0;
const YUV_420: u32 = 1;
const YUV_444: u32 = 3;

/// What a file needs from a sequence parameter set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Sps {
    pub(super) id: u32,
    pub(super) profile: u8,
    /// Size of the visible part of the pictures.
    pub(super) size: Dimensions,
    pub(super) chroma_format: u32,
    pub(super) luma_depth: u32,
    pub(super) chroma_depth: u32,
}

impl Sps {
    /// Parses a NAL unit. Returns `None` when it is invalid.
    pub(super) fn parse(unit: &[u8]) -> Option<Self> {
        let mut bits = BitReader::new(unit.get(1..)?);
        let profile = u8::try_from(bits.read(8)?).ok()?;
        bits.read(16)?; // Constraints and level.
        let id = bits.exp_golomb()?;

        let mut chroma_format = YUV_420;
        let mut has_separate_planes = false;
        let mut luma_depth = 8;
        let mut chroma_depth = 8;
        if HIGH_PROFILES.contains(&profile) {
            chroma_format = bits.exp_golomb()?;
            if chroma_format == YUV_444 {
                has_separate_planes = bits.flag()?;
            }
            luma_depth = bits.exp_golomb()?.checked_add(8)?;
            chroma_depth = bits.exp_golomb()?.checked_add(8)?;
            bits.flag()?; // Lossless mode.
            if bits.flag()? {
                skip_scaling_lists(&mut bits, chroma_format)?;
            }
        }
        if id > 31 || chroma_format > YUV_444 || luma_depth > 14 || chroma_depth > 14 {
            return None;
        }

        bits.exp_golomb()?; // Length of frame numbers.
        match bits.exp_golomb()? {
            0 => {
                bits.exp_golomb()?;
            }
            1 => {
                bits.flag()?;
                bits.exp_golomb()?;
                bits.exp_golomb()?;
                for _ in 0..bits.exp_golomb()?.min(256) {
                    bits.exp_golomb()?;
                }
            }
            _ => {}
        }
        bits.exp_golomb()?; // Number of reference frames.
        bits.flag()?; // Gaps in frame numbers.

        let mut width = bits.exp_golomb()?.checked_add(1)?.checked_mul(16)?;
        let mut height = bits.exp_golomb()?.checked_add(1)?.checked_mul(16)?;
        let fields = if bits.flag()? {
            1
        } else {
            bits.flag()?;
            2
        };
        height = height.checked_mul(fields)?;
        bits.flag()?; // Inference of direct motion vectors.
        if bits.flag()? {
            let is_subsampled = !has_separate_planes && chroma_format != MONOCHROME && chroma_format != YUV_444;
            let unit_x = if is_subsampled { 2 } else { 1 };
            let unit_y = if is_subsampled && chroma_format == YUV_420 {
                2
            } else {
                1
            } * fields;
            let (left, right) = (bits.exp_golomb()?, bits.exp_golomb()?);
            let (top, bottom) = (bits.exp_golomb()?, bits.exp_golomb()?);
            width = width.checked_sub(left.checked_add(right)?.checked_mul(unit_x)?)?;
            height = height.checked_sub(top.checked_add(bottom)?.checked_mul(unit_y)?)?;
        }
        let size = Dimensions::new(width, height);
        size.is_valid().then_some(Self {
            id,
            profile,
            size,
            chroma_format,
            luma_depth,
            chroma_depth,
        })
    }
}

/// Returns the ID of a valid sequence parameter set.
pub(super) fn parse_sps_id(unit: &[u8]) -> Option<u32> {
    Sps::parse(unit).map(|sps| sps.id)
}

/// Returns the ID of a picture parameter set.
pub(super) fn parse_pps_id(unit: &[u8]) -> Option<u32> {
    BitReader::new(unit.get(1..)?).exp_golomb().filter(|id| *id <= 255)
}

fn skip_scaling_lists(bits: &mut BitReader<'_>, chroma_format: u32) -> Option<()> {
    let count = if chroma_format == YUV_444 { 12 } else { 8 };
    for index in 0..count {
        if !bits.flag()? {
            continue;
        }
        let len = if index < 6 { 16 } else { 64 };
        let mut last_scale = 8;
        for _ in 0..len {
            let delta = bits.signed_exp_golomb()?;
            let next_scale = (i64::from(last_scale) + i64::from(delta)).rem_euclid(256);
            if next_scale == 0 {
                // The rest of the list repeats the last value.
                break;
            }
            last_scale = i32::try_from(next_scale).ok()?;
        }
    }
    Some(())
}

/// Reads bits, most significant first, without the bytes that prevent start codes.
#[derive(Debug)]
struct BitReader<'data> {
    bytes: &'data [u8],
    /// Consecutive null bytes before the next one.
    zeros: u32,
    current: u8,
    bits_left: u32,
}

impl<'data> BitReader<'data> {
    fn new(bytes: &'data [u8]) -> Self {
        Self {
            bytes,
            zeros: 0,
            current: 0,
            bits_left: 0,
        }
    }

    fn next_byte(&mut self) -> Option<u8> {
        let (mut byte, mut rest) = self.bytes.split_first()?;
        if self.zeros >= 2 && *byte == 3 {
            self.zeros = 0;
            (byte, rest) = rest.split_first()?;
        }
        self.bytes = rest;
        self.zeros = if *byte == 0 { self.zeros + 1 } else { 0 };
        Some(*byte)
    }

    fn flag(&mut self) -> Option<bool> {
        if self.bits_left == 0 {
            self.current = self.next_byte()?;
            self.bits_left = 8;
        }
        self.bits_left -= 1;
        Some(self.current >> self.bits_left & 1 == 1)
    }

    /// Reads up to 32 bits.
    fn read(&mut self, count: u32) -> Option<u32> {
        let mut value = 0;
        for _ in 0..count {
            value = value << 1 | u32::from(self.flag()?);
        }
        Some(value)
    }

    fn exp_golomb(&mut self) -> Option<u32> {
        let mut len = 0;
        while !self.flag()? {
            len += 1;
            if len > 31 {
                return None;
            }
        }
        // The largest value is 2^32 - 2.
        Some((1 << len) - 1 + self.read(len)?)
    }

    fn signed_exp_golomb(&mut self) -> Option<i32> {
        let value = self.exp_golomb()?;
        let magnitude = i32::try_from(value.div_ceil(2)).ok()?;
        Some(if value % 2 == 0 { -magnitude } else { magnitude })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exp_golomb_codes_are_read() {
        // 1, 010, 011, 00100, 00101: the values 0, 1, 2, 3 and 4.
        let mut bits = BitReader::new(&[0b1010_0110, 0b0100_0010, 0b1000_0000]);
        let values: Vec<u32> = std::iter::from_fn(|| bits.exp_golomb()).collect();
        assert_eq!(values, [0, 1, 2, 3, 4]);

        let mut bits = BitReader::new(&[0b1010_0110, 0b0100_0010, 0b1000_0000]);
        let values: Vec<i32> = std::iter::from_fn(|| bits.signed_exp_golomb()).collect();
        assert_eq!(values, [0, 1, -1, 2, -2]);

        // The largest code, then one that is too long.
        let largest = [0, 0, 0, 1, 0xFF, 0xFF, 0xFF, 0xFE];
        assert_eq!(BitReader::new(&largest).exp_golomb(), Some(u32::MAX - 1));
        assert_eq!(BitReader::new(&[0, 0, 0, 0, 0xFF]).exp_golomb(), None);
    }

    #[test]
    fn bytes_that_prevent_start_codes_are_skipped() {
        let mut bits = BitReader::new(&[0, 0, 3, 1, 0, 0, 3, 0, 0, 3]);
        assert_eq!(bits.read(24), Some(1));
        assert_eq!(bits.read(32), Some(0));
        assert_eq!(bits.read(1), None);
    }
}
