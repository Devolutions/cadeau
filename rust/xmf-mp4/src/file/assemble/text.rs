//! Subtitles: the packets of `tx3g` and `wvtt`, which show all the texts that are on the screen at the same time.

use crate::boxes::{boxes, put_box, put_u16, put_u32, to_u32, BOX_HEADER_LEN};
use crate::file::CodecName;

/// Number of the only font of the files made here.
pub(super) const FONT_ID: u16 = 1;

/// Limit on the number of texts in a packet.
const MAX_CUES: usize = 256;

/// Limit on the number of parts with their own style in a text.
const MAX_STYLES: usize = 4096;

const BOLD: u8 = 1;
const ITALIC: u8 = 2;
const UNDERLINE: u8 = 4;

/// The tags for the styles, in the order in which they are written.
const TAGS: [(char, u8); 3] = [('b', BOLD), ('i', ITALIC), ('u', UNDERLINE)];

/// A text that is shown for some time.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Cue {
    /// When it is shown, in units of the track.
    pub start: i64,
    /// When it is no longer shown, in units of the track.
    pub end: i64,
    /// Name of the text, which only WebVTT has.
    pub id: String,
    /// Where it is shown, in the form of WebVTT, such as `line:0`. Other formats do not have it.
    pub settings: String,
    /// The text, with tags such as `<i>`. For WebVTT, this is exactly what follows the times in its files, which also have
    /// `&amp;` and `&lt;`.
    pub text: String,
}

impl Cue {
    /// Returns the text as in a WebVTT file. `codec` is that of the track. Its tags are the same in all of them, but other characters must be written in
    /// another way.
    #[must_use]
    pub fn to_webvtt(&self, codec: CodecName) -> String {
        const TAGS: [&str; 6] = ["<b>", "</b>", "<i>", "</i>", "<u>", "</u>"];

        let text = self.text.replace("\r\n", "\n").replace('\r', "\n");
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
}

/// Writes a style: the characters it is for, in the order of the text, and how they are.
pub(super) fn put_style(out: &mut Vec<u8>, start: u16, end: u16, face: u8) {
    const SIZE: u8 = 18;
    const WHITE: [u8; 4] = [0xFF; 4];

    put_u16(out, start);
    put_u16(out, end);
    put_u16(out, FONT_ID);
    out.extend_from_slice(&[face, SIZE]);
    out.extend_from_slice(&WHITE);
}

/// Makes the packet that shows texts at the same time, each with its number. Without any text, it shows nothing.
///
/// Returns `None` if they are too long for the format.
pub(super) fn encode(codec: CodecName, cues: &[(u32, &Cue)]) -> Option<Vec<u8>> {
    match codec {
        CodecName::WebVtt => Some(encode_webvtt(cues)),
        _ => encode_timed_text(cues),
    }
}

fn encode_webvtt(cues: &[(u32, &Cue)]) -> Vec<u8> {
    let mut packet = Vec::new();
    for (number, cue) in cues {
        put_box(&mut packet, *b"vttc", |out| {
            // A text that is in several packets has the same number in all of them.
            put_box(out, *b"vsid", |out| put_u32(out, *number));
            for (kind, text) in [(*b"iden", &cue.id), (*b"sttg", &cue.settings), (*b"payl", &cue.text)] {
                if !text.is_empty() || &kind == b"payl" {
                    put_box(out, kind, |out| out.extend_from_slice(text.as_bytes()));
                }
            }
        });
    }
    if cues.is_empty() {
        put_box(&mut packet, *b"vtte", |_| {});
    }
    packet
}

fn encode_timed_text(cues: &[(u32, &Cue)]) -> Option<Vec<u8>> {
    let mut text = StyledText::default();
    for (position, (_, cue)) in cues.iter().enumerate() {
        if position > 0 {
            text.push('\n', 0);
        }
        text.push_markup(&cue.text);
    }
    let mut packet = Vec::new();
    put_u16(&mut packet, u16::try_from(text.text.len()).ok()?);
    packet.extend_from_slice(text.text.as_bytes());
    if !text.styles.is_empty() {
        put_box(&mut packet, *b"styl", |out| {
            put_u16(out, u16::try_from(text.styles.len()).unwrap_or(u16::MAX));
            for (start, end, face) in &text.styles {
                put_style(out, *start, *end, *face);
            }
        });
    }
    Some(packet)
}

/// A text without tags, and the styles of its parts.
#[derive(Debug, Default)]
struct StyledText {
    text: String,
    /// Number of characters. It stops at the limit, above which the text is refused.
    len: u16,
    styles: Vec<(u16, u16, u8)>,
}

impl StyledText {
    fn push(&mut self, character: char, face: u8) {
        self.text.push(character);
        let start = self.len;
        self.len = self.len.saturating_add(1);
        let is_full = self.styles.len() == MAX_STYLES;
        match self.styles.last_mut() {
            Some((_, end, last)) if *last == face && *end == start => *end = self.len,
            _ if face == 0 || is_full => {}
            _ => self.styles.push((start, self.len, face)),
        }
    }

