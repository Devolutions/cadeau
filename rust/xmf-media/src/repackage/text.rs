//! Subtitles, which are not in the same form in both types of files.

use xmf_mp4::file::{CodecName, Cue};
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

/// Returns the text of an MP4 file in WebVTT. Its tags are the same in both, but other characters must be written in another way.
pub(super) fn to_webvtt(codec: CodecName, text: &str) -> String {
    const TAGS: [&str; 6] = ["<b>", "</b>", "<i>", "</i>", "<u>", "</u>"];

    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    if codec == CodecName::WebVtt {
        return text;
    }
    let mut output = String::with_capacity(text.len());
    let mut rest = text.as_str();
    while let Some(first) = rest.chars().next() {
        if let Some(tag) = TAGS.iter().find(|tag| rest.starts_with(**tag)) {
            output.push_str(tag);
            rest = &rest[tag.len()..];
            continue;
        }
        match first {
            '&' => output.push_str("&amp;"),
            '<' => output.push_str("&lt;"),
            '>' => output.push_str("&gt;"),
            other => output.push(other),
        }
        rest = &rest[first.len_utf8()..];
    }
    // An empty line would end the text in a WebVTT file.
    let lines: Vec<&str> = output.lines().filter(|line| !line.trim().is_empty()).collect();
    lines.join("\n")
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
        let text = to_webvtt(CodecName::TimedText, "a <i>b</i> & <c>\r\n\r\nd");
        assert_eq!(text, "a <i>b</i> &amp; &lt;c&gt;\nd");
        assert_eq!(to_webvtt(CodecName::WebVtt, "a &amp; <c.x>b</c>"), "a &amp; <c.x>b</c>");
    }
}
