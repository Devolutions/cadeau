//! Events: the samples of a text track of 3GPP TS 26.245 (`tx3g`).
//!
//! Each one is a text whose first line is the kind of the event.

use crate::boxes::{kind, put_box, put_u16, put_u32, FourCc};

/// Type of the sample entry.
pub(crate) const TEXT_FORMAT: FourCc = *b"tx3g";

/// Name of the track, which makes it different from subtitles.
pub(crate) const TRACK_NAME: &[u8] = b"Events";

/// Sample without a text.
pub(crate) const EMPTY_SAMPLE: [u8; 2] = [0; 2];

/// Splits the text of an event into its kind and the rest.
pub(crate) fn split(data: &[u8]) -> Option<(&str, &str)> {
    let (kind, text) = std::str::from_utf8(data).ok()?.split_once('\n')?;
    (!kind.is_empty() && !kind.contains('\r')).then_some((kind, text))
}

/// Returns the sample for a text, or `None` if it is too long.
pub(crate) fn to_sample(data: &[u8]) -> Option<Vec<u8>> {
    let len = u16::try_from(data.len()).ok()?;
    Some([&len.to_be_bytes(), data].concat())
}

/// Returns the text of a sample. Boxes about its style can follow it.
pub(crate) fn from_sample(sample: &[u8]) -> Option<&[u8]> {
    let (len, rest) = (sample.get(..2)?, &sample[2..]);
    rest.get(..usize::from(u16::from_be_bytes([len[0], len[1]])))
}

/// Encodes the sample entry: small white texts at the bottom, if someone shows them.
pub(crate) fn encode_entry() -> Vec<u8> {
    const CENTER: u8 = 1;
    const BOTTOM: u8 = 0xFF;
    const WHITE: u32 = u32::MAX;
    const FONT_ID: u16 = 1;
    const FONT_SIZE: u8 = 18;
    const FONT: &[u8; 10] = b"Sans-Serif";

    let mut entry = Vec::new();
    put_box(&mut entry, TEXT_FORMAT, |out| {
        out.extend_from_slice(&[0; 6]);
        put_u16(out, 1); // Data reference.
        put_u32(out, 0); // Display flags.
        out.extend_from_slice(&[CENTER, BOTTOM]);
        put_u32(out, 0); // Transparent background.
        out.extend_from_slice(&[0; 8]); // Position.
        out.extend_from_slice(&[0; 4]); // The style is for the whole text.
        put_u16(out, FONT_ID);
        out.extend_from_slice(&[0, FONT_SIZE]);
        put_u32(out, WHITE);
        put_box(out, kind::FTAB, |out| {
            put_u16(out, 1);
            put_u16(out, FONT_ID);
            out.push(10); // Length of the name.
            out.extend_from_slice(FONT);
        });
    });
    entry
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_have_a_kind_and_a_text() {
        assert_eq!(split(b"window\nNotepad"), Some(("window", "Notepad")));
        assert_eq!(split(b"a\n"), Some(("a", "")));
        assert_eq!(split(b"a\nb\n\nc"), Some(("a", "b\n\nc")));
        for data in [b"".as_slice(), b"window", b"\nNotepad", b"a\r\nb", b"a\n\xFF"] {
            assert_eq!(split(data), None, "{data:?}");
        }
    }

    #[test]
    fn texts_are_the_same_after_a_sample() {
        let longest = vec![b'a'; 65_535];
        for data in [b"".as_slice(), b"a\nb", &longest] {
            let mut sample = to_sample(data).expect("a short text");
            assert_eq!(from_sample(&sample), Some(data));
            sample.extend_from_slice(b"\0\0\0\x08styl");
            assert_eq!(from_sample(&sample), Some(data));
            assert!(data.is_empty() || from_sample(&sample[..=data.len()]).is_none());
        }
        assert_eq!(to_sample(&vec![0; 65_536]), None);
        assert_eq!(from_sample(&[0]), None);
    }
}
