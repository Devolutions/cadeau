//! What files say about a stream, besides the stream.

use crate::error::{DecodeError, Result};
use crate::header::SequenceHeader;
use crate::obu::{UnitKind, Units};

/// Describes a stream for the box `av1C` of MP4 and AVIF files, from a packet that has its sequence header.
///
/// This is `AV1CodecConfigurationRecord`, of "AV1 Codec ISO Media File Format Binding", without the units that can follow it.
///
/// # Errors
///
/// Fails if the packet is damaged, or has no sequence header.
pub fn configuration_record(packet: &[u8]) -> Result<[u8; 4]> {
    /// A bit that is always 1, and the version 1.
    const MARKER_AND_VERSION: u8 = 0x81;

    for unit in Units::new(packet) {
        let unit = unit?;
        if unit.kind != UnitKind::SequenceHeader {
            continue;
        }
        let header = SequenceHeader::parse(unit.payload)?;
        let colour = &header.colour;
        let point = header
            .operating_points
            .first()
            .ok_or(DecodeError::Corrupt("a sequence has no level"))?;
        let flags = [
            colour.bit_depth > 8,
            colour.bit_depth > 10,
            colour.is_monochrome,
            colour.subsampling_x,
            colour.subsampling_y,
        ];
        let flags = flags
            .iter()
            .fold(point.tier, |flags, flag| flags << 1 | u8::from(*flag));
        return Ok([
            MARKER_AND_VERSION,
            header.profile << 5 | point.level,
            flags << 2 | colour.sample_position,
            0, // The delay before the first frame is not known.
        ]);
    }
    Err(DecodeError::Corrupt("the sequence header is missing"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sequence_header_gives_the_record() {
        let record = |file: &[u8]| configuration_record(&file[44..]);
        // The levels are 2.0, and the profiles 0 and 1.
        assert_eq!(
            record(include_bytes!("../tests/data/screen.ivf")),
            Ok([0x81, 0x00, 0x0c, 0])
        );
        assert_eq!(
            record(include_bytes!("../tests/data/i444.ivf")),
            Ok([0x81, 0x20, 0x00, 0])
        );
        assert_eq!(
            record(include_bytes!("../tests/data/i444-10bit.ivf")),
            Ok([0x81, 0x20, 0x40, 0])
        );
        assert_eq!(
            record(include_bytes!("../tests/data/monochrome.ivf")),
            Ok([0x81, 0x00, 0x1c, 0])
        );
    }

    #[test]
    fn a_packet_without_header_is_an_error() {
        assert!(configuration_record(&[0x12, 0]).is_err());
        assert!(configuration_record(&[0x0a, 0x0b, 0]).is_err());
        assert!(configuration_record(&[]).is_err());
    }
}
