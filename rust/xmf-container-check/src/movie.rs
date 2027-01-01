//! What a file has, in the same form for all containers and all programs.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Display, Write};

/// Names and values. The names are in upper case.
pub type Tags = BTreeMap<String, String>;

/// Kind of a track.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    /// Pictures.
    Video,
    /// Sound.
    Audio,
    /// Text, or subtitles that are pictures.
    Text,
    /// Anything else, such as a time code.
    Data,
}

impl Kind {
    const ALL: [(Self, &'static str); 4] = [
        (Self::Video, "video"),
        (Self::Audio, "audio"),
        (Self::Text, "text"),
        (Self::Data, "data"),
    ];

    /// Name in the messages and in the text form.
    #[must_use]
    pub fn name(self) -> &'static str {
        Self::ALL
            .iter()
            .find(|(kind, _)| *kind == self)
            .map_or("", |(_, name)| name)
    }
}

/// Names of what describes the screen of HDR pictures: positions of the colors, then brightness in cd/m².
pub(crate) const SCREEN: [&str; 10] = [
    "red_x",
    "red_y",
    "green_x",
    "green_y",
    "blue_x",
    "blue_y",
    "white_point_x",
    "white_point_y",
    "max_luminance",
    "min_luminance",
];

/// Writes a position or a brightness of a screen. MP4 has steps of 0.00002 and 0.0001, and Matroska has floating point numbers.
pub(crate) fn screen_text(value: f64) -> String {
    format!("{value:.4}")
}

/// Size and checksum of some data.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Data {
    /// Number of bytes.
    pub size: usize,
    /// Adler-32.
    pub hash: u32,
}

impl Data {
    /// Describes the bytes.
    #[must_use]
    pub fn new(bytes: &[u8]) -> Self {
        let (a, b) = bytes.iter().fold((1u32, 0u32), |(a, b), byte| {
            let a = (a + u32::from(*byte)) % 65521;
            (a, (b + a) % 65521)
        });
        Self {
            size: bytes.len(),
            hash: b << 16 | a,
        }
    }
}

impl Display for Data {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}:{:08x}", self.size, self.hash)
    }
}

/// Encoded frame, packet of sound or text.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Packet {
    /// When it is shown, in nanoseconds.
    pub time_ns: i64,
    /// How long it lasts. A reader can leave it out.
    pub duration_ns: Option<i64>,
    /// Whether decoding can start here.
    pub is_key: bool,
    /// Sound to drop at the end. It is negative when the reader does not tell it.
    pub discard_ns: i64,
    /// Content.
    pub data: Data,
    /// Whether other data goes with it, such as the transparency.
    pub has_addition: bool,
}

/// Track of a file.
#[derive(Debug, Clone, Default)]
pub struct Track {
    /// Kind of content.
    pub kind: Option<Kind>,
    /// Name of the codec, as FFmpeg gives it.
    pub codec: String,
    /// What describes the track, with the names of [`ffprobe`](crate::ffprobe): `width`, `language` and so on.
    pub properties: BTreeMap<String, String>,
    /// Purposes of the track, such as `default` and `forced`.
    pub flags: BTreeSet<String>,
    /// Initialization data of the codec.
    pub private: Option<Data>,
    /// Tags about the track.
    pub tags: Tags,
    /// Its packets, in the order of the file.
    pub packets: Vec<Packet>,
}

/// Named part of a file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Chapter {
    /// Start, in nanoseconds.
    pub start_ns: i64,
    /// End, in nanoseconds, if the file has it.
    pub end_ns: Option<i64>,
    /// Title and other information.
    pub tags: Tags,
}

/// File inside a file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Attachment {
    /// Name.
    pub name: String,
    /// Type of content.
    pub media_type: String,
    /// Content.
    pub data: Data,
}

/// Content of a file.
#[derive(Debug, Clone, Default)]
pub struct Movie {
    /// Duration, if the file has it.
    pub duration_ns: Option<i64>,
    /// Tags about the whole file, with its title.
    pub tags: Tags,
    /// Tracks, in order.
    pub tracks: Vec<Track>,
    /// Chapters, in order.
    pub chapters: Vec<Chapter>,
    /// Files inside this one.
    pub attachments: Vec<Attachment>,
}

fn escape(text: &str) -> String {
    text.chars().fold(String::new(), |mut escaped, character| {
        match character {
            '%' | '=' | ' ' | '\n' | '\r' | '\t' => {
                let _ = write!(escaped, "%{:02x}", u32::from(character));
            }
            _ => escaped.push(character),
        }
        escaped
    })
}

