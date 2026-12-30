//! What a WebM file needs to know about AV1: the codec private data, the units to store, and the key frames.
//!
//! This follows the AV1 specification, and "AOM AV1 codec mapping in Matroska/WebM". It is not part of libwebm.

use std::borrow::Cow;

use crate::header::Dimensions;

/// First byte of the codec private data: a marker bit, and version 1.
const MARKER_AND_VERSION: u8 = 0x81;

const HAS_EXTENSION: u8 = 0b100;
const HAS_SIZE: u8 = 0b10;

/// Integers in the LEB128 format take at most this many bytes.
const MAX_LEB128_LEN: usize = 8;

const KEY_FRAME: u32 = 0;

/// Types of the units that make up a stream.
mod unit_type {
    pub(super) const SEQUENCE_HEADER: u8 = 1;
    pub(super) const TEMPORAL_DELIMITER: u8 = 2;
    pub(super) const FRAME_HEADER: u8 = 3;
    pub(super) const FRAME: u8 = 6;
    pub(super) const REDUNDANT_FRAME_HEADER: u8 = 7;
    pub(super) const PADDING: u8 = 15;
}

/// Settings of an AV1 stream, as its track describes them.
///
/// # Examples
///
/// ```
/// use xmf_webm::{Av1Config, Track};
///
/// // What an encoder returns for the first frame. The frame itself is left out here.
/// let packet = [0x12, 0, 0x0A, 0x0B, 0, 0, 0, 0x24, 0xCF, 0x7F, 0x0D, 0xBF, 0xFF, 0x38, 0x08];
/// let config = Av1Config::from_packet(&packet).expect("the packet has a sequence header");
/// let track = Track::av1(&config);
/// assert!(track.is_video());
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Av1Config {
    size: Dimensions,
    codec_private: Vec<u8>,
}

impl Av1Config {
    /// Reads the settings from a packet with a sequence header, such as the first one of a stream.
    ///
    /// The packet is a temporal unit in the low-overhead format, which is what encoders usually return. The result is
    /// `None` when it is damaged, or when it has no sequence header.
    #[must_use]
    pub fn from_packet(packet: &[u8]) -> Option<Self> {
        let units: Vec<_> = Units(packet).collect::<Option<_>>()?;
        let unit = units.iter().find(|unit| unit.kind == unit_type::SEQUENCE_HEADER)?;
        let sequence = SequenceHeader::parse(unit.payload)?;

        let mut codec_private = vec![
            MARKER_AND_VERSION,
            sequence.profile << 5 | sequence.level,
            sequence.format_flags,
            0, // The delay before the first frame is not known.
        ];
        unit.write_with_size(&mut codec_private);
        Some(Self {
            size: sequence.max_size,
            codec_private,
        })
    }

    /// Returns the size of the largest frame, which is the one that the track must have.
    #[must_use]
    pub fn size(&self) -> Dimensions {
        self.size
    }

    /// Returns the codec private data of the track. MP4 files have the same content in their `av1C` box.
    #[must_use]
    pub fn codec_private(&self) -> &[u8] {
        &self.codec_private
    }
}

/// Packet as a block stores it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct BlockData<'packet> {
    pub(crate) data: Cow<'packet, [u8]>,
    /// Whether decoding can start here.
    pub(crate) is_keyframe: bool,
}

/// Removes the units that a file should not have: temporal delimiters, padding and repeated frame headers.
///
/// Returns `None` when the packet is damaged, and should be stored as it is.
pub(crate) fn block_data(packet: &[u8]) -> Option<BlockData<'_>> {
    let units: Vec<_> = Units(packet).collect::<Option<_>>()?;
    // Usually there is one delimiter to remove, at the start. The rest can then be used where it is.
    let first_kept = units.iter().position(|unit| !unit.is_removed()).unwrap_or(units.len());
    let (removed, rest) = units.split_at(first_kept);
    let data = if rest.iter().any(Unit::is_removed) {
        let kept = rest.iter().filter(|unit| !unit.is_removed());
        Cow::Owned(kept.flat_map(|unit| unit.bytes).copied().collect())
    } else {
        Cow::Borrowed(&packet[removed.iter().map(|unit| unit.bytes.len()).sum()..])
    };
    Some(BlockData {
        data,
        is_keyframe: is_key_frame(&units)?,
    })
}

/// Returns whether a packet has a sequence header, and then a key frame that is shown.
fn is_key_frame(units: &[Unit<'_>]) -> Option<bool> {
    let mut sequence = None;
    for unit in units {
        match (unit.kind, &sequence) {
            (unit_type::SEQUENCE_HEADER, _) => sequence = Some(SequenceHeader::parse(unit.payload)?),
            (unit_type::FRAME | unit_type::FRAME_HEADER, None) => return Some(false),
            (unit_type::FRAME | unit_type::FRAME_HEADER, Some(sequence)) => {
                if sequence.is_reduced_still_picture {
                    return Some(true);
                }
                let mut bits = Bits::new(unit.payload);
                let shows_existing_frame = bits.flag()?;
                return Some(!shows_existing_frame && bits.read(2)? == KEY_FRAME && bits.flag()?);
            }
            _ => {}
        }
    }
    Some(false)
}

/// Open bitstream unit.
#[derive(Debug, Clone, Copy)]
struct Unit<'packet> {
    kind: u8,
    /// Header and payload.
    bytes: &'packet [u8],
    /// The first byte of the header, and the second one when there is one.
    header: &'packet [u8],
    payload: &'packet [u8],
}

