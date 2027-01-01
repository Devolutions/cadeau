//! Subtitles, which are not in the same form in both types of files.

use xmf_mp4::file::Cue;
use xmf_webm::{CodecId, TextCue};

/// Returns a text of a Matroska file for an MP4 file.
pub(super) fn to_cue(codec: &CodecId, data: &[u8], start: i64, end: i64) -> Option<Cue> {
    let mut cue = Cue::default();
    (cue.start, cue.end) = (start, end);
    if *codec == CodecId::Srt {
        cue.text = without_overrides(&String::from_utf8_lossy(data));
    } else {
        let parts = TextCue::parse(data)?;
        cue.id = parts.identifier.to_owned();
        cue.settings = parts.settings.to_owned();
        cue.text = parts.text.to_owned();
    }
    cue.text.truncate(cue.text.trim_end_matches(['\r', '\n', '\0']).len());
    (!cue.text.is_empty()).then_some(cue)
}

/// Removes what some programs write in SRT files to place the text, such as `{\an8}`.
fn without_overrides(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("{\\") {
        let Some(len) = rest[start..].find('}') else {
            break;
        };
        output.push_str(&rest[..start]);
        rest = &rest[start + len + 1..];
    }
    output.push_str(rest);
    output
}

#[cfg(test)]
#[allow(clippy::unwrap_used)] // A panic is how a test fails.
mod tests {
    use super::*;

    #[test]
    fn texts_are_converted() {
        let cue = to_cue(&CodecId::Srt, b"{\\an8}a <i>b</i> {c}\r\n", 1, 2).unwrap();
        assert_eq!((cue.start, cue.end, cue.text.as_str()), (1, 2, "a <i>b</i> {c}"));
        assert_eq!(to_cue(&CodecId::Srt, b"{\\an8}", 1, 2), None);
        assert_eq!(to_cue(&CodecId::Srt, b"a {\\b", 1, 2).unwrap().text, "a {\\b");
        let codec = CodecId::WebVtt(xmf_webm::TextKind::Subtitles);
        let cue = to_cue(&codec, b"7\nline:0\na &amp; b", 1, 2).unwrap();
        assert_eq!(
            (cue.id.as_str(), cue.settings.as_str(), cue.text.as_str()),
            ("7", "line:0", "a &amp; b")
        );
        assert_eq!(to_cue(&codec, b"a", 1, 2), None);
    }
}
