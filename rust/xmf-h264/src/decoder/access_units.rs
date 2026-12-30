use super::bits::Payload;
use super::nal::{find_start_code, Unit, UnitKind};
use super::slice_header::{PictureIdentity, SliceHeader};
use super::stream::ParameterSets;

/// The access units of an H.264 file with start codes, returned by [`access_units`].
#[derive(Debug)]
pub struct AccessUnits<'a> {
    stream: &'a [u8],
    /// Position of the next NAL unit, with its start code.
    at: usize,
    sets: ParameterSets,
    payload: Payload,
}

/// Splits an H.264 file with start codes (Annex B, usually `.264` or `.h264`) into packets for [`Decoder::decode`].
///
/// Damaged NAL units stay in the packets, where they are errors for the decoder.
///
/// [`Decoder::decode`]: crate::Decoder::decode
pub fn access_units(stream: &[u8]) -> AccessUnits<'_> {
    AccessUnits {
        stream,
        at: find_start_code(stream).unwrap_or(stream.len()),
        sets: ParameterSets::default(),
        payload: Payload::default(),
    }
}

impl AccessUnits<'_> {
    /// What tells the picture of a slice from the others. `None` for a redundant or damaged slice.
    fn identity(&self, unit: &Unit<'_>) -> Option<PictureIdentity> {
        let (sequence, set) = self.sets.of_slice(&self.payload).ok()?;
        let header = SliceHeader::parse(&mut self.payload.reader(), unit, &sequence, &set).ok()?;
        (!header.is_redundant).then_some(header.picture)
    }
}

impl<'a> Iterator for AccessUnits<'a> {
    type Item = &'a [u8];

    fn next(&mut self) -> Option<&'a [u8]> {
        const START_CODE_LEN: usize = 3;
        /// Comes before the slice that it describes.
        const PREFIX: u8 = 14;
        let start = self.at;
        let mut picture = None;
        // The start of the units that belong to the next slice.
        let mut before_slice = None;
        while self.at < self.stream.len() {
            let start_of_unit = self.at + START_CODE_LEN;
            let rest = &self.stream[start_of_unit..];
            let end = find_start_code(rest).map_or(self.stream.len(), |next| start_of_unit + next);
            if let Some(unit) = Unit::new(&self.stream[start_of_unit..end]) {
                // If there is not enough memory, the unit is like a damaged one.
                let _ = self.payload.set(unit.data);
                match unit.kind {
                    UnitKind::Slice | UnitKind::IdrSlice => {
                        let identity = self.identity(&unit);
                        if picture.is_some() && identity.is_some() && picture != identity {
                            self.at = before_slice.unwrap_or(self.at);
                            return Some(&self.stream[start..self.at]);
                        }
                        picture = picture.or(identity);
                        before_slice = None;
                    }
                    // Supplemental information is before the first slice too, as well as the delimiter.
                    _ if picture.is_some() && matches!(rest[0] & 31, 6..=9) => {
                        return Some(&self.stream[start..self.at]);
                    }
                    UnitKind::SequenceSet | UnitKind::PictureSet => {
                        // The decoder reports the errors.
                        let _ = self.sets.add(unit.kind, &self.payload);
                    }
                    _ if rest[0] & 31 == PREFIX => before_slice = before_slice.or(Some(self.at)),
                    _ => {}
                }
            }
            self.at = end;
        }
        (start < self.at).then(|| &self.stream[start..self.at])
    }
}