impl Unit<'_> {
    fn is_removed(&self) -> bool {
        matches!(
            self.kind,
            unit_type::TEMPORAL_DELIMITER | unit_type::PADDING | unit_type::REDUNDANT_FRAME_HEADER
        )
    }

    /// Writes the unit with its size, which is optional for the last unit of a packet.
    fn write_with_size(&self, out: &mut Vec<u8>) {
        let start = out.len();
        out.extend_from_slice(self.header);
        out[start] |= HAS_SIZE;
        let mut size = self.payload.len();
        loop {
            let [low, ..] = size.to_le_bytes();
            size >>= 7;
            if size == 0 {
                out.push(low);
                break;
            }
            out.push(low | 0x80);
        }
        out.extend_from_slice(self.payload);
    }
}

/// Units of a packet. The last item is `None` when the packet is damaged.
struct Units<'packet>(&'packet [u8]);

impl<'packet> Iterator for Units<'packet> {
    type Item = Option<Unit<'packet>>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.0.is_empty() {
            return None;
        }
        let unit = split_unit(self.0);
        self.0 = unit.map_or(&[], |(_, rest)| rest);
        Some(unit.map(|(unit, _)| unit))
    }
}

/// Returns the first unit, and what follows it.
fn split_unit(bytes: &[u8]) -> Option<(Unit<'_>, &[u8])> {
    let first = *bytes.first()?;
    let is_forbidden = first & 0x80 != 0;
    if is_forbidden {
        return None;
    }
    let header_len = if first & HAS_EXTENSION == 0 { 1 } else { 2 };
    let header = bytes.get(..header_len)?;
    let (payload_start, payload_len) = if first & HAS_SIZE == 0 {
        (header_len, bytes.len() - header_len)
    } else {
        let (size, size_len) = read_leb128(&bytes[header_len..])?;
        (header_len + size_len, size)
    };
    let end = payload_start.checked_add(payload_len)?;
    let unit = Unit {
        kind: first >> 3 & 0xF,
        bytes: bytes.get(..end)?,
        header,
        payload: bytes.get(payload_start..end)?,
    };
    Some((unit, &bytes[end..]))
}

/// Returns an integer, and how many bytes it takes.
fn read_leb128(bytes: &[u8]) -> Option<(usize, usize)> {
    let mut value = 0;
    for (index, byte) in bytes.iter().take(MAX_LEB128_LEN).enumerate() {
        value |= u64::from(byte & 0x7F) << (7 * index);
        if byte & 0x80 == 0 {
            // Larger sizes are not allowed.
            let value = u32::try_from(value).ok()?;
            return Some((usize::try_from(value).ok()?, index + 1));
        }
    }
    None
}

/// The parts of a sequence header that matter here.
struct SequenceHeader {
    profile: u8,
    /// Level of the first operating point.
    level: u8,
    is_reduced_still_picture: bool,
    max_size: Dimensions,
    /// Tier and format of the samples, as the codec private data has them.
    format_flags: u8,
}

impl SequenceHeader {
    /// Follows `sequence_header_obu` of the specification.
    fn parse(payload: &[u8]) -> Option<Self> {
        let mut bits = Bits::new(payload);
        let profile = bits.byte(3)?;
        bits.skip(1)?; // still_picture
        let is_reduced_still_picture = bits.flag()?;
        let (level, tier) = if is_reduced_still_picture {
            (bits.byte(5)?, 0)
        } else {
            read_operating_points(&mut bits)?
        };

        let width_bits = bits.read(4)? + 1;
        let height_bits = bits.read(4)? + 1;
        let max_size = Dimensions {
            width: bits.read(width_bits)? + 1,
            height: bits.read(height_bits)? + 1,
        };
        skip_tools(&mut bits, is_reduced_still_picture)?;
        let format_flags = tier << 7 | read_sample_format(&mut bits, profile)?;
        Some(Self {
            profile,
            level,
            is_reduced_still_picture,
            max_size,
            format_flags,
        })
    }
}

