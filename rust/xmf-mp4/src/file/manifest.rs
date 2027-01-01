//! Writes what HLS and DASH players load first: the lists of the segments of a movie.

use std::fmt::Write;

use super::assemble::Cue;
use super::{CodecName, MediaKind, Protection, Scheme, Track};
use crate::movie::rescale;

/// A track whose segments are written.
#[derive(Debug)]
pub(super) struct MediaTrack<'a> {
    pub(super) track: &'a Track,
    /// The start of the names of its files.
    pub(super) name: String,
    /// The codec as in a media type.
    pub(super) codec: String,
    pub(super) protection: Option<Protection>,
    /// There is at least one. A text has a single one.
    pub(super) segments: Vec<Segment>,
    pub(super) starts_with_keyframes: bool,
}

/// A file with packets that follow each other.
#[derive(Debug, Clone, Copy)]
pub(super) struct Segment {
    /// When the first packet is decoded, in units of the track.
    pub(super) start: u64,
    pub(super) duration: u64,
    /// Size in bytes.
    pub(super) len: u64,
}

impl MediaTrack<'_> {
    fn is_text(&self) -> bool {
        !matches!(self.track.kind, MediaKind::Video | MediaKind::Audio)
    }

    fn to_ns(&self, time: u64) -> u64 {
        rescale(time, self.track.timescale, 1_000_000_000)
    }

    /// Returns when the track ends, in nanoseconds.
    fn end_ns(&self) -> u64 {
        let last = self.segments.last();
        last.map_or(0, |last| self.to_ns(last.start.saturating_add(last.duration)))
    }

    /// Returns the bits per second of the whole track, and of the segment that has the most.
    fn bit_rates(&self) -> (u64, u64) {
        let rate = |len: u64, duration: u64| {
            let rate = u128::from(len) * 8 * 1_000_000_000 / u128::from(self.to_ns(duration).max(1));
            u64::try_from(rate).unwrap_or(u64::MAX).max(1)
        };
        let len = self.segments.iter().map(|segment| segment.len).sum();
        let duration = self
            .segments
            .iter()
            .fold(0u64, |sum, segment| sum.saturating_add(segment.duration));
        let average = rate(len, duration);
        let peak = self.segments.iter().map(|segment| rate(segment.len, segment.duration));
        (average, peak.max().unwrap_or(average).max(average))
    }

    fn language(&self) -> Option<String> {
        let language = self.track.language.as_deref()?;
        let is_valid = |language: &&str| {
            !language.is_empty() && language.chars().all(|char| char.is_ascii_alphanumeric() || char == '-')
        };
        Some(language)
            .filter(|language| *language != "und")
            .filter(is_valid)
            .map(str::to_owned)
    }
}

/// Formats nanoseconds as seconds.
fn seconds(ns: u64) -> String {
    let us = ns.saturating_add(500) / 1000;
    format!("{}.{:06}", us / 1_000_000, us % 1_000_000)
}

/// Writes the playlist of a track for HLS.
pub(super) fn encode_playlist(track: &MediaTrack<'_>) -> String {
    let durations = track.segments.iter().map(|segment| track.to_ns(segment.duration));
    let longest = durations.max().unwrap_or(0).div_ceil(1_000_000_000).max(1);
    let mut text = format!(
        "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:{longest}\n#EXT-X-MEDIA-SEQUENCE:1\n#EXT-X-PLAYLIST-TYPE:VOD\n"
    );
    if track.starts_with_keyframes {
        text.push_str("#EXT-X-INDEPENDENT-SEGMENTS\n");
    }
    let name = &track.name;
    if !track.is_text() {
        let _ = writeln!(text, "#EXT-X-MAP:URI=\"{name}-init.mp4\"");
    }
    for (number, segment) in (1..).zip(&track.segments) {
        let duration = seconds(track.to_ns(segment.duration));
        let _ = match track.is_text() {
            true => writeln!(text, "#EXTINF:{duration},\n{name}.vtt"),
            false => writeln!(text, "#EXTINF:{duration},\n{name}-{number}.m4s"),
        };
    }
    text.push_str("#EXT-X-ENDLIST\n");
    text
}

/// Returns a name that can be between quotes in a playlist.
fn to_attribute(text: &str) -> String {
    text.chars()
        .map(|char| match char {
            '"' => '\'',
            char if char.is_control() => ' ',
            char => char,
        })
        .collect()
}

