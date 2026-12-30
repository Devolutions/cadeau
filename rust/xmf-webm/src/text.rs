//! Cues of WebVTT tracks.

use crate::MuxError;

/// Purpose of a text track.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum TextKind {
    /// What is said, for people who do not know the language.
    Subtitles,
    /// What is said and heard, for people who cannot hear it.
    Captions,
    /// What the picture shows, to be read aloud.
    Descriptions,
    /// Data for programs, such as events. Players do not show it.
    Metadata,
}

impl TextKind {
    const ALL: [Self; 4] = [Self::Subtitles, Self::Captions, Self::Descriptions, Self::Metadata];

    pub(crate) fn codec_id(self) -> &'static [u8] {
        match self {
            Self::Subtitles => b"D_WEBVTT/SUBTITLES",
            Self::Captions => b"D_WEBVTT/CAPTIONS",
            Self::Descriptions => b"D_WEBVTT/DESCRIPTIONS",
            Self::Metadata => b"D_WEBVTT/METADATA",
        }
    }

    pub(crate) fn from_codec_id(id: &[u8]) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.codec_id() == id)
    }

    /// Track type for the kinds that players show.
    pub(crate) const SUBTITLE_TYPE: u64 = 0x11;
    /// Track type for the other ones.
    pub(crate) const METADATA_TYPE: u64 = 0x21;

    pub(crate) fn track_type(self) -> u64 {
        if self.is_shown() {
            Self::SUBTITLE_TYPE
        } else {
            Self::METADATA_TYPE
        }
    }

    /// Returns whether players show the text on the picture.
    pub(crate) fn is_shown(self) -> bool {
        matches!(self, Self::Subtitles | Self::Captions)
    }
}

/// Text to show, or event, during some time.
///
/// Players take `&` and `<` in subtitles and captions as the start of WebVTT markup: write `&amp;` and `&lt;` for these
/// characters. Programs that convert a track to a WebVTT file cut the text at an empty line, and at `-->`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TextCue<'a> {
    /// Name of the cue, on one line. It is usually empty.
    pub identifier: &'a str,
    /// WebVTT settings that place the text on the picture, such as `line:0`, on one line. They are usually empty.
    pub settings: &'a str,
    /// Text, which can have several lines.
    pub text: &'a str,
}

impl<'a> TextCue<'a> {
    /// Creates a cue without identifier or settings.
    #[must_use]
    pub const fn new(text: &'a str) -> Self {
        Self {
            identifier: "",
            settings: "",
            text,
        }
    }

    /// Reads the data of a frame of a text track. Returns `None` if it is not a cue in UTF-8.
    #[must_use]
    pub fn parse(data: &'a [u8]) -> Option<Self> {
        let (identifier, rest) = split_line(std::str::from_utf8(data).ok()?)?;
        let (settings, text) = split_line(rest)?;
        Some(Self {
            identifier,
            settings,
            text,
        })
    }

    /// Returns the data of the frame.
    pub(crate) fn encode(&self) -> Result<Vec<u8>, MuxError> {
        let has_line_break = |line: &str| line.contains(['\r', '\n']);
        if has_line_break(self.identifier) || has_line_break(self.settings) {
            return Err(MuxError::InvalidFrame(
                "the identifier or the settings of a cue have two lines",
            ));
        }
        let mut data = Vec::with_capacity(self.identifier.len() + self.settings.len() + self.text.len() + 2);
        data.extend_from_slice(self.identifier.as_bytes());
        data.push(b'\n');
        data.extend_from_slice(self.settings.as_bytes());
        data.push(b'\n');
        data.extend_from_slice(self.text.as_bytes());
        Ok(data)
    }
}

/// Splits a text after its first line, which can end as on any system.
fn split_line(text: &str) -> Option<(&str, &str)> {
    let end = text.find(['\r', '\n'])?;
    let (line, rest) = text.split_at(end);
    let rest = rest.strip_prefix("\r\n").or_else(|| rest.get(1..))?;
    Some((line, rest))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cues_are_read_as_they_were_written() {
        for cue in [
            TextCue::default(),
            TextCue::new("one\ntwo\n\nthree"),
            TextCue {
                identifier: "7",
                settings: "line:0 align:start",
                text: "é",
            },
        ] {
            let data = cue.encode().expect("the cue is valid");
            assert_eq!(TextCue::parse(&data), Some(cue));
        }
        assert_eq!(TextCue::new("a").encode().expect("the cue is valid"), b"\n\na");
    }

    #[test]
    fn lines_can_end_as_on_any_system() {
        let expected = TextCue {
            identifier: "id",
            settings: "",
            text: "a\r\nb",
        };
        for data in ["id\r\n\r\na\r\nb", "id\r\ra\r\nb", "id\n\na\r\nb"] {
            assert_eq!(TextCue::parse(data.as_bytes()), Some(expected), "{data:?}");
        }
    }

    #[test]
    fn other_data_is_not_a_cue() {
        for data in [&b""[..], b"text", b"\ntext", b"\n\n\xFF"] {
            assert_eq!(TextCue::parse(data), None);
        }
        let cue = TextCue {
            identifier: "two\nlines",
            ..TextCue::default()
        };
        assert!(cue.encode().is_err());
    }
}