/// Reads what comes before the size of the frames, and returns the level and the tier of the first operating point.
fn read_operating_points(bits: &mut Bits<'_>) -> Option<(u8, u8)> {
    let mut decoder_delay_bits = None;
    let has_timing_info = bits.flag()?;
    if has_timing_info {
        bits.skip(64)?; // num_units_in_display_tick, time_scale
        let is_picture_interval_equal = bits.flag()?;
        if is_picture_interval_equal {
            bits.skip_exp_golomb()?; // num_ticks_per_picture_minus_1
        }
        let has_decoder_model = bits.flag()?;
        if has_decoder_model {
            decoder_delay_bits = Some(bits.read(5)? + 1);
            bits.skip(42)?; // num_units_in_decoding_tick, and the lengths of two fields of the frame headers
        }
    }
    let has_display_delays = bits.flag()?;
    let count = bits.read(5)? + 1;
    let mut first = None;
    for _ in 0..count {
        bits.skip(12)?; // operating_point_idc
        let level = bits.byte(5)?;
        let tier = if level > 7 { bits.byte(1)? } else { 0 };
        if let Some(delay_bits) = decoder_delay_bits {
            let has_model = bits.flag()?;
            if has_model {
                bits.skip(2 * delay_bits + 1)?;
            }
        }
        if has_display_delays {
            let has_display_delay = bits.flag()?;
            if has_display_delay {
                bits.skip(4)?;
            }
        }
        first = first.or(Some((level, tier)));
    }
    first
}

/// Skips the tools that the frames can use.
fn skip_tools(bits: &mut Bits<'_>, is_reduced_still_picture: bool) -> Option<()> {
    if !is_reduced_still_picture {
        let has_frame_ids = bits.flag()?;
        if has_frame_ids {
            bits.skip(7)?;
        }
    }
    bits.skip(3)?; // use_128x128_superblock, enable_filter_intra, enable_intra_edge_filter
    if !is_reduced_still_picture {
        bits.skip(4)?; // enable_interintra_compound, masked_compound, warped_motion, dual_filter
        let has_order_hint = bits.flag()?;
        if has_order_hint {
            bits.skip(2)?; // enable_jnt_comp, enable_ref_frame_mvs
        }
        // Frames can use the tools for screen content if they choose it themselves, or if this always enables them.
        let frames_choose_screen_content = bits.flag()?;
        let can_have_screen_content = frames_choose_screen_content || bits.flag()?;
        if can_have_screen_content {
            let frames_choose_integer_vectors = bits.flag()?;
            if !frames_choose_integer_vectors {
                bits.skip(1)?; // seq_force_integer_mv
            }
        }
        if has_order_hint {
            bits.skip(3)?; // order_hint_bits_minus_1
        }
    }
    bits.skip(3) // enable_superres, enable_cdef, enable_restoration
}

/// Follows `color_config` of the specification. Returns the bits as in the codec private data.
fn read_sample_format(bits: &mut Bits<'_>, profile: u8) -> Option<u8> {
    const BT709: u32 = 1;
    const SRGB: u32 = 13;
    const IDENTITY: u32 = 0;

    let has_high_depth = bits.flag()?;
    let has_12_bits = profile == 2 && has_high_depth && bits.flag()?;
    let is_monochrome = profile != 1 && bits.flag()?;
    let has_colours = bits.flag()?;
    let is_rgb = has_colours && (bits.read(8)?, bits.read(8)?, bits.read(8)?) == (BT709, SRGB, IDENTITY);

    let (subsampling_x, subsampling_y, position) = if is_monochrome {
        (true, true, 0)
    } else if is_rgb {
        (false, false, 0)
    } else {
        bits.skip(1)?; // color_range
        let (x, y) = match profile {
            0 => (true, true),
            1 => (false, false),
            _ if has_12_bits => {
                let x = bits.flag()?;
                (x, x && bits.flag()?)
            }
            _ => (true, false),
        };
        (x, y, if x && y { bits.byte(2)? } else { 0 })
    };
    let flags = [has_high_depth, has_12_bits, is_monochrome, subsampling_x, subsampling_y];
    let flags = flags.into_iter().fold(0, |value, flag| value << 1 | u8::from(flag));
    Some(flags << 2 | position)
}

/// Reads bits, from the highest one of each byte.
struct Bits<'data> {
    data: &'data [u8],
    position: usize,
}

impl<'data> Bits<'data> {
    fn new(data: &'data [u8]) -> Self {
        Self { data, position: 0 }
    }

    fn flag(&mut self) -> Option<bool> {
        let byte = self.data.get(self.position / 8)?;
        let bit = byte >> (7 - self.position % 8) & 1;
        self.position += 1;
        Some(bit == 1)
    }

    /// Reads an integer of at most 32 bits.
    fn read(&mut self, count: u32) -> Option<u32> {
        (0..count).try_fold(0, |value, _| Some(value << 1 | u32::from(self.flag()?)))
    }

    /// Reads an integer of at most 8 bits.
    fn byte(&mut self, count: u32) -> Option<u8> {
        self.read(count)?.try_into().ok()
    }

    fn skip(&mut self, count: u32) -> Option<()> {
        (0..count).try_for_each(|_| self.flag().map(drop))
    }

    /// Skips an integer that starts with as many zeros as it has other bits, after a one.
    fn skip_exp_golomb(&mut self) -> Option<()> {
        let mut zeros = 0;
        while !self.flag()? {
            zeros += 1;
        }
        // With more zeros, there is no other bit.
        if zeros < 32 {
            self.skip(zeros)?;
        }
        Some(())
    }
}