fn unescape(text: &str) -> Option<String> {
    let mut parts = text.split('%');
    let mut result = parts.next()?.to_owned();
    for part in parts {
        let (code, rest) = (part.get(..2)?, part.get(2..)?);
        result.push(char::from(u8::from_str_radix(code, 16).ok()?));
        result.push_str(rest);
    }
    Some(result)
}

fn pair(text: &str) -> Option<(String, String)> {
    let (name, value) = text.split_once('=')?;
    Some((unescape(name)?, unescape(value)?))
}

fn data(text: &str) -> Option<Data> {
    let (size, hash) = text.split_once(':')?;
    Some(Data {
        size: size.parse().ok()?,
        hash: u32::from_str_radix(hash, 16).ok()?,
    })
}

impl Display for Movie {
    /// Writes the text form, which [`Movie::parse`] reads.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let pairs = |tags: &Tags| -> String {
            tags.iter().fold(String::new(), |mut text, (name, value)| {
                let _ = write!(text, " {}={}", escape(name), escape(value));
                text
            })
        };
        let optional = |value: Option<i64>| value.map_or_else(|| "-".to_owned(), |value| value.to_string());
        writeln!(formatter, "file {}{}", optional(self.duration_ns), pairs(&self.tags))?;
        for chapter in &self.chapters {
            let (start, end) = (chapter.start_ns, optional(chapter.end_ns));
            writeln!(formatter, "chapter {start} {end}{}", pairs(&chapter.tags))?;
        }
        for attachment in &self.attachments {
            let (name, media_type) = (escape(&attachment.name), escape(&attachment.media_type));
            writeln!(formatter, "attachment {} {name}={media_type}", attachment.data)?;
        }
        for track in &self.tracks {
            let kind = track.kind.map_or("", Kind::name);
            writeln!(
                formatter,
                "track {kind} {}{}",
                escape(&track.codec),
                pairs(&track.properties)
            )?;
            if !track.flags.is_empty() {
                let flags: Vec<&str> = track.flags.iter().map(String::as_str).collect();
                writeln!(formatter, "flags {}", flags.join(" "))?;
            }
            if let Some(private) = track.private {
                writeln!(formatter, "private {private}")?;
            }
            if !track.tags.is_empty() {
                writeln!(formatter, "tags{}", pairs(&track.tags))?;
            }
            for packet in &track.packets {
                let key = if packet.is_key { "key" } else { "-" };
                let (time, duration) = (packet.time_ns, optional(packet.duration_ns));
                write!(
                    formatter,
                    "{time} {duration} {key} {} {}",
                    packet.discard_ns, packet.data
                )?;
                writeln!(formatter, "{}", if packet.has_addition { " +" } else { "" })?;
            }
        }
        Ok(())
    }
}

impl Movie {
    /// Reads what [`Display`] wrote.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let mut movie = Self::default();
        for line in text.lines() {
            let mut words = line.split(' ');
            let first = words.next()?;
            let optional = |text: &str| match text {
                "-" => Some(None),
                text => text.parse().ok().map(Some),
            };
            match first {
                "file" => {
                    movie.duration_ns = optional(words.next()?)?;
                    movie.tags = words.map(pair).collect::<Option<_>>()?;
                }
                "chapter" => movie.chapters.push(Chapter {
                    start_ns: words.next()?.parse().ok()?,
                    end_ns: optional(words.next()?)?,
                    tags: words.map(pair).collect::<Option<_>>()?,
                }),
                "attachment" => {
                    let data = data(words.next()?)?;
                    let (name, media_type) = pair(words.next()?)?;
                    movie.attachments.push(Attachment { name, media_type, data });
                }
                "track" => {
                    let name = words.next()?;
                    movie.tracks.push(Track {
                        kind: Kind::ALL
                            .iter()
                            .find(|(_, other)| *other == name)
                            .map(|(kind, _)| *kind),
                        codec: unescape(words.next()?)?,
                        properties: words.map(pair).collect::<Option<_>>()?,
                        ..Track::default()
                    });
                }
                "flags" => movie.tracks.last_mut()?.flags = words.map(str::to_owned).collect(),
                "private" => movie.tracks.last_mut()?.private = Some(data(words.next()?)?),
                "tags" => movie.tracks.last_mut()?.tags = words.map(pair).collect::<Option<_>>()?,
                time => {
                    let packet = Packet {
                        time_ns: time.parse().ok()?,
                        duration_ns: optional(words.next()?)?,
                        is_key: words.next()? == "key",
                        discard_ns: words.next()?.parse().ok()?,
                        data: data(words.next()?)?,
                        has_addition: words.next().is_some(),
                    };
                    movie.tracks.last_mut()?.packets.push(packet);
                }
            }
        }
        Some(movie)
    }
}