/// Writes the playlist that has all the tracks for HLS.
pub(super) fn encode_master_playlist(tracks: &[MediaTrack<'_>]) -> String {
    let mut text = "#EXTM3U\n#EXT-X-VERSION:7\n".to_owned();
    if tracks.iter().all(|track| track.starts_with_keyframes) {
        text.push_str("#EXT-X-INDEPENDENT-SEGMENTS\n");
    }
    let of_kind = |kind: MediaKind| tracks.iter().filter(move |track| track.track.kind == kind);
    let has_video = of_kind(MediaKind::Video).next().is_some();
    let sounds: Vec<_> = of_kind(MediaKind::Audio).collect();
    let texts: Vec<_> = tracks.iter().filter(|track| track.is_text()).collect();
    for (kind, group, members) in [("AUDIO", "audio", &sounds), ("SUBTITLES", "text", &texts)] {
        for (position, member) in members.iter().enumerate() {
            let file_name = &member.name;
            let title = match &member.track.name {
                Some(name) if !name.is_empty() => to_attribute(name),
                _ => member.language().unwrap_or_else(|| file_name.clone()),
            };
            // Two members must have different names.
            let is_same = |other: &&&MediaTrack<'_>| {
                other.track.name == member.track.name && other.track.language == member.track.language
            };
            let title = match members[..position].iter().filter(is_same).count() {
                0 => title,
                count => format!("{title} {}", count + 1),
            };
            let _ = write!(text, "#EXT-X-MEDIA:TYPE={kind},GROUP-ID=\"{group}\",NAME=\"{title}\"");
            if let Some(language) = member.language() {
                let _ = write!(text, ",LANGUAGE=\"{language}\"");
            }
            let default = if kind == "AUDIO" && position == 0 { "YES" } else { "NO" };
            let _ = write!(text, ",DEFAULT={default},AUTOSELECT=YES");
            if let Some(audio) = member.track.entries.first().and_then(super::SampleEntry::audio) {
                let _ = write!(text, ",CHANNELS=\"{}\"", audio.channels);
            }
            let _ = writeln!(text, ",URI=\"{file_name}.m3u8\"");
        }
    }
    // Each video is another version. A movie without a video has its sounds, which are then versions too.
    let versions: Vec<_> = match has_video {
        true => of_kind(MediaKind::Video).collect(),
        false if sounds.is_empty() => texts.clone(),
        false => sounds.clone(),
    };
    let highest = |rate: fn((u64, u64)) -> u64| sounds.iter().map(|sound| rate(sound.bit_rates())).max().unwrap_or(0);
    let (average_sound, peak_sound) = (highest(|rates| rates.0), highest(|rates| rates.1));
    for version in versions {
        let (mut average, mut peak) = version.bit_rates();
        let mut codecs = vec![version.codec.as_str()];
        if has_video {
            average = average.saturating_add(average_sound);
            peak = peak.saturating_add(peak_sound);
            for sound in &sounds {
                if !codecs.contains(&sound.codec.as_str()) {
                    codecs.push(&sound.codec);
                }
            }
        }
        let codecs = codecs.join(",");
        let _ = write!(
            text,
            "#EXT-X-STREAM-INF:BANDWIDTH={peak},AVERAGE-BANDWIDTH={average},CODECS=\"{codecs}\""
        );
        let size = version
            .track
            .entries
            .first()
            .and_then(super::SampleEntry::dimensions)
            .filter(|_| has_video);
        if let Some(size) = size {
            let _ = write!(text, ",RESOLUTION={}x{}", size.width, size.height);
        }
        if !sounds.is_empty() {
            text.push_str(",AUDIO=\"audio\"");
        }
        if !texts.is_empty() {
            text.push_str(",SUBTITLES=\"text\"");
        }
        let _ = writeln!(text, "\n{}.m3u8", version.name);
    }
    text
}

/// Returns a text that can be in an XML file.
fn to_xml(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    for char in text.chars() {
        match char {
            '&' => output.push_str("&amp;"),
            '<' => output.push_str("&lt;"),
            '>' => output.push_str("&gt;"),
            '"' => output.push_str("&quot;"),
            char if char.is_control() || matches!(char, '\u{FFFE}' | '\u{FFFF}') => output.push(' '),
            char => output.push(char),
        }
    }
    output
}

/// Writes the list of the segments for DASH. Those that last as long as the one before are only counted.
fn put_timeline(text: &mut String, segments: &[Segment]) {
    text.push_str("          <SegmentTimeline>\n");
    let mut segments = segments.iter().peekable();
    let mut expected = None;
    while let Some(segment) = segments.next() {
        let mut next = segment.start.saturating_add(segment.duration);
        let mut count = 0;
        while let Some(other) = segments.next_if(|other| (other.start, other.duration) == (next, segment.duration)) {
            next = next.saturating_add(other.duration);
            count += 1;
        }
        text.push_str("            <S");
        if expected != Some(segment.start) {
            let _ = write!(text, " t=\"{}\"", segment.start);
        }
        let _ = write!(text, " d=\"{}\"", segment.duration);
        if count > 0 {
            let _ = write!(text, " r=\"{count}\"");
        }
        text.push_str("/>\n");
        expected = Some(next);
    }
    text.push_str("          </SegmentTimeline>\n");
}

/// Writes the manifest of DASH.
pub(super) fn encode_manifest(tracks: &[MediaTrack<'_>]) -> String {
    let duration = tracks.iter().map(MediaTrack::end_ns).max().unwrap_or(0);
    let timed = tracks.iter().filter(|track| !track.is_text());
    let longest = timed.flat_map(|track| track.segments.iter().map(|segment| track.to_ns(segment.duration)));
    let mut text = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<MPD xmlns=\"urn:mpeg:dash:schema:mpd:2011\" \
         profiles=\"urn:mpeg:dash:profile:isoff-live:2011\" type=\"static\" mediaPresentationDuration=\"PT{}S\" \
         minBufferTime=\"PT{}S\">\n  <Period id=\"1\" start=\"PT0S\">\n",
        seconds(duration),
        seconds(longest.max().unwrap_or(0).max(1_000_000_000)),
    );
    for track in tracks {
        put_adaptation_set(&mut text, track);
    }
    text.push_str("  </Period>\n</MPD>\n");
    text
}

