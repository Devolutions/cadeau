//! Tells how two files differ.

use std::fmt::{self, Display};

use crate::decode::Shown;
use crate::movie::{Data, Movie, Packet, Tags, Track, SCREEN};

const MS: i64 = 1_000_000;

/// Times of FFmpeg are only this precise.
const ROUNDING_NS: i64 = 12_000;

/// One way in which two files differ.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Difference {
    /// What is different, in the same words for all the files.
    pub what: String,
    /// Codec of the track, or nothing when it is about the whole file.
    pub codec: String,
    /// The values.
    pub detail: String,
}

impl Display for Difference {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.what)?;
        if !self.codec.is_empty() {
            write!(formatter, " [{}]", self.codec)?;
        }
        write!(formatter, ": {}", self.detail)
    }
}

/// Collects the differences.
#[derive(Default)]
struct Report {
    differences: Vec<Difference>,
    codec: String,
}

impl Report {
    fn add(&mut self, what: impl Into<String>, detail: impl Into<String>) {
        self.differences.push(Difference {
            what: what.into(),
            codec: self.codec.clone(),
            detail: detail.into(),
        });
    }

    fn check<T: PartialEq + fmt::Debug>(&mut self, what: impl Into<String>, expected: &T, actual: &T) {
        if expected != actual {
            self.add(what, format!("{expected:?} became {actual:?}"));
        }
    }

    /// Compares values one by one, and only tells the first one that is different.
    fn check_all<T>(&mut self, what: &str, pairs: impl Iterator<Item = (T, T)>, are_same: impl Fn(&T, &T) -> bool)
    where
        T: fmt::Debug,
    {
        let wrong: Vec<_> = pairs.enumerate().filter(|(_, (a, b))| !are_same(a, b)).collect();
        if let Some((index, (expected, actual))) = wrong.first() {
            let count = wrong.len();
            self.add(
                what,
                format!("{count} packets, first number {index}: {expected:?} became {actual:?}"),
            );
        }
    }
}

/// Tags that programs write by themselves, so a copy can have others.
fn is_automatic(name: &str) -> bool {
    const NAMES: [&str; 9] = [
        "ENCODER",
        "DURATION",
        "MAJOR_BRAND",
        "MINOR_VERSION",
        "COMPATIBLE_BRANDS",
        "HANDLER_NAME",
        "VENDOR_ID",
        "FILENAME",
        "MIMETYPE",
    ];
    NAMES.contains(&name)
}

/// What the container has, while FFmpeg finds the other properties in the frames.
const CONTAINER_PROPERTIES: [&str; 10] = [
    "width",
    "height",
    "sample_aspect_ratio",
    "sample_rate",
    "channels",
    "language",
    "title",
    "rotation",
    "max_content",
    "max_average",
];

/// Whether the container has the colors: FFmpeg writes them, but it guesses those of the other codecs.
fn has_colors(codec: &str) -> bool {
    matches!(codec, "h264" | "hevc" | "vp9" | "av1")
}

fn check_tags(report: &mut Report, what: &str, expected: &Tags, actual: &Tags) {
    for (name, value) in expected.iter().filter(|(name, _)| !is_automatic(name)) {
        match actual.get(name) {
            None => report.add(format!("{what} lost"), format!("{name}={value}")),
            Some(other) if other != value => {
                report.add(format!("{what} changed"), format!("{name}={value} became {other}"));
            }
            Some(_) => {}
        }
    }
    for (name, value) in actual.iter().filter(|(name, _)| !is_automatic(name)) {
        if !expected.contains_key(name) {
            report.add(format!("{what} added"), format!("{name}={value}"));
        }
    }
}

fn are_same_codec(expected: &str, actual: &str) -> bool {
    expected == actual || actual.starts_with('?')
}

/// Finds the tracks of both files that are the same. Each expected track comes with its position in `actual`.
fn match_tracks<'a>(expected: &'a Movie, actual: &'a Movie) -> Vec<(&'a Track, Option<&'a Track>)> {
    let mut is_used = vec![false; actual.tracks.len()];
    let find = |track: &'a Track| {
        let mut others = actual.tracks.iter().enumerate();
        let found = others.find(|(index, other)| {
            !is_used[*index] && other.kind == track.kind && are_same_codec(&track.codec, &other.codec)
        });
        let found = found.map(|(index, other)| {
            is_used[index] = true;
            other
        });
        (track, found)
    };
    expected.tracks.iter().map(find).collect()
}