    /// Adds a text with tags. Those for which there is no style are left out.
    fn push_markup(&mut self, mut text: &str) {
        let mut face = 0;
        while let Some(character) = text.chars().next() {
            if let Some((change, after)) = parse_tag(text) {
                match change {
                    Some((style, true)) => face |= style,
                    Some((style, false)) => face &= !style,
                    None => {}
                }
                text = after;
            } else {
                text = &text[character.len_utf8()..];
                if character != '\r' {
                    self.push(character, face);
                }
            }
        }
    }

    /// Returns the text with tags.
    fn into_markup(self) -> String {
        if self.styles.is_empty() {
            return self.text;
        }
        let mut markup = String::with_capacity(self.text.len() + 16);
        let mut styles = self.styles.into_iter().peekable();
        let mut current = None;
        let close = |markup: &mut String, face: u8| {
            for (name, _) in TAGS.iter().rev().filter(|(_, style)| face & style != 0) {
                markup.extend(['<', '/', *name, '>']);
            }
        };
        for (position, character) in (0u32..).zip(self.text.chars()) {
            if let Some((_, face)) = current.filter(|(end, _)| *end <= position) {
                close(&mut markup, face);
                current = None;
            }
            while current.is_none() {
                let Some((_, end, face)) = styles.next_if(|(start, ..)| u32::from(*start) <= position) else {
                    break;
                };
                if u32::from(end) > position && TAGS.iter().any(|(_, style)| face & style != 0) {
                    for (name, _) in TAGS.iter().filter(|(_, style)| face & style != 0) {
                        markup.extend(['<', *name, '>']);
                    }
                    current = Some((u32::from(end), face));
                }
            }
            markup.push(character);
        }
        if let Some((_, face)) = current {
            close(&mut markup, face);
        }
        markup
    }
}

/// A style, and whether it starts or ends. Absent for a tag without a style.
type StyleChange = Option<(u8, bool)>;

/// Reads a tag at the start of a text. Returns what it changes, and what follows it.
fn parse_tag(text: &str) -> Option<(StyleChange, &str)> {
    const MAX_TAG_LEN: usize = 256;
    const WITHOUT_STYLE: [&str; 7] = ["font", "s", "c", "v", "ruby", "rt", "lang"];

    let tag = text.strip_prefix('<')?;
    let len = tag.bytes().take(MAX_TAG_LEN).position(|byte| byte == b'>')?;
    let (tag, after) = (&tag[..len], &tag[len + 1..]);
    let (tag, is_start) = match tag.strip_prefix('/') {
        Some(tag) => (tag, false),
        None => (tag, true),
    };
    let name = tag.split([' ', '.', '\t', '\n']).next()?.to_ascii_lowercase();
    for (letter, style) in TAGS {
        if name.len() == 1 && name.starts_with(letter) {
            return Some((Some((style, is_start)), after));
        }
    }
    WITHOUT_STYLE.contains(&name.as_str()).then_some((None, after))
}

/// Reads the texts of packets, and joins those that are in several packets.
///
/// It is for the codecs [`CodecName::TimedText`], [`CodecName::QuickTimeText`] and [`CodecName::WebVtt`].
#[derive(Debug)]
pub struct CueDecoder {
    codec: CodecName,
    /// The texts of the last packet, which the next one can continue.
    last: Vec<(Option<u32>, Cue)>,
}

impl CueDecoder {
    /// Creates a decoder for a codec. Returns `None` for other codecs than those above.
    #[must_use]
    pub fn new(codec: CodecName) -> Option<Self> {
        let is_text = matches!(
            codec,
            CodecName::TimedText | CodecName::QuickTimeText | CodecName::WebVtt
        );
        is_text.then(|| Self {
            codec,
            last: Vec::new(),
        })
    }

