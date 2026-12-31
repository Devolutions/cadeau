//! Converts the text of SRT files to WebVTT.

/// Tag at the start of a text.
enum Tag {
    /// WebVTT has the same one.
    Same(&'static str),
    LineBreak,
    /// WebVTT has nothing like it.
    Unknown,
}

/// Tags with the same meaning in both formats.
const SAME_TAGS: [(&str, &str); 6] = [
    ("b", "<b>"),
    ("/b", "</b>"),
    ("i", "<i>"),
    ("/i", "</i>"),
    ("u", "<u>"),
    ("/u", "</u>"),
];

/// Converts a subtitle. The result is empty when there is nothing to show.
///
/// Tags are only those that players know in SRT files. Anything else that looks like one is text, and is shown as it is.
pub(crate) fn to_webvtt(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(first) = rest.chars().next() {
        let tag = match first {
            '<' => read_tag(rest),
            '{' => read_override(rest),
            _ => None,
        };
        if let Some((tag, after)) = tag {
            match tag {
                Tag::Same(tag) => output.push_str(tag),
                Tag::LineBreak => output.push('\n'),
                Tag::Unknown => {}
            }
            rest = after;
            continue;
        }
        match first {
            '&' => output.push_str("&amp;"),
            '<' => output.push_str("&lt;"),
            // An arrow would end the text in a WebVTT file.
            '>' => output.push_str("&gt;"),
            '\r' => output.push('\n'),
            '\0' => {}
            other => output.push(other),
        }
        rest = &rest[first.len_utf8()..];
    }
    // An empty line would end the text in a WebVTT file too. This also removes those that "\r\n" gave.
    let lines: Vec<&str> = output.lines().filter(|line| !line.trim().is_empty()).collect();
    lines.join("\n")
}

/// Reads a tag such as `<i>` or `<font color="#ffffff">`, and returns what follows.
fn read_tag(text: &str) -> Option<(Tag, &str)> {
    let (tag, after) = text.strip_prefix('<')?.split_once('>')?;
    let name_end = tag.find(char::is_whitespace).unwrap_or(tag.len());
    let name = tag[..name_end].to_ascii_lowercase();
    let same = SAME_TAGS.iter().find(|(known, _)| *known == name);
    let tag = match (same, name.as_str()) {
        (Some((_, tag)), _) => Tag::Same(tag),
        (None, "br" | "br/") => Tag::LineBreak,
        (None, "font" | "/font" | "s" | "/s") => Tag::Unknown,
        _ => return None,
    };
    Some((tag, after))
}

/// Reads settings such as `{\an8}`, which come from another format and place the text.
fn read_override(text: &str) -> Option<(Tag, &str)> {
    let (_, after) = text.strip_prefix("{\\")?.split_once('}')?;
    Some((Tag::Unknown, after))
}

#[cfg(test)]
mod tests {
    use super::to_webvtt;

    #[test]
    fn only_the_tags_of_webvtt_are_kept() {
        for (srt, webvtt) in [
            ("Hello", "Hello"),
            ("<i>One</i>\r\n<B>two</B>", "<i>One</i>\n<b>two</b>"),
            (
                "<font color=\"#ff0000\">red</font> <u>line</u> <s>no</s>",
                "red <u>line</u> no",
            ),
            ("{\\an8}top {not a tag}", "top {not a tag}"),
            ("one<br>two<br />three", "one\ntwo\nthree"),
            ("a < b && c > d", "a &lt; b &amp;&amp; c &gt; d"),
            ("<name> --> <i", "&lt;name&gt; --&gt; &lt;i"),
            ("{\\an8", "{\\an8"),
            ("\n\none\n\n \ntwo\n", "one\ntwo"),
            ("é<i>è</i>\0", "é<i>è</i>"),
            ("", ""),
            (" \r\n", ""),
        ] {
            assert_eq!(to_webvtt(srt), webvtt, "{srt:?}");
        }
    }
}