fn check_track(report: &mut Report, expected: &Track, actual: &Track, is_full: bool) {
    let is_in_container = |name: &str| {
        let is_color = matches!(name, "color_primaries" | "color_transfer" | "color_space");
        // FFmpeg only writes the colors when it knows all of them.
        let has_colors = has_colors(&expected.codec) && expected.properties.contains_key("color_primaries");
        CONTAINER_PROPERTIES.contains(&name) || SCREEN.contains(&name) || (is_color && has_colors)
    };
    for (name, value) in &expected.properties {
        let value = if value == "0:1" { "1:1" } else { value };
        match actual.properties.get(name) {
            // A shape of the pixels that nobody gives is a square.
            None if name == "sample_aspect_ratio" && value == "1:1" => {}
            None if !is_full && !is_in_container(name) => {}
            // So are pictures that are not interlaced.
            None if name == "field_order" && value == "progressive" => {}
            // The shape of both views together.
            Some(_) if name == "sample_aspect_ratio" && expected.tags.contains_key("STEREO_MODE") => {}
            None => report.add(format!("{name} lost"), value),
            Some(other) if other != value => {
                report.add(format!("{name} changed"), format!("{value} became {other}"));
            }
            Some(_) => {}
        }
    }
    for flag in &expected.flags {
        if !actual.flags.contains(flag) {
            report.add(format!("flag {flag} lost"), "");
        }
    }
    for flag in actual.flags.difference(&expected.flags) {
        report.add(format!("flag {flag} added"), "");
    }
    // Other containers store some of these data in other ways.
    let has_same_private = matches!(
        expected.codec.as_str(),
        "h264" | "hevc" | "vvc" | "av1" | "aac" | "opus" | "vorbis" | "ffv1" | "ass" | "theora"
    );
    // The start of the sound is in the header of Opus, so a part of the file has another one.
    let is_part = is_full && expected.codec == "opus" && expected.packets.len() != actual.packets.len();
    // FFmpeg makes the header of TTA from the duration of the file.
    if !is_part && expected.codec != "tta" && (is_full || (has_same_private && actual.private.is_some())) {
        report.check("private data", &expected.private, &actual.private);
    }
    check_tags(report, "tag of track", &expected.tags, &actual.tags);
}

/// FFmpeg gives these frames with a header that it makes.
fn has_rebuilt_frames(codec: &str) -> bool {
    matches!(codec, "prores" | "wavpack")
}

fn check_packets(report: &mut Report, expected: &[Packet], actual: &[Packet], shift_ns: i64, options: (bool, bool)) {
    let (is_text, is_full) = options;
    if expected.len() != actual.len() {
        report.add(
            "number of packets",
            format!("{} became {}", expected.len(), actual.len()),
        );
        return;
    }
    let pairs = || expected.iter().zip(actual);
    let is_near = |a: &i64, b: &i64| (a - b).abs() <= MS;
    let is_exact = |a: &i64, b: &i64| (a - b).abs() <= ROUNDING_NS || !is_near(a, b);
    let times = || pairs().map(|(a, b)| (a.time_ns + shift_ns, b.time_ns));
    report.check_all("times", times(), is_near);
    report.check_all("times by less than 1 ms", times(), is_exact);
    // FFmpeg takes all the frames of these codecs as key frames.
    if !matches!(report.codec.as_str(), "h263" | "dirac" | "unknown") {
        report.check_all("key frames", pairs().map(|(a, b)| (a.is_key, b.is_key)), PartialEq::eq);
    }
    if is_full || !has_rebuilt_frames(&report.codec) {
        report.check_all("content", pairs().map(|(a, b)| (a.data, b.data)), PartialEq::eq);
    }
    report.check_all(
        "additional data",
        pairs().map(|(a, b)| (a.has_addition, b.has_addition)),
        PartialEq::eq,
    );
    let is_same_sample = |a: &i64, b: &i64| (a - b).abs() < 130_000;
    report.check_all(
        "sound dropped at the end",
        pairs()
            .filter(|(a, b)| a.discard_ns >= 0 && b.discard_ns >= 0)
            .map(|(a, b)| (a.discard_ns, b.discard_ns)),
        is_same_sample,
    );
    // For the other tracks, FFmpeg often calculates the duration.
    if is_text {
        let durations = pairs().filter_map(|(a, b)| Some((a.duration_ns?, b.duration_ns?)));
        report.check_all("durations", durations, is_near);
    }
}

/// Compares a file, as FFmpeg reads it, with the same one read by another program, or with a copy.
///
/// `is_full` also compares what FFmpeg finds in the frames, for a copy that it reads.
#[must_use]
pub fn compare(expected: &Movie, actual: &Movie, is_full: bool) -> Vec<Difference> {
    compare_with(expected, actual, is_full, 0)
}