    /// Reads a packet that is shown from `start` to `end`. Returns the texts that ended before it.
    ///
    /// What is damaged is left out.
    pub fn push(&mut self, start: i64, end: i64, packet: &[u8]) -> Vec<Cue> {
        let mut cues = match self.codec {
            CodecName::WebVtt => decode_webvtt(packet),
            _ => vec![(None, Cue::text(decode_timed_text(packet)))],
        };
        cues.retain(|(_, cue)| !cue.text.is_empty());
        for (number, cue) in &mut cues {
            (cue.start, cue.end) = (start, end);
            let is_same = |(other, last): &(Option<u32>, Cue)| {
                number.is_some()
                    && other == number
                    && last.end == start
                    && (&last.id, &last.settings, &last.text) == (&cue.id, &cue.settings, &cue.text)
            };
            if let Some(position) = self.last.iter().position(is_same) {
                cue.start = self.last.swap_remove(position).1.start;
            }
        }
        let mut ended = std::mem::replace(&mut self.last, cues);
        ended.sort_by_key(|(_, cue)| cue.start);
        ended.into_iter().map(|(_, cue)| cue).collect()
    }

    /// Returns the texts of the last packet. This must be called after all the packets.
    pub fn finish(&mut self) -> Vec<Cue> {
        self.push(0, 0, &[])
    }
}

impl Cue {
    fn text(text: String) -> Self {
        Self {
            text,
            ..Self::default()
        }
    }
}

fn decode_webvtt(packet: &[u8]) -> Vec<(Option<u32>, Cue)> {
    let found = boxes(packet).filter(|(kind, _)| kind == b"vttc").take(MAX_CUES);
    let cues = found.map(|(_, content)| {
        let mut number = None;
        let mut cue = Cue::default();
        for (kind, content) in boxes(&content[BOX_HEADER_LEN..]) {
            let content = &content[BOX_HEADER_LEN..];
            let text = || String::from_utf8_lossy(content).into_owned();
            match &kind {
                b"vsid" => number = content.try_into().ok().map(u32::from_be_bytes),
                b"iden" => cue.id = text(),
                b"sttg" => cue.settings = text(),
                b"payl" => cue.text = text(),
                _ => {}
            }
        }
        (number, cue)
    });
    cues.collect()
}

/// Returns the text of a packet, without its style.
pub(in crate::file) fn plain_text(codec: CodecName, packet: &[u8]) -> String {
    if codec == CodecName::WebVtt {
        let mut cues = decode_webvtt(packet).into_iter();
        return cues.next().map(|(_, cue)| cue.text).unwrap_or_default();
    }
    let len = packet.get(..2).map_or(0, |len| u16::from_be_bytes([len[0], len[1]]));
    let text = packet.get(2..).unwrap_or_default();
    decode_text(&text[..text.len().min(len.into())])
}

fn decode_timed_text(packet: &[u8]) -> String {
    const STYLE_LEN: usize = 12;

    let Some((len, rest)) = packet.get(..2).zip(packet.get(2..)) else {
        return String::new();
    };
    let len = usize::from(u16::from_be_bytes([len[0], len[1]])).min(rest.len());
    let (text, modifiers) = rest.split_at(len);
    let mut text = StyledText {
        text: decode_text(text),
        ..StyledText::default()
    };
    let styles = boxes(modifiers).filter(|(kind, _)| kind == b"styl");
    for (_, content) in styles.take(1) {
        let records = content.get(BOX_HEADER_LEN + 2..).unwrap_or_default();
        for record in records.chunks_exact(STYLE_LEN).take(MAX_STYLES) {
            let number = |at: usize| u16::from_be_bytes([record[at], record[at + 1]]);
            text.styles.push((number(0), number(2), record[6]));
        }
    }
    text.styles.sort_by_key(|(start, ..)| *start);
    text.into_markup()
}

/// Decodes a text, which has a mark at its start if it is not in UTF-8.
fn decode_text(bytes: &[u8]) -> String {
    let decode = |bytes: &[u8], unit: fn([u8; 2]) -> u16| {
        let units: Vec<_> = bytes.chunks_exact(2).map(|pair| unit([pair[0], pair[1]])).collect();
        String::from_utf16_lossy(&units)
    };
    match bytes {
        [0xFE, 0xFF, rest @ ..] => decode(rest, u16::from_be_bytes),
        [0xFF, 0xFE, rest @ ..] => decode(rest, u16::from_le_bytes),
        _ => String::from_utf8_lossy(bytes).into_owned(),
    }
}

/// Groups texts into packets that follow each other. Returns when each one starts and ends, and the packet.
///
/// Returns `None` if the packets are too long, or too many texts are shown at the same time.
pub(super) fn packets(codec: CodecName, mut cues: Vec<Cue>) -> Option<Vec<(i64, i64, Vec<u8>)>> {
    /// A text is there again each time another one starts or ends during it.
    const MAX_LEN: usize = 64 * 1024 * 1024;

    cues.retain(|cue| cue.end > cue.start);
    cues.sort_by_key(|cue| cue.start);
    let mut packets = Vec::new();
    let mut total_len = 0;
    let mut shown: Vec<(u32, &Cue)> = Vec::new();
    let mut waiting = cues.iter().enumerate().peekable();
    let mut time = waiting.peek().map_or(0, |(_, cue)| cue.start);
    loop {
        shown.retain(|(_, cue)| cue.end > time);
        while let Some((number, cue)) = waiting.next_if(|(_, cue)| cue.start <= time) {
            shown.push((to_u32(number), cue));
        }
        let ends = shown.iter().map(|(_, cue)| cue.end);
        let start = waiting.peek().map(|(_, cue)| cue.start);
        let Some(next) = ends.chain(start).min() else {
            return Some(packets);
        };
        let packet = encode(codec, &shown)?;
        // With its times and its place in memory.
        total_len += packet.len() + 64;
        if shown.len() > MAX_CUES || total_len > MAX_LEN {
            return None;
        }
        packets.push((time, next, packet));
        time = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cue(start: i64, end: i64, text: &str) -> Cue {
        Cue {
            start,
            end,
            text: text.to_owned(),
            ..Cue::default()
        }
    }

    fn read(codec: CodecName, packets: &[(i64, i64, Vec<u8>)]) -> Vec<Cue> {
        let mut decoder = CueDecoder::new(codec).expect("this is a text");
        let mut cues = Vec::new();
        for (start, end, packet) in packets {
            cues.extend(decoder.push(*start, *end, packet));
        }
        cues.extend(decoder.finish());
        cues.sort_by_key(|cue| cue.start);
        cues
    }

    #[test]
    fn texts_are_the_same_after_packets() {
        let mut cues = vec![
            cue(5, 10, "One"),
            cue(8, 20, "<b>Two</b> and <i>été</i>\nhere"),
            cue(30, 31, "&lt;3"),
        ];
        cues[0].id = "first".to_owned();
        cues[1].settings = "line:0".to_owned();
        let made = packets(CodecName::WebVtt, cues.clone()).expect("they are short");
        let times: Vec<_> = made.iter().map(|(start, end, _)| (*start, *end)).collect();
        assert_eq!(times, [(5, 8), (8, 10), (10, 20), (20, 30), (30, 31)]);
        assert_eq!(made[3].2, b"\0\0\0\x08vtte");
        assert_eq!(read(CodecName::WebVtt, &made), cues);

        let text = cue(0, 1, "a <i>b</i> & <c>\r\n\r\nd").to_webvtt(CodecName::TimedText);
        assert_eq!(text, "a <i>b</i> &amp; &lt;c&gt;\nd");
        let text = cue(0, 1, "a &amp; <c.x>b</c>").to_webvtt(CodecName::WebVtt);
        assert_eq!(text, "a &amp; <c.x>b</c>");

        let cues = [cue(0, 5, "<b>Bold <i>both</i></b> 漢<u>字</u>"), cue(7, 9, "1 < 2 <x>")];
        let made = packets(CodecName::TimedText, cues.to_vec()).expect("they are short");
        assert_eq!(made.len(), 3);
        assert_eq!(made[1].2, [0, 0]);
        let expected = [
            cue(0, 5, "<b>Bold </b><b><i>both</i></b> 漢<u>字</u>"),
            cue(7, 9, "1 < 2 <x>"),
        ];
        assert_eq!(read(CodecName::TimedText, &made), expected);
        for (_, _, packet) in &made {
            for len in 0..packet.len() {
                let _ = decode_timed_text(&packet[..len]);
            }
        }
    }

    #[test]
    fn two_texts_at_once_are_two_lines() {
        let cues = vec![cue(0, 4, "One"), cue(2, 6, "<font color=\"red\">Two</font>")];
        let made = packets(CodecName::TimedText, cues).expect("they are short");
        let texts: Vec<_> = made.iter().map(|(.., packet)| decode_timed_text(packet)).collect();
        assert_eq!(texts, ["One", "One\nTwo", "Two"]);
    }

    #[test]
    fn long_texts_are_refused() {
        let text = "a".repeat(65_536);
        assert!(packets(CodecName::TimedText, vec![cue(0, 1, &text)]).is_none());
        assert!(packets(CodecName::WebVtt, vec![cue(0, 1, &text)]).is_some());
        let many = (0..3000).map(|number| cue(number, 10_000, &text[..1000])).collect();
        assert!(packets(CodecName::WebVtt, many).is_none());
        assert_eq!(packets(CodecName::WebVtt, Vec::new()), Some(Vec::new()));
    }
}
