//! AV1: packets are temporal units in the low-overhead format, which is what encoders return.
//!
//! This follows the AV1 specification, and "AV1 Codec ISO Media File Format Binding".

use crate::bits::Bits;
use crate::{Colour, Size, UNSPECIFIED};

/// First byte of the record: a marker bit, and version 1.
const MARKER_AND_VERSION: u8 = 0x81;

const HAS_EXTENSION: u8 = 0b100;
const HAS_SIZE: u8 = 0b10;

/// Integers in the LEB128 format take at most this many bytes.
const MAX_LEB128_LEN: usize = 8;

/// Types of the units that make up a stream.
mod unit_type {
    pub(super) const SEQUENCE_HEADER: u8 = 1;
    pub(super) const TEMPORAL_DELIMITER: u8 = 2;
    pub(super) const FRAME_HEADER: u8 = 3;
    pub(super) const FRAME: u8 = 6;
    pub(super) const REDUNDANT_FRAME_HEADER: u8 = 7;
    pub(super) const PADDING: u8 = 15;
}

/// The units of a packet.
#[derive(Debug, Clone)]
pub struct Packet<'data> {
    units: Vec<Unit<'data>>,
}

impl<'data> Packet<'data> {
    /// Finds the units of a packet. Returns `None` if it is damaged.
    #[must_use]
    pub fn parse(mut data: &'data [u8]) -> Option<Self> {
        let mut units = Vec::new();
        while !data.is_empty() {
            let (unit, rest) = split_unit(data)?;
            units.push(unit);
            data = rest;
        }
        Some(Self { units })
    }

    fn sequence_unit(&self) -> Option<&Unit<'data>> {
        self.units.iter().find(|unit| unit.kind == unit_type::SEQUENCE_HEADER)
    }

    /// Returns the first sequence header, or `None` if there is no valid one.
    #[must_use]
    pub fn sequence_header(&self) -> Option<SequenceHeader> {
        SequenceHeader::parse(self.sequence_unit()?.payload)
    }

    /// Returns whether decoding can start here: there is a sequence header, then a key frame that is shown.
    #[must_use]
    pub fn is_key_frame(&self) -> bool {
        const KEY_FRAME: u32 = 0;

        let is_frame = |unit: &Unit<'_>| matches!(unit.kind, unit_type::FRAME | unit_type::FRAME_HEADER);
        let Some(position) = self.units.iter().position(is_frame) else {
            return false;
        };
        let (before, frame) = (&self.units[..position], &self.units[position]);
        let mut sequences = before
            .iter()
            .rev()
            .filter(|unit| unit.kind == unit_type::SEQUENCE_HEADER);
        let Some(sequence) = sequences.next().and_then(|unit| SequenceHeader::parse(unit.payload)) else {
            return false;
        };
        let mut bits = Bits::new(frame.payload);
        let starts_with_key_frame = |bits: &mut Bits<'_>| {
            let shows_existing_frame = bits.flag()?;
            Some(!shows_existing_frame && bits.read(2)? == KEY_FRAME && bits.flag()?)
        };
        sequence.is_reduced_still_picture || starts_with_key_frame(&mut bits).unwrap_or(false)
    }

    /// Adds the packet to `out` without the units that a file should not have: temporal delimiters, padding and repeated
    /// frame headers.
    pub fn write_sample(&self, out: &mut Vec<u8>) {
        let is_kept = |unit: &&Unit<'_>| {
            !matches!(
                unit.kind,
                unit_type::TEMPORAL_DELIMITER | unit_type::PADDING | unit_type::REDUNDANT_FRAME_HEADER
            )
        };
        let kept = self.units.iter().filter(is_kept);
        kept.for_each(|unit| out.extend_from_slice(unit.bytes));
    }

    /// Returns the record that a file has for the decoder, with the first sequence header. This is the content of the `av1C`
    /// box of MP4, and the private data of Matroska.
    #[must_use]
    pub fn configuration_record(&self) -> Option<Vec<u8>> {
        let unit = self.sequence_unit()?;
        let sequence = SequenceHeader::parse(unit.payload)?;
        let mut record = vec![
            MARKER_AND_VERSION,
            sequence.profile << 5 | sequence.level,
            sequence.format_flags,
            0, // The delay before the first frame is not known.
        ];
        unit.write_with_size(&mut record);
        Some(record)
    }
}

/// Returns the units that a [record](Packet::configuration_record) has, which a decoder can read before the packets.
///
/// Returns `None` if this is not a record.
#[must_use]
pub fn units_of_record(record: &[u8]) -> Option<&[u8]> {
    let (header, units) = (record.get(..4)?, &record[4..]);
    (header[0] == MARKER_AND_VERSION).then_some(units)
}

