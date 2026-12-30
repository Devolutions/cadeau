use super::frame::REFS_PER_FRAME;
use crate::bits::BitReader;
use crate::error::{DecodeError, Result};

/// Whether a tool is on in the whole sequence, or as each frame says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Toggle {
    Always(bool),
    PerFrame,
}

/// Colours and format of the samples.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Colour {
    pub bit_depth: u8,
    pub is_monochrome: bool,
    pub subsampling_x: bool,
    pub subsampling_y: bool,
    /// Code points of ISO/IEC 23091-2. 2 is "unspecified".
    pub primaries: u8,
    pub transfer: u8,
    pub matrix: u8,
    pub is_full_range: bool,
    pub sample_position: u8,
    pub has_separate_uv_delta_q: bool,
}

impl Colour {
    pub fn plane_count(&self) -> usize {
        if self.is_monochrome {
            1
        } else {
            3
        }
    }

    /// Subsampling of the columns and of the rows of a plane, as shifts.
    #[inline(always)]
    pub fn shifts(&self, plane: usize) -> (u32, u32) {
        if plane == 0 {
            (0, 0)
        } else {
            (u32::from(self.subsampling_x), u32::from(self.subsampling_y))
        }
    }
}

/// Lengths of the fields about timing, which the decoder only skips.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecoderModel {
    pub buffer_delay_len: u32,
    pub buffer_removal_time_len: u32,
    pub presentation_time_len: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OperatingPoint {
    /// Layers to decode: a bit for each of the 8 temporal layers, then for each of the 4 spatial layers. 0 is all.
    pub layers: u32,
    pub level: u8,
    pub tier: u8,
    pub has_decoder_model: bool,
}

/// `sequence_header_obu()`
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SequenceHeader {
    pub profile: u8,
    pub is_still_picture: bool,
    pub is_reduced: bool,
    pub has_equal_picture_interval: bool,
    pub decoder_model: Option<DecoderModel>,
    pub operating_points: Vec<OperatingPoint>,
    pub width_bits: u32,
    pub height_bits: u32,
    pub max_width: u32,
    pub max_height: u32,
    /// Lengths of a frame ID, and of the difference between two of them.
    pub frame_id_lens: Option<(u32, u32)>,
    pub has_128x128_superblocks: bool,
    pub enable_filter_intra: bool,
    pub enable_intra_edge_filter: bool,
    pub enable_inter_intra: bool,
    pub enable_masked_compound: bool,
    pub enable_warped_motion: bool,
    pub enable_dual_filter: bool,
    pub enable_distance_weights: bool,
    pub enable_ref_frame_mvs: bool,
    pub screen_content_tools: Toggle,
    pub integer_mv: Toggle,
    /// 0 when frames have no order.
    pub order_hint_bits: u32,
    pub enable_superres: bool,
    pub enable_cdef: bool,
    pub enable_restoration: bool,
    pub colour: Colour,
    pub has_film_grain: bool,
}