/// Does the same, but accepts that all the tracks are a little earlier or later.
fn compare_with(expected: &Movie, actual: &Movie, is_full: bool, max_shift_ns: i64) -> Vec<Difference> {
    let mut report = Report::default();
    check_tags(&mut report, "tag of file", &expected.tags, &actual.tags);
    let tracks = match_tracks(expected, actual);
    // The file is often shorter without one of its tracks.
    let duration_ns = expected
        .duration_ns
        .filter(|_| tracks.iter().all(|(_, other)| other.is_some()));
    match (duration_ns, actual.duration_ns) {
        (Some(expected), Some(actual)) if (expected - actual).abs() > 50 * MS => {
            report.add("duration of file", format!("{expected} became {actual}"));
        }
        (Some(expected), None) => report.add("duration of file lost", expected.to_string()),
        _ => {}
    }
    report.check("number of chapters", &expected.chapters.len(), &actual.chapters.len());
    for (chapter, other) in expected.chapters.iter().zip(&actual.chapters) {
        let is_same_end = chapter
            .end_ns
            .zip(other.end_ns)
            .map_or(true, |(a, b)| (a - b).abs() <= MS);
        if (chapter.start_ns - other.start_ns).abs() > MS || !is_same_end {
            let times = |chapter: &crate::Chapter| format!("{}..{:?}", chapter.start_ns, chapter.end_ns);
            report.add(
                "times of chapter",
                format!("{} became {}", times(chapter), times(other)),
            );
        }
        check_tags(&mut report, "tag of chapter", &chapter.tags, &other.tags);
    }
    report.check(
        "number of attachments",
        &expected.attachments.len(),
        &actual.attachments.len(),
    );
    for (attachment, other) in expected.attachments.iter().zip(&actual.attachments) {
        if !is_full && other.data == Data::default() {
            continue;
        }
        report.check("attachment", attachment, other);
    }

    let mut starts = tracks.iter().filter_map(|(track, other)| {
        let (first, other) = (track.packets.first()?, (*other)?.packets.first()?);
        Some(other.time_ns - first.time_ns)
    });
    let shift = starts.next().filter(|shift| shift.abs() > ROUNDING_NS).unwrap_or(0);
    if shift.abs() > max_shift_ns {
        report.add("start time", format!("moved by {shift} ns"));
    }
    for (track, other) in &tracks {
        track.codec.clone_into(&mut report.codec);
        match other {
            None => report.add("track lost", format!("{:?}", track.kind)),
            Some(other) => {
                check_track(&mut report, track, other, is_full);
                let is_text = track.kind == Some(crate::Kind::Text);
                check_packets(&mut report, &track.packets, &other.packets, shift, (is_text, is_full));
            }
        }
    }
    let count = tracks.iter().filter(|(_, other)| other.is_some()).count();
    report.codec.clear();
    if actual.tracks.len() > count {
        let codecs: Vec<&str> = actual.tracks.iter().map(|track| track.codec.as_str()).collect();
        report.add("tracks added", format!("there are {codecs:?}"));
    }
    report.differences
}

/// Returns where the content of `part` starts in `whole`.
///
/// The same content can come several times: this returns the place that has the most packets for which `is_wanted` is true.
fn find(whole: &[Packet], part: &[Packet], is_wanted: impl Fn(&&Packet) -> bool) -> Option<usize> {
    let is_here = |window: &[Packet]| window.iter().zip(part).all(|(a, b)| a.data == b.data);
    let windows = whole.windows(part.len().max(1)).enumerate();
    let places = windows.filter(|(_, window)| is_here(window));
    let places = places.map(|(first, window)| (window.iter().filter(&is_wanted).count(), first));
    places
        .max_by_key(|(count, first)| (*count, core::cmp::Reverse(*first)))
        .map(|(_, first)| first)
}

/// Leaves out the pictures that are shown before the key frame `first`, but come after it: they also need the previous ones.
fn without_leading_pictures(whole: &[Packet], first: &Packet) -> Vec<Packet> {
    let start = whole.iter().position(|packet| packet.data == first.data).unwrap_or(0);
    let Some((key, next)) = whole.get(start..).and_then(<[Packet]>::split_first) else {
        return Vec::new();
    };
    let shown = next.iter().filter(|packet| packet.time_ns >= key.time_ns);
    std::iter::once(key).chain(shown).cloned().collect()
}