/// Open bitstream unit.
#[derive(Debug, Clone, Copy)]
struct Unit<'data> {
    kind: u8,
    /// Header and payload.
    bytes: &'data [u8],
    /// The first byte of the header, and the second one when there is one.
    header: &'data [u8],
    payload: &'data [u8],
}

impl Unit<'_> {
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

/// What the header of a stream tells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct SequenceHeader {
    /// Profile: 0 to 2.
    pub profile: u8,
    /// Level of the first operating point: 0 is the level 2.0, and 31 is for no limit.
    pub level: u8,
    /// Whether this is a single picture, with a shorter header.
    pub is_reduced_still_picture: bool,
    /// Size of the largest frame.
    pub size: Size,
    /// Meaning of the samples.
    pub colour: Colour,
    /// Tier and format of the samples, as the record has them.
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
        let size = Size {
            width: bits.read(width_bits)? + 1,
            height: bits.read(height_bits)? + 1,
        };
        skip_tools(&mut bits, is_reduced_still_picture)?;
        let (format, colour) = read_sample_format(&mut bits, profile)?;
        Some(Self {
            profile,
            level,
            is_reduced_still_picture,
            size,
            colour,
            format_flags: tier << 7 | format,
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
            bits.exp_golomb()?; // num_ticks_per_picture_minus_1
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

/// Follows `color_config` of the specification. Returns the bits as in the record, and the meaning of the samples.
fn read_sample_format(bits: &mut Bits<'_>, profile: u8) -> Option<(u8, Colour)> {
    /// BT.709 with the transfer function of sRGB, and no matrix.
    const RGB: [u8; 3] = [1, 13, 0];

    let has_high_depth = bits.flag()?;
    let has_12_bits = profile == 2 && has_high_depth && bits.flag()?;
    let is_monochrome = profile != 1 && bits.flag()?;
    let has_colours = bits.flag()?;
    let codes = if has_colours {
        [bits.byte(8)?, bits.byte(8)?, bits.byte(8)?]
    } else {
        [UNSPECIFIED; 3]
    };
    let is_rgb = !is_monochrome && codes == RGB;
    let is_full_range = is_rgb || bits.flag()?;

    let (subsampling_x, subsampling_y, position) = if is_monochrome {
        (true, true, 0)
    } else if is_rgb {
        (false, false, 0)
    } else {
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
    let [primaries, transfer, matrix] = codes;
    let colour = Colour {
        primaries,
        transfer,
        matrix,
        is_full_range,
    };
    Some((flags << 2 | position, colour))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// First packet of an encoder, up to the first byte of its frame: 10 bits, 4:2:0.
    const PACKET: [u8; 18] = [
        0x12, 0, 0x0A, 0x0B, 0, 0, 0, 0x24, 0xCF, 0x7F, 0x0D, 0xBF, 0xFF, 0x38, 0x08, 0x32, 1, 0x10,
    ];

    #[test]
    fn packets_are_described() {
        let packet = Packet::parse(&PACKET).expect("a valid packet");
        let header = packet.sequence_header().expect("a sequence header");
        assert_eq!((header.profile, header.is_reduced_still_picture), (0, false));
        assert!(packet.is_key_frame());
        let record = packet.configuration_record().expect("a record");
        assert_eq!(record[..4], [0x81, header.level, 0x4C, 0]);
        assert_eq!(units_of_record(&record), Some(&PACKET[2..15]));

        // Without the delimiter.
        let mut sample = Vec::new();
        packet.write_sample(&mut sample);
        assert_eq!(sample, PACKET[2..]);
    }

    #[test]
    fn key_frames_need_a_sequence_header_and_must_be_shown() {
        let is_key_frame = |data: &[u8]| Packet::parse(data).expect("a valid packet").is_key_frame();
        let with_frame = |first_byte| [&PACKET[..17], &[first_byte]].concat();
        assert!(!is_key_frame(&PACKET[15..]), "no sequence header");
        assert!(!is_key_frame(&with_frame(0x00)), "hidden");
        assert!(!is_key_frame(&with_frame(0x30)), "inter frame");
        assert!(!is_key_frame(&with_frame(0x80)), "an existing frame");
        assert!(!is_key_frame(&PACKET[..15]), "no frame");
    }

    #[test]
    fn damaged_packets_are_refused() {
        for len in 3..PACKET.len() {
            if let Some(packet) = Packet::parse(&PACKET[..len]) {
                assert!([4, 15].contains(&len) || !packet.is_key_frame(), "{len}");
            }
        }
        assert!(Packet::parse(&[0x92, 0]).is_none(), "forbidden bit");
        assert!(
            Packet::parse(&[0x0A, 0xFF, 0xFF, 0xFF, 0xFF, 0x7F]).is_none(),
            "too large"
        );
        assert!(units_of_record(&[0x01, 0, 0, 0]).is_none());
        assert!(units_of_record(&[0x81, 0, 0]).is_none());
    }
}
