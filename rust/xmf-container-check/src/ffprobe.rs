//! Reads a file with `ffprobe`.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

use crate::movie::{screen_text, Attachment, Chapter, Data, Kind, Movie, Packet, Tags, Track, SCREEN};
use crate::Failure;

/// Values of `ffprobe`, by name.
type Values = BTreeMap<String, String>;

fn unquote(text: &str) -> String {
    let Some(text) = text.strip_prefix('"').and_then(|text| text.strip_suffix('"')) else {
        return text.to_owned();
    };
    let mut result = String::new();
    let mut characters = text.chars();
    while let Some(character) = characters.next() {
        match character {
            '\\' => match characters.next() {
                Some('n') => result.push('\n'),
                Some('r') => result.push('\r'),
                Some(other) => result.push(other),
                None => {}
            },
            other => result.push(other),
        }
    }
    result
}

/// Groups the values of a section, such as the packets, by number.
fn items<'a>(values: &'a Values, section: &str) -> Vec<BTreeMap<&'a str, &'a str>> {
    let prefix = format!("{section}.");
    let mut items: BTreeMap<usize, BTreeMap<&str, &str>> = BTreeMap::new();
    for (name, value) in values.range(prefix.clone()..) {
        let Some(rest) = name.strip_prefix(&prefix) else { break };
        if let Some((Ok(number), name)) = rest.split_once('.').map(|(number, name)| (number.parse(), name)) {
            if value != "N/A" {
                items.entry(number).or_default().insert(name, value);
            }
        }
    }
    items.into_values().collect()
}

fn tags(values: &BTreeMap<&str, &str>) -> Tags {
    let tags = values
        .iter()
        .filter_map(|(name, value)| Some((name.strip_prefix("tags.")?, value)));
    tags.map(|(name, value)| (name.to_uppercase(), (*value).to_owned()))
        .collect()
}

/// Reads a fraction of a second. Returns nanoseconds.
fn time(value: Option<&&str>, base: Option<&&str>) -> Option<i64> {
    let (numerator, denominator) = base?.split_once('/')?;
    let (numerator, denominator): (i128, i128) = (numerator.parse().ok()?, denominator.parse().ok()?);
    let ns = value?.parse::<i128>().ok()? * numerator * 1_000_000_000;
    i64::try_from(ns.div_euclid(denominator)).ok()
}

/// Reads seconds with decimals. Returns nanoseconds.
fn seconds(value: Option<&&str>) -> Option<i64> {
    let (whole, decimals) = value?.split_once('.')?;
    let ns: i64 = format!("{decimals:0<9}").get(..9)?.parse().ok()?;
    let whole_ns = whole.parse::<i64>().ok()?.checked_mul(1_000_000_000)?;
    Some(if whole.starts_with('-') {
        whole_ns - ns
    } else {
        whole_ns + ns
    })
}

fn hash(value: Option<&&str>) -> Option<u32> {
    u32::from_str_radix(value?.rsplit(':').next()?, 16).ok()
}

const PROPERTIES: [&str; 12] = [
    "width",
    "height",
    "sample_aspect_ratio",
    "sample_rate",
    "channels",
    "color_range",
    "color_space",
    "color_transfer",
    "color_primaries",
    "chroma_location",
    "field_order",
    "bits_per_raw_sample",
];

/// Returns a position or a brightness of a screen with the same precision for all files.
fn screen_value(name: &str, value: &str) -> Option<String> {
    let (number, divisor) = value.split_once('/')?;
    let value = number.parse::<f64>().ok()? / divisor.parse::<f64>().ok()?;
    SCREEN.contains(&name).then(|| screen_text(value))
}

fn track(values: &BTreeMap<&str, &str>) -> Track {
    let get = |name: &str| values.get(name).copied();
    let mut properties: BTreeMap<String, String> = PROPERTIES
        .iter()
        .filter_map(|name| Some(((*name).to_owned(), get(name)?.to_owned())))
        .filter(|(_, value)| value != "unknown")
        .collect();
    // Rotation, brightness of the display and so on.
    for (name, value) in values {
        if let Some(name) = name.strip_prefix("side_data_list.side_data.") {
            let name = name.split_once('.').map_or(name, |(_, name)| name);
            if !matches!(name, "side_data_type" | "displaymatrix") {
                let value = screen_value(name, value).unwrap_or_else(|| (*value).to_owned());
                properties.insert(name.to_owned(), value);
            }
        }
    }
    let mut tags = tags(values);
    // The last one is the name of a track in MP4.
    for (name, property) in [("LANGUAGE", "language"), ("TITLE", "title"), ("NAME", "title")] {
        if let Some(value) = tags.remove(name).filter(|value| value != "und") {
            properties.insert(property.to_owned(), value);
        }
    }
    let flags = values.iter().filter(|(_, value)| **value == "1");
    Track {
        kind: Some(match get("codec_type") {
            Some("video") => Kind::Video,
            Some("audio") => Kind::Audio,
            Some("subtitle") => Kind::Text,
            _ => Kind::Data,
        }),
        codec: get("codec_name")
            .or_else(|| get("codec_tag_string"))
            .unwrap_or("unknown")
            .to_owned(),
        properties,
        flags: flags
            .filter_map(|(name, _)| Some(name.strip_prefix("disposition.")?.to_owned()))
            .collect(),
        private: hash(values.get("extradata_hash")).map(|hash| Data {
            size: get("extradata_size").and_then(|size| size.parse().ok()).unwrap_or(0),
            hash,
        }),
        tags,
        packets: Vec::new(),
    }
}