fn put_adaptation_set(text: &mut String, track: &MediaTrack<'_>) {
    let name = &track.name;
    let (content, media_type) = match track.track.kind {
        MediaKind::Video => ("video", "video/mp4"),
        MediaKind::Audio => ("audio", "audio/mp4"),
        _ => ("text", "text/vtt"),
    };
    let _ = write!(
        text,
        "    <AdaptationSet contentType=\"{content}\" mimeType=\"{media_type}\""
    );
    if let Some(language) = track.language() {
        let _ = write!(text, " lang=\"{language}\"");
    }
    if !track.is_text() {
        text.push_str(" segmentAlignment=\"true\"");
        if track.starts_with_keyframes {
            text.push_str(" startWithSAP=\"1\"");
        }
    }
    text.push_str(">\n");
    if let Some(title) = track.track.name.as_deref().filter(|title| !title.is_empty()) {
        let _ = writeln!(text, "      <Label>{}</Label>", to_xml(title));
    }
    if let Some(protection) = &track.protection {
        let scheme = match protection.scheme {
            Scheme::Cenc => "cenc",
            Scheme::Cens => "cens",
            Scheme::Cbc1 => "cbc1",
            Scheme::Cbcs => "cbcs",
        };
        let _ = write!(
            text,
            "      <ContentProtection schemeIdUri=\"urn:mpeg:dash:mp4protection:2011\" value=\"{scheme}\" \
             xmlns:cenc=\"urn:mpeg:cenc:2013\" cenc:default_KID=\""
        );
        for (position, byte) in protection.key_id.iter().enumerate() {
            if matches!(position, 4 | 6 | 8 | 10) {
                text.push('-');
            }
            let _ = write!(text, "{byte:02x}");
        }
        text.push_str("\"/>\n");
    }
    let (_, peak) = track.bit_rates();
    let _ = write!(text, "      <Representation id=\"{name}\" bandwidth=\"{peak}\"");
    if track.is_text() {
        let _ = writeln!(text, ">\n        <BaseURL>{name}.vtt</BaseURL>");
    } else {
        let _ = write!(text, " codecs=\"{}\"", track.codec);
        let entry = track.track.entries.first();
        let size = entry.and_then(super::SampleEntry::dimensions);
        if let Some(size) = size.filter(|_| content == "video") {
            let _ = write!(text, " width=\"{}\" height=\"{}\"", size.width, size.height);
        }
        let audio = entry.and_then(super::SampleEntry::audio).filter(|_| content == "audio");
        if let Some(audio) = &audio {
            let _ = write!(text, " audioSamplingRate=\"{}\"", audio.sample_rate);
        }
        text.push_str(">\n");
        if let Some(audio) = &audio {
            let _ = writeln!(
                text,
                "        <AudioChannelConfiguration \
                 schemeIdUri=\"urn:mpeg:dash:23003:3:audio_channel_configuration:2011\" value=\"{}\"/>",
                audio.channels
            );
        }
        let _ = writeln!(
            text,
            "        <SegmentTemplate timescale=\"{}\" initialization=\"{name}-init.mp4\" media=\"{name}-$Number$.m4s\" \
             startNumber=\"1\">",
            track.track.timescale
        );
        put_timeline(text, &track.segments);
        text.push_str("        </SegmentTemplate>\n");
    }
    text.push_str("      </Representation>\n    </AdaptationSet>\n");
}

/// Writes a WebVTT file.
pub(super) fn encode_webvtt(track: &Track, codec: CodecName, cues: &[Cue]) -> String {
    let time = |time: i64| {
        let ms = track.to_ns(time).max(0) / 1_000_000;
        let (hours, minutes) = (ms / 3_600_000, ms / 60_000 % 60);
        format!("{hours:02}:{minutes:02}:{:02}.{:03}", ms / 1000 % 60, ms % 1000)
    };
    let mut text = "WEBVTT\n".to_owned();
    for cue in cues.iter().filter(|cue| cue.end > cue.start.max(0)) {
        text.push('\n');
        // A line with an arrow would be read as the times.
        let is_line = |text: &str| !text.trim().is_empty() && !text.contains(['\r', '\n']) && !text.contains("-->");
        if is_line(&cue.id) {
            let _ = writeln!(text, "{}", cue.id);
        }
        let _ = write!(text, "{} --> {}", time(cue.start), time(cue.end));
        if is_line(&cue.settings) {
            let _ = write!(text, " {}", cue.settings);
        }
        text.push('\n');
        // An empty line would end the text.
        for line in cue.to_webvtt(codec).lines().filter(|line| !line.trim().is_empty()) {
            let _ = writeln!(text, "{}", line.replace("-->", "--&gt;"));
        }
    }
    text
}
