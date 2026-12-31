//! Converts the WebVTT texts of Matroska files to those of WebM files.
//!
//! Both have WebVTT, but not at the same place in the file. This follows
//! <https://www.matroska.org/technical/subtitles.html#webvtt>.

use std::fmt::Write;

use crate::header::BlockAddition;

/// Codec ID of the tracks to convert.
pub(crate) const CODEC_ID: &[u8] = b"S_TEXT/WEBVTT";

const MS_PER_SECOND: u64 = 1_000;
const NS_PER_MS: u64 = 1_000_000;

/// Makes the data of a WebM frame, which [`TextCue::parse`](crate::TextCue::parse) reads.
///
/// `text` is the data of the frame, and `additions` come with it: the first one has the settings, the identifier, and comments, each
/// on their lines. The times inside the text start from the one of the frame, and become those of the whole file.
pub(crate) fn to_webm(text: &[u8], additions: &[BlockAddition], timestamp_ns: u64) -> Vec<u8> {
    let details = additions.iter().find(|addition| addition.id == 1);
    let details = details.map(|addition| String::from_utf8_lossy(&addition.data));
    let mut details = details.as_deref().unwrap_or_default().lines();
    let settings = details.next().unwrap_or_default();
    let identifier = details.next().unwrap_or_default();
    // A line break of another kind would move what follows to another part.
    let to_line = |line: &str| line.replace('\r', " ");
    let text = move_times(&String::from_utf8_lossy(text), timestamp_ns / NS_PER_MS);
    format!("{}\n{}\n{text}", to_line(identifier), to_line(settings)).into_bytes()
}

/// Adds a time to those of a text, such as `<00:01.500>`, which tell when a part of it appears.
fn move_times(text: &str, offset_ms: u64) -> String {
    let mut output = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('<') {
        let (before, tag) = rest.split_at(start);
        output.push_str(before);
        let time = tag[1..].split_once('>').and_then(|(time, after)| {
            let time_ms = parse_time(time)?.checked_add(offset_ms)?;
            Some((time_ms, after))
        });
        rest = match time {
            Some((time_ms, after)) => {
                push_time(&mut output, time_ms);
                after
            }
            None => {
                output.push('<');
                &tag[1..]
            }
        };
    }
    output.push_str(rest);
    output
}

/// Reads a time such as `00:01.500` or `00:00:01.500`, in milliseconds.
fn parse_time(time: &str) -> Option<u64> {
    let (time, ms) = time.split_once('.')?;
    let mut parts = time.rsplit(':');
    let seconds = parse_digits(parts.next()?, 2..=2)?;
    let minutes = parse_digits(parts.next()?, 2..=2)?;
    // More digits than this would be thousands of years.
    let hours = parts.next().map_or(Some(0), |hours| parse_digits(hours, 2..=8))?;
    let is_valid = seconds < 60 && minutes < 60 && parts.next().is_none();
    let ms = parse_digits(ms, 3..=3).filter(|_| is_valid)?;
    Some(((hours * 60 + minutes) * 60 + seconds) * MS_PER_SECOND + ms)
}

fn parse_digits(text: &str, len: std::ops::RangeInclusive<usize>) -> Option<u64> {
    let is_number = len.contains(&text.len()) && text.bytes().all(|byte| byte.is_ascii_digit());
    text.parse().ok().filter(|_| is_number)
}

fn push_time(output: &mut String, time_ms: u64) {
    let seconds = time_ms / MS_PER_SECOND;
    // Writing to a string never fails.
    let _ = write!(
        output,
        "<{:02}:{:02}:{:02}.{:03}>",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60,
        time_ms % MS_PER_SECOND,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TextCue;

    fn convert(text: &str, details: Option<&str>) -> Vec<u8> {
        let addition = |data: &str| BlockAddition {
            id: 1,
            data: data.as_bytes().to_vec(),
        };
        let additions: Vec<_> = details.map(addition).into_iter().collect();
        to_webm(text.as_bytes(), &additions, 3_600_500 * NS_PER_MS)
    }

    #[test]
    fn parts_are_put_in_order() {
        for (details, settings, identifier) in [
            (None, "", ""),
            (Some(""), "", ""),
            (Some("line:0"), "line:0", ""),
            (Some("line:0 align:start\nintro\n"), "line:0 align:start", "intro"),
            (Some("\r\nintro\r\nNOTE comment\r\n"), "", "intro"),
            (Some("a\rb\nc"), "a b", "c"),
        ] {
            let data = convert("one\ntwo", details);
            let expected = TextCue {
                identifier,
                settings,
                text: "one\ntwo",
            };
            assert_eq!(TextCue::parse(&data), Some(expected), "{details:?}");
        }
    }

    #[test]
    fn times_are_those_of_the_file() {
        for (text, expected) in [
            ("a <00:00:01.000><b>b</b>", "a <01:00:01.500><b>b</b>"),
            ("<00:01.000>a<59:59.999>", "<01:00:01.500>a<02:00:00.499>"),
            ("<100:00:00.000>", "<101:00:00.500>"),
        ] {
            assert_eq!(move_times(text, 3_600_500), expected);
        }
        for text in [
            "",
            "<",
            "<<",
            "a < b > c",
            "<é>",
            "<00:01>",
            "<0:01.000>",
            "<00:60.000>",
            "<00:01.0>",
            "<+0:01.000>",
            "<00:00:00:01.000>",
            "<999999999:00:00.000>",
        ] {
            assert_eq!(move_times(text, 1), text);
        }
    }
}