/// Reads a file.
///
/// # Errors
///
/// Fails when `ffprobe` cannot be started, or cannot read the file.
pub fn read(path: &Path) -> Result<Movie, Failure> {
    read_with(path, &[])
}

/// Reads a file without looking into its frames, for those that are encrypted.
pub(crate) fn read_encrypted(path: &Path) -> Result<Movie, Failure> {
    read_with(path, &["-fflags", "+noparse"])
}

fn read_with(path: &Path, options: &[&str]) -> Result<Movie, Failure> {
    let output = Command::new("ffprobe")
        .args(options)
        .args([
            "-v",
            "error",
            "-of",
            "flat",
            "-show_format",
            "-show_streams",
            "-show_chapters",
        ])
        .args(["-show_packets", "-show_data_hash", "adler32"])
        .arg(path)
        .output()?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().into());
    }
    Ok(parse(&String::from_utf8_lossy(&output.stdout)))
}

fn parse(text: &str) -> Movie {
    let values: Values = text
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(name, value)| (name.to_owned(), unquote(value)))
        .collect();
    let format: BTreeMap<&str, &str> = values
        .iter()
        .filter_map(|(name, value)| Some((name.strip_prefix("format.")?, value.as_str())))
        .collect();
    let mut movie = Movie {
        duration_ns: seconds(format.get("duration")),
        tags: tags(&format),
        ..Movie::default()
    };

    let streams = items(&values, "streams.stream");
    let mut tracks: BTreeMap<usize, Track> = BTreeMap::new();
    for (index, stream) in streams.iter().enumerate() {
        let track = track(stream);
        // Attachments are streams without packets.
        if stream.get("codec_type") == Some(&"attachment") {
            let tag = |name: &str| track.tags.get(name).cloned().unwrap_or_default();
            movie.attachments.push(Attachment {
                name: tag("FILENAME"),
                media_type: tag("MIMETYPE"),
                data: track.private.unwrap_or_default(),
            });
        } else {
            tracks.insert(index, track);
        }
    }
    let mut packets = items(&values, "packets.packet").into_iter();
    for packet in packets.by_ref() {
        let Some(index) = packet.get("stream_index").and_then(|index| index.parse().ok()) else {
            continue;
        };
        let Some(track) = tracks.get_mut(&index) else { continue };
        let base = streams[index].get("time_base");
        let side_data = |name: &str| {
            let mut values = packet.iter().filter(|(other, _)| other.starts_with("side_data_list"));
            values.find(|(other, _)| other.ends_with(name)).map(|(_, value)| *value)
        };
        let rate = streams[index]
            .get("sample_rate")
            .and_then(|rate| rate.parse::<i64>().ok());
        let discard = side_data(".discard_padding").and_then(|samples| samples.parse::<i64>().ok());
        track.packets.push(Packet {
            time_ns: time(packet.get("pts").or_else(|| packet.get("dts")), base).unwrap_or(i64::MIN),
            duration_ns: time(packet.get("duration"), base),
            is_key: packet.get("flags").is_some_and(|flags| flags.starts_with('K')),
            discard_ns: discard
                .zip(rate)
                .map_or(0, |(samples, rate)| samples * 1_000_000_000 / rate),
            data: Data {
                size: packet.get("size").and_then(|size| size.parse().ok()).unwrap_or(0),
                hash: hash(packet.get("data_hash")).unwrap_or(1),
            },
            has_addition: side_data(".block_additional_id").is_some(),
        });
    }
    // A cover is an attachment for Matroska, and a tag for MP4.
    for (_, track) in tracks {
        if track.flags.contains("attached_pic") {
            let tag = |name: &str| track.tags.get(name).cloned();
            movie.attachments.push(Attachment {
                name: tag("FILENAME").unwrap_or_else(|| "cover".to_owned()),
                media_type: tag("MIMETYPE").unwrap_or_else(|| format!("image/{}", track.codec)),
                data: track.packets.first().map(|packet| packet.data).unwrap_or_default(),
            });
        } else {
            movie.tracks.push(track);
        }
    }

    for chapter in items(&values, "chapters.chapter") {
        let base = chapter.get("time_base");
        movie.chapters.push(Chapter {
            start_ns: time(chapter.get("start"), base).unwrap_or(0),
            end_ns: time(chapter.get("end"), base),
            tags: tags(&chapter),
        });
    }
    movie
}