/// Compares a file with the part that was copied between two times.
#[must_use]
pub fn compare_cut(whole: &Movie, part: &Movie, start_ns: i64, end_ns: i64) -> Vec<Difference> {
    let mut report = Report::default();
    let mut shift = None;
    for (track, other) in match_tracks(whole, part) {
        track.codec.clone_into(&mut report.codec);
        // Sound is cut between two packets.
        let is_inside = |packet: &&Packet| {
            let is_whole = track.kind != Some(crate::Kind::Audio)
                || packet.time_ns + packet.duration_ns.unwrap_or(0) <= end_ns + MS;
            (start_ns..end_ns).contains(&packet.time_ns) && is_whole
        };
        let inside = track.packets.iter().filter(is_inside).count();
        let Some(other) = other else {
            if inside > 0 {
                report.add("track lost", format!("{:?}", track.kind));
            }
            continue;
        };
        check_track(&mut report, track, other, true);
        if other.packets.is_empty() {
            if inside > 0 {
                report.add("number of packets", format!("none of the {inside}"));
            }
            continue;
        }
        let whole_group;
        let mut packets = &track.packets;
        if track.kind == Some(crate::Kind::Video) && find(packets, &other.packets, is_inside).is_none() {
            whole_group = without_leading_pictures(packets, &other.packets[0]);
            packets = &whole_group;
        }
        let Some(first) = find(packets, &other.packets, is_inside) else {
            report.add("content", "the packets are not those of the file");
            continue;
        };
        let originals = &packets[first..first + other.packets.len()];
        let kept = originals.iter().filter(is_inside).count();
        if kept < inside {
            report.add("number of packets", format!("{kept} of the {inside} between the times"));
        }
        if track.kind == Some(crate::Kind::Video) && !other.packets[0].is_key {
            report.add("start", "not a key frame");
        }
        // A picture from after the end is right when one before the end needs it. It is hidden, which FFmpeg does not tell.
        let last = originals.iter().rposition(|packet| is_inside(&packet)).unwrap_or(0);
        let late = originals[last..]
            .iter()
            .filter(|packet| packet.time_ns >= end_ns + 20 * MS)
            .count();
        if late > 0 {
            report.add("end", format!("{late} packets are after it"));
        }
        // All the tracks must move together.
        let shifts = originals.iter().zip(&other.packets).map(|(a, b)| b.time_ns - a.time_ns);
        for (index, moved) in shifts.enumerate() {
            let shift = *shift.get_or_insert(moved);
            // The first text can have started before.
            let is_cut_text = track.kind == Some(crate::Kind::Text) && index == 0;
            if (moved - shift).abs() > 2 * MS && !is_cut_text {
                report.add(
                    "times",
                    format!("packet {index} moved by {moved} ns, and others by {shift} ns"),
                );
                break;
            }
        }
    }
    report.differences
}

/// Compares a file with a copy that has it twice.
#[must_use]
pub fn compare_join(single: &Movie, double: &Movie) -> Vec<Difference> {
    let mut report = Report::default();
    let mut shift = None;
    for (track, other) in match_tracks(single, double) {
        track.codec.clone_into(&mut report.codec);
        let Some(other) = other else {
            report.add("track lost", format!("{:?}", track.kind));
            continue;
        };
        // This is how FFmpeg shows the track of the chapters, which are compared below.
        if track.codec == "bin_data" {
            continue;
        }
        check_track(&mut report, track, other, true);
        let count = track.packets.len();
        // There can be silence between both.
        if other.packets.len() < 2 * count {
            report.add("number of packets", format!("{count} became {}", other.packets.len()));
            continue;
        }
        // Silence can also fill the time after each of them.
        let second = &other.packets[count..];
        let start = find(second, &track.packets, |_| true);
        let (true, Some(start)) = (find(&other.packets[..count], &track.packets, |_| true).is_some(), start) else {
            report.add("content", "the packets are not those of the file");
            continue;
        };
        let second = &second[start..];
        for (packet, moved) in track.packets.iter().zip(second) {
            let moved = moved.time_ns - packet.time_ns;
            let shift = *shift.get_or_insert(moved);
            if (moved - shift).abs() > 2 * MS {
                report.add(
                    "times",
                    format!("a packet moved by {moved} ns, and others by {shift} ns"),
                );
                break;
            }
        }
    }
    let count = double.chapters.len();
    report.codec.clear();
    let packets = || single.tracks.iter().flat_map(|track| &track.packets);
    let start = packets().map(|packet| packet.time_ns).min().unwrap_or(0);
    let end = packets()
        .map(|packet| packet.time_ns + packet.duration_ns.unwrap_or(0))
        .max();
    let between = shift.unwrap_or(0) - (end.unwrap_or(0) - start);
    // The last picture of WebM has no duration. It is taken as the one before, with at most one second.
    let last_ns = single.tracks.iter().filter_map(|track| match &track.packets[..] {
        [.., before, last] if last.duration_ns.is_none() => Some(last.time_ns - before.time_ns),
        _ => None,
    });
    let last_ns = last_ns.max().unwrap_or(0).min(1000 * MS);
    if between > last_ns.max(0) + 200 * MS {
        report.add("time between both files", format!("{between} ns"));
    }
    if count != 2 * single.chapters.len() {
        report.add(
            "number of chapters",
            format!("{} became {count}", single.chapters.len()),
        );
    }
    report.differences
}