impl SequenceHeader {
    pub fn parse(data: &[u8]) -> Result<Self> {
        let r = &mut BitReader::new(data);
        let profile = r.byte(3)?;
        if profile > 2 {
            return Err(DecodeError::Unsupported("reserved profile"));
        }
        let is_still_picture = r.flag()?;
        let is_reduced = r.flag()?;
        if is_reduced && !is_still_picture {
            return Err(DecodeError::Corrupt("a video has the header of a picture"));
        }

        let mut has_equal_picture_interval = false;
        let mut decoder_model = None;
        let mut operating_points = Vec::new();
        if is_reduced {
            operating_points.push(OperatingPoint {
                layers: 0,
                level: r.byte(5)?,
                tier: 0,
                has_decoder_model: false,
            });
        } else {
            let has_timing_info = r.flag()?;
            if has_timing_info {
                r.bits(32)?; // num_units_in_display_tick
                r.bits(32)?; // time_scale
                has_equal_picture_interval = r.flag()?;
                if has_equal_picture_interval {
                    r.variable()?;
                }
                if r.flag()? {
                    let buffer_delay_len = r.bits(5)? + 1;
                    r.bits(32)?; // num_units_in_decoding_tick
                    decoder_model = Some(DecoderModel {
                        buffer_delay_len,
                        buffer_removal_time_len: r.bits(5)? + 1,
                        presentation_time_len: r.bits(5)? + 1,
                    });
                }
            }
            let has_display_delays = r.flag()?;
            let count = r.bits(5)? + 1;
            for _ in 0..count {
                operating_points.push(OperatingPoint::parse(r, decoder_model, has_display_delays)?);
            }
        }

        let width_bits = r.bits(4)? + 1;
        let height_bits = r.bits(4)? + 1;
        let max_width = r.bits(width_bits)? + 1;
        let max_height = r.bits(height_bits)? + 1;
        let frame_id_lens = if !is_reduced && r.flag()? {
            let difference_len = r.bits(4)? + 2;
            let id_len = r.bits(3)? + difference_len + 1;
            if id_len > 16 {
                return Err(DecodeError::Corrupt("the frame IDs are too long"));
            }
            Some((id_len, difference_len))
        } else {
            None
        };

        let has_128x128_superblocks = r.flag()?;
        let enable_filter_intra = r.flag()?;
        let enable_intra_edge_filter = r.flag()?;
        let mut header = Self {
            profile,
            is_still_picture,
            is_reduced,
            has_equal_picture_interval,
            decoder_model,
            operating_points,
            width_bits,
            height_bits,
            max_width,
            max_height,
            frame_id_lens,
            has_128x128_superblocks,
            enable_filter_intra,
            enable_intra_edge_filter,
            enable_inter_intra: false,
            enable_masked_compound: false,
            enable_warped_motion: false,
            enable_dual_filter: false,
            enable_distance_weights: false,
            enable_ref_frame_mvs: false,
            screen_content_tools: Toggle::PerFrame,
            integer_mv: Toggle::PerFrame,
            order_hint_bits: 0,
            enable_superres: false,
            enable_cdef: false,
            enable_restoration: false,
            colour: Colour {
                bit_depth: 8,
                is_monochrome: false,
                subsampling_x: true,
                subsampling_y: true,
                primaries: 2,
                transfer: 2,
                matrix: 2,
                is_full_range: false,
                sample_position: 0,
                has_separate_uv_delta_q: false,
            },
            has_film_grain: false,
        };
        if !is_reduced {
            header.parse_inter_tools(r)?;
        }
        header.enable_superres = r.flag()?;
        header.enable_cdef = r.flag()?;
        header.enable_restoration = r.flag()?;
        header.colour = Colour::parse(r, profile)?;
        header.has_film_grain = r.flag()?;
        Ok(header)
    }

    fn parse_inter_tools(&mut self, r: &mut BitReader<'_>) -> Result<()> {
        self.enable_inter_intra = r.flag()?;
        self.enable_masked_compound = r.flag()?;
        self.enable_warped_motion = r.flag()?;
        self.enable_dual_filter = r.flag()?;
        let has_order_hint = r.flag()?;
        if has_order_hint {
            self.enable_distance_weights = r.flag()?;
            self.enable_ref_frame_mvs = r.flag()?;
        }
        self.screen_content_tools = Toggle::parse(r)?;
        if self.screen_content_tools != Toggle::Always(false) {
            self.integer_mv = Toggle::parse(r)?;
        }
        if has_order_hint {
            self.order_hint_bits = r.bits(3)? + 1;
        }
        Ok(())
    }

    /// `get_relative_dist()`: the distance between two frames in the order of output. Negative when `a` comes first.
    ///
    /// It wraps: when the frames are half of the range apart, it is negative in both orders.
    pub fn distance(&self, a: u32, b: u32) -> i32 {
        if self.order_hint_bits == 0 {
            return 0;
        }
        let sign = 1 << (self.order_hint_bits - 1);
        let difference = a as i32 - b as i32;
        (difference & (sign - 1)) - (difference & sign)
    }

    /// `skip_mode_params()`: the closest frames before and after this one, or the two closest ones before.
    pub fn skip_mode_refs(&self, order_hint: u32, ref_order_hints: &[u32; REFS_PER_FRAME]) -> Option<[usize; 2]> {
        if self.order_hint_bits == 0 {
            return None;
        }
        // The distances wrap when there are few bits, so each search compares with the closest frame that it has.
        let distance = |index: usize, hint: u32| self.distance(ref_order_hints[index], hint);
        let closest_before = |limit: u32| {
            (0..REFS_PER_FRAME)
                .filter(|index| distance(*index, limit) < 0)
                .reduce(|best, index| {
                    if distance(index, ref_order_hints[best]) > 0 {
                        index
                    } else {
                        best
                    }
                })
        };
        let closest_after = (0..REFS_PER_FRAME)
            .filter(|index| distance(*index, order_hint) > 0)
            .reduce(|best, index| {
                if distance(index, ref_order_hints[best]) < 0 {
                    index
                } else {
                    best
                }
            });
        let forward = closest_before(order_hint)?;
        let second = match closest_after {
            Some(backward) => backward,
            None => closest_before(ref_order_hints[forward])?,
        };
        Some([forward.min(second), forward.max(second)])
    }
}

