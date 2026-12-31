//! AV1: from the packets of an encoder to the samples of a file, and back.
//!
//! This follows "AV1 Codec ISO Media File Format Binding".

use xmf_bitstream::av1::{units_of_record, Packet};

use crate::boxes::{kind, put_box, FourCc, BOX_HEADER_LEN};
use crate::codec::{entry_boxes, Description};
use crate::header::Dimensions;

pub(crate) const FORMAT: FourCc = *b"av01";

/// Converts packets into samples, and follows the sequence headers.
#[derive(Debug, Clone, Default)]
pub(crate) struct Packager {
    /// Content of the `av1C` box for the last key frame.
    record: Vec<u8>,
}

impl Packager {
    /// See [`crate::codec::Packager::package`]. The units that a file should not have are dropped.
    pub(crate) fn package(
        &mut self,
        data: &[u8],
        is_keyframe: bool,
        sample: &mut Vec<u8>,
    ) -> Result<Option<Description>, &'static str> {
        let packet = Packet::parse(data).ok_or("the frame is damaged")?;
        let mut description = None;
        if is_keyframe {
            let header = packet.sequence_header().zip(packet.configuration_record());
            let (header, record) = header.ok_or("a key frame has no sequence header")?;
            if record != self.record {
                let mut config = Vec::new();
                put_box(&mut config, kind::AV1C, |out| out.extend_from_slice(&record));
                description = Some(Description {
                    format: FORMAT,
                    size: Dimensions::new(header.size.width, header.size.height),
                    config,
                });
                self.record = record;
            }
        }
        sample.clear();
        packet.write_sample(sample);
        if sample.is_empty() {
            return Err("the frame has no picture");
        }
        Ok(description)
    }
}

/// The units of a sample entry are not used above this size. They are repeated in front of key frames, and a sequence header
/// has less than 100 bytes.
const MAX_ENTRY_UNITS_LEN: usize = 4096;

/// Returns the units that are in a sample entry, such as the sequence header.
pub(crate) fn entry_units(entry: &[u8]) -> Option<&[u8]> {
    let (_, config) = entry_boxes(entry).find(|(kind, _)| *kind == kind::AV1C)?;
    units_of_record(&config[BOX_HEADER_LEN..]).filter(|units| units.len() <= MAX_ENTRY_UNITS_LEN)
}

/// Converts a sample to a packet, whose key frames have a sequence header. Most files already have it in the samples.
pub(crate) fn unpack(units: &[u8], sample: &[u8], is_keyframe: bool, packet: &mut Vec<u8>) {
    packet.clear();
    if is_keyframe && Packet::parse(sample).is_some_and(|sample| sample.sequence_header().is_none()) {
        packet.extend_from_slice(units);
    }
    packet.extend_from_slice(sample);
}