/// Compares a file with a copy whose pictures were encoded again.
///
/// `is_same_format` tells that both have the same container. Otherwise, some data are stored in another way.
#[must_use]
pub fn compare_encoded(source: &Movie, copy: &Movie, is_same_format: bool) -> Vec<Difference> {
    let without_content = |movie: &Movie| {
        let mut movie = movie.clone();
        for track in &mut movie.tracks {
            if track.kind == Some(crate::Kind::Video) {
                "video".clone_into(&mut track.codec);
                track.private = None;
                track
                    .properties
                    .retain(|name, _| matches!(name.as_str(), "width" | "height" | "language" | "title"));
                for packet in &mut track.packets {
                    packet.data = Data::default();
                    packet.is_key = false;
                }
            }
            if !is_same_format {
                track.private = None;
                if track.kind == Some(crate::Kind::Text) {
                    // The content is compared with our readers.
                    "text".clone_into(&mut track.codec);
                    track.flags.clear();
                    for packet in &mut track.packets {
                        packet.data = Data::default();
                    }
                }
                // English is the default of Matroska.
                track.properties.remove("language");
                // The times of WebM are in milliseconds.
                for packet in &mut track.packets {
                    packet.time_ns = (packet.time_ns + MS / 2).div_euclid(MS) * MS;
                }
            }
        }
        movie
    };
    let (mut source, mut copy) = (without_content(source), without_content(copy));
    // The track of the chapters. The chapters are compared on their own.
    source.tracks.retain(|track| track.codec != "bin_data");
    copy.tracks.retain(|track| track.codec != "bin_data");
    if !is_same_format {
        // The sound of MP4 starts with the pictures, so there is silence before the one that starts later.
        for (track, other) in source.tracks.iter().zip(&mut copy.tracks) {
            let added = other.packets.len().saturating_sub(track.packets.len());
            let is_late = track.packets.first().is_some_and(|packet| packet.time_ns > 20 * MS);
            if track.kind == Some(crate::Kind::Audio) && is_late {
                other.packets.drain(..added);
            }
        }
    }
    // A recording in WebM can start with 1 ms.
    let mut found = compare_with(&source, &copy, false, if is_same_format { 0 } else { MS });
    if !is_same_format {
        // The converter does not copy the date to MP4, where the name of a track is its kind of content. In WebM, an event has a
        // longest duration.
        let is_expected = |found: &Difference| {
            let is_date = found.what.starts_with("tag of file") && found.detail.starts_with("CREATION_TIME");
            let is_event = found.codec == "text" && matches!(found.what.as_str(), "title lost" | "durations");
            // All the tracks of MP4 are enabled.
            let is_flag = found.what == "flag default added";
            is_date || is_event || is_flag || found.what == "times by less than 1 ms"
        };
        found.retain(|found| !is_expected(found));
    }
    found
}

/// Compares the pictures that two programs decode from the same file.
pub(crate) fn compare_shown(expected: &[Shown], actual: &[Shown]) -> Vec<Difference> {
    let mut report = Report::default();
    if expected.len() != actual.len() {
        let detail = format!("{} became {}", expected.len(), actual.len());
        report.add("number of decoded pictures", detail);
        return report.differences;
    }
    let pairs = || expected.iter().zip(actual);
    let is_near = |a: &i64, b: &i64| (a - b).abs() <= ROUNDING_NS;
    report.check_all(
        "times of decoded pictures",
        pairs().map(|(a, b)| (a.time_ns, b.time_ns)),
        is_near,
    );
    report.check_all(
        "decoded pictures",
        pairs().map(|(a, b)| (a.data, b.data)),
        PartialEq::eq,
    );
    report.differences
}