impl Toggle {
    fn parse(r: &mut BitReader<'_>) -> Result<Self> {
        let is_per_frame = r.flag()?;
        if is_per_frame {
            Ok(Self::PerFrame)
        } else {
            r.flag().map(Self::Always)
        }
    }
}

impl OperatingPoint {
    fn parse(r: &mut BitReader<'_>, model: Option<DecoderModel>, has_display_delays: bool) -> Result<Self> {
        let layers = r.bits(12)?;
        let level = r.byte(5)?;
        let tier = if level > 7 { r.byte(1)? } else { 0 };
        let mut has_decoder_model = false;
        if let Some(model) = model {
            has_decoder_model = r.flag()?;
            if has_decoder_model {
                r.bits(model.buffer_delay_len)?;
                r.bits(model.buffer_delay_len)?;
                r.flag()?; // low_delay_mode_flag
            }
        }
        if has_display_delays && r.flag()? {
            r.bits(4)?; // initial_display_delay_minus_1
        }
        Ok(Self {
            layers,
            level,
            tier,
            has_decoder_model,
        })
    }
}

impl Colour {
    /// `color_config()`
    fn parse(r: &mut BitReader<'_>, profile: u8) -> Result<Self> {
        const BT709: u8 = 1;
        const UNSPECIFIED: u8 = 2;
        const SRGB: u8 = 13;
        const IDENTITY: u8 = 0;

        let is_high = r.flag()?;
        let bit_depth = match (profile, is_high) {
            (2, true) if r.flag()? => 12,
            (_, true) => 10,
            (_, false) => 8,
        };
        let is_monochrome = profile != 1 && r.flag()?;
        let (primaries, transfer, matrix) = if r.flag()? {
            (r.byte(8)?, r.byte(8)?, r.byte(8)?)
        } else {
            (UNSPECIFIED, UNSPECIFIED, UNSPECIFIED)
        };
        let mut colour = Self {
            bit_depth,
            is_monochrome,
            subsampling_x: true,
            subsampling_y: true,
            primaries,
            transfer,
            matrix,
            is_full_range: true,
            sample_position: 0,
            has_separate_uv_delta_q: false,
        };
        if is_monochrome {
            colour.is_full_range = r.flag()?;
            return Ok(colour);
        }
        if (primaries, transfer, matrix) == (BT709, SRGB, IDENTITY) {
            colour.subsampling_x = false;
            colour.subsampling_y = false;
            if profile == 0 || (profile == 2 && bit_depth != 12) {
                return Err(DecodeError::Corrupt("the profile does not allow RGB"));
            }
        } else {
            colour.is_full_range = r.flag()?;
            (colour.subsampling_x, colour.subsampling_y) = match profile {
                0 => (true, true),
                1 => (false, false),
                _ if bit_depth == 12 => {
                    let x = r.flag()?;
                    (x, x && r.flag()?)
                }
                _ => (true, false),
            };
            if colour.subsampling_x && colour.subsampling_y {
                colour.sample_position = r.byte(2)?;
            }
        }
        colour.has_separate_uv_delta_q = r.flag()?;
        Ok(colour)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sequence(order_hint_bits: u32) -> SequenceHeader {
        // A still picture of one pixel.
        let mut sequence = SequenceHeader::parse(&[0x18, 0, 0, 0, 0]).unwrap();
        sequence.order_hint_bits = order_hint_bits;
        sequence
    }

    #[test]
    fn distances_wrap() {
        let sequence = sequence(5);
        assert_eq!(sequence.distance(3, 5), -2);
        assert_eq!(sequence.distance(1, 31), 2);
        assert_eq!(sequence.distance(5, 21), -16);
        assert_eq!(sequence.distance(21, 5), -16);
    }

    #[test]
    fn skip_mode_takes_the_closest_references() {
        let sequence = sequence(5);
        // Before and after.
        assert_eq!(sequence.skip_mode_refs(10, &[8, 9, 9, 2, 14, 12, 12]), Some([1, 5]));
        // Only before.
        assert_eq!(sequence.skip_mode_refs(10, &[7, 9, 9, 8, 8, 2, 7]), Some([1, 3]));
        assert_eq!(sequence.skip_mode_refs(10, &[9; 7]), None);
        assert_eq!(sequence.skip_mode_refs(10, &[12; 7]), None);
    }

    #[test]
    fn skip_mode_with_references_half_of_the_range_apart() {
        // With 3 bits, 4 comes before 0, and 0 comes before 4.
        assert_eq!(sequence(3).skip_mode_refs(4, &[4, 4, 4, 4, 0, 4, 4]), Some([0, 4]));
        assert_eq!(sequence(1).skip_mode_refs(0, &[1, 1, 1, 1, 1, 0, 1]), Some([0, 5]));
    }
}
