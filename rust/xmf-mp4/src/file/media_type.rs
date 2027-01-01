//! Names of the codecs with their profile and level, which browsers and players need before they have the file.

use std::fmt::Write;

use super::{CodecName, SampleEntry};
use crate::boxes::kind;

/// Reads the bits of a few bytes, those after the end are zero.
struct Bits<'a> {
    bytes: &'a [u8],
    position: usize,
}

impl Bits<'_> {
    fn read(&mut self, count: usize) -> u32 {
        (0..count).fold(0, |value, _| {
            let byte = self.bytes.get(self.position / 8).copied().unwrap_or(0);
            let bit = byte >> (7 - self.position % 8) & 1;
            self.position += 1;
            value << 1 | u32::from(bit)
        })
    }
}

/// Formats bytes as digits, without the zero bytes at the end: `.B0`, for the limits of HEVC.
fn constraints(bytes: &[u8]) -> String {
    let len = bytes.iter().rposition(|byte| *byte != 0).map_or(0, |last| last + 1);
    bytes[..len].iter().fold(String::new(), |mut text, byte| {
        let _ = write!(text, ".{byte:X}");
        text
    })
}

fn hevc(config: &[u8]) -> Option<String> {
    let config = config.get(..13)?;
    let space = ["", "A", "B", "C"][usize::from(config[1] >> 6)];
    let profile = config[1] & 0x1F;
    let tier = if config[1] & 0x20 == 0 { 'L' } else { 'H' };
    let compatible = u32::from_be_bytes([config[2], config[3], config[4], config[5]]).reverse_bits();
    let constraints = constraints(&config[6..12]);
    Some(format!(
        "{space}{profile}.{compatible:X}.{tier}{}{constraints}",
        config[12]
    ))
}

fn av1(config: &[u8]) -> Option<String> {
    let mut bits = Bits {
        bytes: config.get(1..3)?,
        position: 0,
    };
    let (profile, level) = (bits.read(3), bits.read(5));
    let tier = if bits.read(1) == 0 { 'M' } else { 'H' };
    let depth = match (bits.read(1), bits.read(1)) {
        (0, _) => 8,
        (_, 1) if profile == 2 => 12,
        _ => 10,
    };
    Some(format!("{profile}.{level:02}{tier}.{depth:02}"))
}

fn vpx(config: &[u8]) -> Option<String> {
    let config = config.get(4..10)?;
    let (profile, level, depth) = (config[0], config[1], config[2] >> 4);
    Some(format!("{profile:02}.{level:02}.{depth:02}"))
}

/// Returns the object type of an `AudioSpecificConfig`.
fn aac_object_type(config: &[u8]) -> u32 {
    const MORE: u32 = 31;

    let mut bits = Bits {
        bytes: config,
        position: 0,
    };
    match bits.read(5) {
        MORE => 32 + bits.read(6),
        0 => 2, // It is damaged. Nearly all files are so.
        object_type => object_type,
    }
}

/// Returns the profile and the level of MPEG-4 part 2, which follow a start code.
fn mpeg4_profile(config: &[u8]) -> u8 {
    const SIMPLE_PROFILE: u8 = 1;
    const SEQUENCE: [u8; 4] = [0, 0, 1, 0xB0];
    let start = config.windows(SEQUENCE.len()).position(|bytes| *bytes == SEQUENCE);
    let profile = start.and_then(|start| config.get(start + SEQUENCE.len()));
    profile.copied().unwrap_or(SIMPLE_PROFILE)
}

impl SampleEntry {
    /// Returns the codec as in the `codecs` parameter of a media type, which `MediaSource.isTypeSupported` and playlists need, such as
    /// `avc1.64001f`, `av01.0.08M.08` or `mp4a.40.2`.
    ///
    /// For codecs without a profile, and when the profile is not known, this is only the name.
    #[must_use]
    pub fn media_type_codec(&self) -> String {
        // The type comes from the file, which can have any bytes.
        let format = self.format().map(|byte| match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' => char::from(byte),
            _ => '_',
        });
        let format = String::from_iter(format);
        let config = self.config_box();
        let with = |details: Option<String>| details.map_or(format.clone(), |details| format!("{format}.{details}"));
        let content = |expected| config.filter(|(kind, _)| *kind == expected).map(|(_, content)| content);
        match self.codec() {
            CodecName::H264 => {
                let config = content(kind::AVCC).and_then(|config| config.get(1..4));
                with(config.map(|bytes| bytes.iter().map(|byte| format!("{byte:02x}")).collect()))
            }
            CodecName::Hevc => with(content(*b"hvcC").and_then(hevc)),
            CodecName::Av1 => with(content(kind::AV1C).and_then(av1)),
            CodecName::Vp8 | CodecName::Vp9 => with(content(kind::VPCC).and_then(vpx)),
            CodecName::Opus => "opus".to_owned(),
            CodecName::Flac => "flac".to_owned(),
            _ => match self.stream_descriptor() {
                Some(stream) => {
                    let object_type = stream.object_type;
                    let config = stream.config.unwrap_or_default();
                    match object_type {
                        0x40 => format!("mp4a.40.{}", aac_object_type(config)),
                        0x20 => format!("mp4v.20.{}", mpeg4_profile(config)),
                        _ => format!("{format}.{object_type:02X}"),
                    }
                }
                None => format,
            },
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)] // A panic is how a test fails.
mod tests {
    use super::*;

    #[test]
    fn profiles_and_levels_are_told() {
        // Main 10, level 5.1, with the limits of a usual encoder.
        let config = [1, 2, 0x20, 0, 0, 0, 0xB0, 0, 0, 0, 0, 0, 153];
        assert_eq!(hevc(&config).unwrap(), "2.4.L153.B0");
        assert_eq!(hevc(&config[..12]), None);
        assert_eq!(av1(&[0x81, 0x08, 0x0C]).unwrap(), "0.08M.08");
        assert_eq!(av1(&[0x81, 0x4D, 0xE0]).unwrap(), "2.13H.12");
        assert_eq!(vpx(&[1, 0, 0, 0, 2, 41, 0xA2, 9, 16, 9]).unwrap(), "02.41.10");
        assert_eq!(aac_object_type(&[0x12, 0x10]), 2);
        assert_eq!(aac_object_type(&[0xF9, 0x40]), 42);
        assert_eq!(aac_object_type(&[]), 2);
        assert_eq!(mpeg4_profile(&[0, 0, 1, 0xB0, 0xF3, 0]), 0xF3);
        assert_eq!(mpeg4_profile(&[0, 0, 1]), 1);
    }
}
