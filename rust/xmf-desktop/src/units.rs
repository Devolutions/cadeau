//! Finds the units of an H.264 stream with start codes.

/// `nal_unit_type` of a slice of a picture that needs others.
const SLICE: u8 = 1;
/// The same for a picture that does not need the previous ones.
const KEY_FRAME_SLICE: u8 = 5;
pub(crate) const SEQUENCE_PARAMETER_SET: u8 = 7;

const START_CODE: [u8; 3] = [0, 0, 1];

/// The units, without the zeros after them.
pub(crate) fn units(stream: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut rest = after_start_code(stream);
    core::iter::from_fn(move || {
        let units = rest?;
        rest = after_start_code(units);
        // The last start code has 3 bytes. The zeros before it are not part of the unit.
        let end = rest.map_or(units.len(), |rest| units.len() - rest.len() - START_CODE.len());
        let last = units[..end].iter().rposition(|&byte| byte != 0);
        Some(&units[..last.map_or(0, |last| last + 1)])
    })
}

/// `nal_unit_type`, unless the unit is empty.
pub(crate) fn unit_type(unit: &[u8]) -> Option<u8> {
    unit.first().map(|header| header & 31)
}

/// Whether the first picture of the stream is a key frame, or `None` if there is no picture. This reads nothing after its start.
pub(crate) fn first_picture(stream: &[u8]) -> Option<bool> {
    let mut rest = after_start_code(stream);
    while let Some(units) = rest {
        match unit_type(units) {
            Some(SLICE) => return Some(false),
            Some(KEY_FRAME_SLICE) => return Some(true),
            _ => rest = after_start_code(units),
        }
    }
    None
}

/// What follows the first start code.
fn after_start_code(stream: &[u8]) -> Option<&[u8]> {
    let start = stream.windows(START_CODE.len()).position(|bytes| bytes == START_CODE)?;
    Some(&stream[start + START_CODE.len()..])
}
