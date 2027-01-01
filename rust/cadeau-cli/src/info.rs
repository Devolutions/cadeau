//! `cadeau info`

use std::fs::File;
use std::io::{self, Write};
use std::path::Path;

use xmf_media::Container;
use xmf_mp4::file::{CodecName, MediaKind, SampleEntry};
use xmf_webm::{
    CodecId, ParseError, Problem, ProblemKind, Reader, SegmentHeader, SimpleTag, TagTarget, Track, TrackEncoding,
    TrackSettings,
};

use crate::args::{Args, Opt, JSON};
use crate::check::find_problems;
use crate::failure::{Failure, Outcome};
use crate::input;
use crate::json::{Json, Object};
use crate::key::{to_hex, Key, KEY};
use crate::problem;
use crate::text::{clean, quoted, Count, Time};

pub(crate) const OPTIONS: &[Opt] = &[KEY, JSON];

/// What a recording has.
#[derive(Debug)]
struct Info {
    container: Container,
    /// Whether a file that is read like WebM can have what only Matroska allows.
    is_matroska: bool,
    size: u64,
    duration_ns: u64,
    /// `None` when the format does not tell it.
    is_finished: Option<bool>,
    title: Option<String>,
    tracks: Vec<TrackInfo>,
    tags: Vec<TagInfo>,
    /// Start and title of each one.
    chapters: Vec<(u64, String)>,
    attachments: Vec<AttachmentInfo>,
    /// How many there are. This does not check them.
    signatures: u64,
    problems: Vec<Problem>,
    outcome: Outcome,
}

/// File that is inside a Matroska file.
#[derive(Debug)]
struct AttachmentInfo {
    name: String,
    media_type: String,
    size: u64,
}

#[derive(Debug)]
struct TrackInfo {
    number: u8,
    kind: Kind,
    codec: String,
    name: Option<String>,
    /// The ID of its key, if it is encrypted.
    key_id: Option<String>,
    /// Without the key, encrypted frames cannot be read. Compressed ones never can.
    frames: Result<Frames, TrackEncoding>,
}

#[derive(Debug)]
enum Kind {
    Video {
        width: u32,
        height: u32,
    },
    Audio {
        sample_rate: f32,
        channels: u32,
    },
    Text,
    /// Other data, such as time codes.
    Other,
}

/// What the frames of a track are.
#[derive(Debug, Default)]
struct Frames {
    count: u64,
    bytes: u64,
    key_frames: u64,
    last_key_ns: Option<u64>,
    /// Longest time between two key frames.
    max_key_gap_ns: u64,
    /// End of the last one, or its start if its duration is not known.
    end_ns: u64,
}

#[derive(Debug)]
struct TagInfo {
    name: String,
    value: String,
    target: Option<Target>,
}

/// What a tag is about, when it is not the whole file.
#[derive(Debug, Clone, Copy)]
enum Target {
    Track(u8),
    /// Start of the chapter.
    Chapter(u64),
}

impl Frames {
    fn add(&mut self, time_ns: u64, duration_ns: u64, is_key_frame: bool, data: &[u8]) {
        self.count += 1;
        self.bytes += data.len() as u64;
        self.end_ns = self.end_ns.max(time_ns.saturating_add(duration_ns));
        if is_key_frame {
            self.key_frames += 1;
            let gap_ns = self.last_key_ns.map_or(0, |last_ns| time_ns.saturating_sub(last_ns));
            self.max_key_gap_ns = self.max_key_gap_ns.max(gap_ns);
            self.last_key_ns = Some(time_ns);
        }
    }
}

pub(crate) fn run(mut args: Args, stdout: &mut dyn Write) -> Result<Outcome, Failure> {
    let path = args.take_file()?;
    let key = Key::take(&mut args, &KEY)?;
    let (file, container) = input::open(&path)?;
    let info = if container == Container::Mp4 {
        read_mp4(&path, file)?
    } else {
        read_webm(&path, file, key.as_ref())?
    };
    let result = if args.has(JSON.name) {
        write!(stdout, "{}", to_json(&info).lines())
    } else {
        write_text(&info, stdout)
    };
    result.map_err(Failure::Stdout)?;
    Ok(info.outcome)
}

fn size_of(path: &Path, file: &File) -> Result<u64, Failure> {
    let metadata = file.metadata().map_err(|error| Failure::read(path, &error))?;
    Ok(metadata.len())
}

fn read_mp4(path: &Path, file: File) -> Result<Info, Failure> {
    let failure = |error: xmf_mp4::ParseError| Failure::read(path, &error);
    let size = size_of(path, &file)?;
    let track_count = xmf_mp4::file::Reader::new(&file).map_err(failure)?.tracks().len();
    let recording = match xmf_mp4::Recording::parse(&file) {
        Ok(recording) => {
            let extras = usize::from(recording.audio().is_some()) + usize::from(recording.has_events());
            if track_count != 1 + extras {
                return read_any_mp4(path, &file, size);
            }
            recording
        }
        Err(xmf_mp4::ParseError::Io(error)) => return Err(Failure::read(path, &error)),
        // It does not come from this library.
        Err(_) => return read_any_mp4(path, &file, size),
    };
    let dimensions = recording.dimensions();
    let codec = match recording.codec() {
        xmf_mp4::Codec::H264 => "h264",
        xmf_mp4::Codec::Av1 => "av1",
        xmf_mp4::Codec::Vp9 => "vp9",
        xmf_mp4::Codec::Vp8 => "vp8",
        _ => "unknown",
    };
    let duration_ns = recording.duration_ns();
    let mut kinds = vec![(
        xmf_mp4::Track::Video,
        Kind::Video {
            width: dimensions.width,
            height: dimensions.height,
        },
        codec,
        None,
    )];
    if let Some(audio) = recording.audio() {
        let kind = Kind::Audio {
            sample_rate: 48_000.0,
            channels: audio.channels().unwrap_or(0).into(),
        };
        kinds.push((xmf_mp4::Track::Audio, kind, "opus", None));
    }
    if recording.has_events() {
        kinds.push((xmf_mp4::Track::Events, Kind::Text, "tx3g", Some("Events")));
    }
    let tags = recording.tags().iter().map(|(name, value)| TagInfo {
        name: name.clone(),
        value: value.clone(),
        target: None,
    });
    let tags = tags.collect();
    let mut frames: Vec<_> = kinds.iter().map(|_| Frames::default()).collect();
    let mut packets = recording.into_frames();
    while let Some(frame) = packets.next_frame().map_err(failure)? {
        let index = kinds.iter().position(|(track, ..)| *track == frame.track);
        if let Some(frames) = index.and_then(|index| frames.get_mut(index)) {
            frames.add(frame.timestamp_ns, 0, frame.is_keyframe, frame.data);
        }
    }
    let tracks = (1..).zip(kinds).zip(frames);
    let tracks = tracks.map(|((number, (_, kind, codec, name)), frames)| TrackInfo {
        number,
        kind,
        codec: codec.to_owned(),
        name: name.map(str::to_owned),
        key_id: None,
        frames: Ok(frames),
    });
    Ok(Info {
        container: Container::Mp4,
        is_matroska: false,
        size,
        duration_ns,
        is_finished: None,
        title: None,
        tracks: tracks.collect(),
        tags,
        chapters: Vec::new(),
        attachments: Vec::new(),
        signatures: 0,
        problems: Vec::new(),
        outcome: Outcome::Done,
    })
}

/// Reads a file that other programs made, with any tracks.
fn read_any_mp4(path: &Path, file: &File, size: u64) -> Result<Info, Failure> {
    let reader = xmf_mp4::file::Reader::new(file);
    let mut reader = reader.map_err(|error| Failure::read(path, &error))?;
    let mut tracks = Vec::new();
    for (number, track) in (1..=u8::MAX).zip(reader.tracks()) {
        let is_encrypted = track.entries.iter().any(SampleEntry::is_encrypted);
        tracks.push(TrackInfo {
            number,
            kind: describe_mp4_track(track),
            codec: name_mp4_codec(track.entries.first()),
            name: track.name.clone(),
            key_id: track
                .entries
                .iter()
                .find_map(SampleEntry::protection)
                .map(|found| to_hex(&found.key_id)),
            frames: if is_encrypted {
                Err(TrackEncoding::Encrypted)
            } else {
                Ok(Frames::default())
            },
        });
    }
    for number in 0..reader.tracks().len() {
        let is_read = tracks.get(number).is_some_and(|track| track.frames.is_ok());
        reader.set_track_enabled(number, is_read);
    }
    while let Some(packet) = reader.next_packet().map_err(|error| Failure::read(path, &error))? {
        if let Some(Ok(frames)) = tracks.get_mut(packet.track).map(|track| &mut track.frames) {
            // What is before the start is only for the decoder.
            let time_ns = u64::try_from(packet.presentation_ns).unwrap_or(0);
            frames.add(time_ns, 0, packet.is_keyframe, packet.data);
        }
    }
    let chapters = reader.read_chapters().map_err(|error| Failure::read(path, &error))?;
    let tags = reader.tags().iter().map(|(name, value)| TagInfo {
        name: name.clone(),
        value: value.clone(),
        target: None,
    });
    let chapters = chapters.into_iter().map(|chapter| (chapter.start_ns, chapter.title));
    Ok(Info {
        container: Container::Mp4,
        is_matroska: false,
        size,
        duration_ns: reader.duration_ns(),
        is_finished: None,
        title: None,
        tags: tags.collect(),
        tracks,
        chapters: chapters.collect(),
        attachments: Vec::new(),
        signatures: 0,
        problems: Vec::new(),
        outcome: Outcome::Done,
    })
}

fn describe_mp4_track(track: &xmf_mp4::file::Track) -> Kind {
    let entry = track.entries.first();
    match track.kind {
        MediaKind::Video => {
            let size = entry.and_then(SampleEntry::dimensions);
            Kind::Video {
                width: size.map_or(0, |size| size.width),
                height: size.map_or(0, |size| size.height),
            }
        }
        MediaKind::Audio => {
            let settings = entry.and_then(SampleEntry::audio);
            let sample_rate = settings.map_or(0.0, |settings| settings.sample_rate);
            Kind::Audio {
                // Rates above 65535 are often missing. The times then have the same unit.
                #[allow(clippy::cast_possible_truncation, reason = "a rate does not need more precision")]
                sample_rate: if sample_rate > 0.0 {
                    sample_rate
                } else {
                    f64::from(track.timescale)
                } as f32,
                channels: settings.map_or(0, |settings| settings.channels),
            }
        }
        MediaKind::Text => Kind::Text,
        _ => Kind::Other,
    }
}

/// Returns the usual name of a codec, or its type in the file if this program does not know it.
fn name_mp4_codec(entry: Option<&SampleEntry>) -> String {
    match entry.map(|entry| (entry.codec(), entry.format())) {
        None => "unknown".to_owned(),
        // The events of recordings have this name.
        Some((CodecName::TimedText, _)) => "tx3g".to_owned(),
        Some((CodecName::Unknown, format)) => to_text(&format),
        Some((codec, _)) => codec.to_string(),
    }
}

fn read_webm(path: &Path, file: File, key: Option<&Key>) -> Result<Info, Failure> {
    let failure = |error: ParseError| Failure::read(path, &error);
    let size = size_of(path, &file)?;
    let mut reader = Reader::new_complete(file).map_err(failure)?;
    if let Some(key) = key {
        key.unlock(path, &mut reader)?;
    }
    let mut tracks = Vec::new();
    for index in 0..reader.header().tracks.len() {
        let Some(number) = reader.header().track_number(index) else {
            continue;
        };
        let encoding = reader.track_encoding(number);
        // Each of their frames would be an error.
        reader.set_track_enabled(number, encoding.is_none());
        tracks.push(TrackInfo {
            number: number.get(),
            frames: encoding.map_or_else(|| Ok(Frames::default()), Err),
            ..describe_track(&reader.header().tracks[index])
        });
    }

    let mut problems = find_problems(path, None)?;
    let outcome = problem::outcome(&problems);
    loop {
        match reader.next_frame() {
            Ok(None) => break,
            Ok(Some(packet)) => {
                let frame = packet.frame;
                let track = tracks.iter_mut().find(|track| track.number == frame.track.get());
                if let Some(Ok(frames)) = track.map(|track| &mut track.frames) {
                    let duration_ns = packet.duration_ns.unwrap_or(0);
                    frames.add(frame.timestamp_ns, duration_ns, frame.is_keyframe, frame.data);
                }
            }
            Err(ParseError::Io(error)) => return Err(Failure::read(path, &error)),
            // The check found it too.
            Err(_) => {}
        }
    }
    let is_unfinished = |problem: &Problem| problem.kind == ProblemKind::Unfinished;
    let is_finished = !problems.iter().any(is_unfinished);
    problems.retain(|problem| !is_unfinished(problem));
    let ends = tracks.iter().filter_map(|track| track.frames.as_ref().ok());
    let end_ns = ends.map(|frames| frames.end_ns).max().unwrap_or(0);

    let header = reader.header();
    // They are always in the last track.
    let signatures = header.tracks.last().filter(|track| track.is_signatures());
    let signatures = signatures.and_then(|_| tracks.last()?.frames.as_ref().ok());
    Ok(Info {
        container: Container::WebM,
        is_matroska: reader.is_matroska(),
        size,
        duration_ns: reader.duration_ns().unwrap_or(end_ns),
        is_finished: Some(is_finished),
        title: header.title.as_deref().map(to_text),
        tags: read_tags(header),
        chapters: read_chapters(&header.chapters),
        attachments: reader.attachments().iter().map(AttachmentInfo::new).collect(),
        signatures: signatures.map_or(0, |frames| frames.count),
        tracks,
        problems,
        outcome,
    })
}

fn describe_track(track: &Track) -> TrackInfo {
    let kind = match &track.settings {
        TrackSettings::Video(video) => Kind::Video {
            width: video.size.width,
            height: video.size.height,
        },
        TrackSettings::Audio(audio) => Kind::Audio {
            sample_rate: audio.output_sampling_frequency.unwrap_or(audio.sampling_frequency),
            channels: audio.channels,
        },
        TrackSettings::Other(_) => Kind::Other,
        _ => Kind::Text,
    };
    // Programs can rely on these names.
    let codec = match &track.codec_id {
        CodecId::Vp8 => "vp8",
        CodecId::Vp9 => "vp9",
        CodecId::Av1 => "av1",
        CodecId::Opus => "opus",
        CodecId::Vorbis => "vorbis",
        CodecId::WebVtt(_) => "webvtt",
        other => &to_text(other.as_bytes()),
    };
    TrackInfo {
        number: 0,
        kind,
        codec: codec.to_owned(),
        name: track.name.as_deref().map(to_text),
        key_id: track.encryption.as_ref().map(|encryption| to_hex(&encryption.key_id)),
        frames: Ok(Frames::default()),
    }
}

fn to_text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

impl AttachmentInfo {
    fn new(attachment: &xmf_webm::Attachment) -> Self {
        Self {
            name: to_text(&attachment.name),
            media_type: to_text(&attachment.media_type),
            size: attachment.size,
        }
    }
}

/// Lists the chapters that are not hidden, each followed by those inside it.
fn read_chapters(chapters: &[xmf_webm::Chapter]) -> Vec<(u64, String)> {
    let mut all = Vec::new();
    for chapter in chapters.iter().filter(|chapter| !chapter.is_hidden) {
        let title = chapter.titles.first().map(|title| to_text(&title.text));
        all.push((chapter.start_ns, title.unwrap_or_default()));
        all.extend(read_chapters(&chapter.chapters));
    }
    all
}

/// Returns the start of a chapter, which can be inside another one.
fn find_chapter(chapters: &[xmf_webm::Chapter], uid: u64) -> Option<u64> {
    chapters.iter().find_map(|chapter| {
        if chapter.uid == Some(uid) {
            Some(chapter.start_ns)
        } else {
            find_chapter(&chapter.chapters, uid)
        }
    })
}

fn read_tags(header: &SegmentHeader) -> Vec<TagInfo> {
    let mut tags = Vec::new();
    for tag in &header.tags {
        let target = tag.targets.first().and_then(|target| match target {
            TagTarget::Track(number) => Some(Target::Track(number.get())),
            TagTarget::Chapter(uid) => find_chapter(&header.chapters, *uid).map(Target::Chapter),
            _ => None,
        });
        add_tags(&mut tags, &tag.simple_tags, "", target);
    }
    tags
}

/// Adds tags, and those inside them with a name such as `ARTIST/URL`.
fn add_tags(tags: &mut Vec<TagInfo>, simple_tags: &[SimpleTag], parent: &str, target: Option<Target>) {
    for tag in simple_tags {
        let name = format!("{parent}{}", to_text(&tag.name));
        let value = match &tag.binary {
            Some(data) => format!("({})", Count(data.len() as u64, "byte")),
            None => to_text(&tag.value),
        };
        let inside = format!("{name}/");
        tags.push(TagInfo { name, value, target });
        add_tags(tags, &tag.simple_tags, &inside, target);
    }
}

fn to_json(info: &Info) -> Object {
    let container = match info.container {
        Container::Mp4 => "mp4",
        _ if info.is_matroska => "matroska",
        _ => "webm",
    };
    let tags = info.tags.iter().map(|tag| {
        let object = Object::default()
            .with("name", tag.name.as_str())
            .with("value", tag.value.as_str());
        match tag.target {
            None => object,
            Some(Target::Track(number)) => object.with("track", u64::from(number)),
            Some(Target::Chapter(start_ns)) => object.with("chapterStartNs", start_ns),
        }
    });
    let chapters = info.chapters.iter().map(|(start_ns, title)| {
        Object::default()
            .with("startNs", *start_ns)
            .with("title", title.as_str())
    });
    let attachments = info.attachments.iter().map(|attachment| {
        Object::default()
            .with("name", attachment.name.as_str())
            .with("mediaType", attachment.media_type.as_str())
            .with("size", attachment.size)
    });
    Object::default()
        .with("version", 1)
        .with("container", container)
        .with("size", info.size)
        .with("durationNs", info.duration_ns)
        .with_some("isFinished", info.is_finished)
        .with_some("title", info.title.as_deref())
        .with("tracks", info.tracks.iter().map(track_to_json).collect::<Json>())
        .with("tags", tags.collect::<Json>())
        .with("chapters", chapters.collect::<Json>())
        .with_some("attachments", info.is_matroska.then(|| attachments.collect::<Json>()))
        .with("uncheckedSignatures", info.signatures)
        .with("problems", info.problems.iter().map(problem::to_json).collect::<Json>())
}

fn track_to_json(track: &TrackInfo) -> Object {
    let object = Object::default().with("number", u64::from(track.number));
    let codec = track.codec.as_str();
    let object = match track.kind {
        Kind::Video { width, height } => object
            .with("type", "video")
            .with("codec", codec)
            .with("width", u64::from(width))
            .with("height", u64::from(height)),
        Kind::Audio { sample_rate, channels } => object
            .with("type", "audio")
            .with("codec", codec)
            .with("sampleRate", sample_rate)
            .with("channels", u64::from(channels)),
        Kind::Text => object.with("type", "text").with("codec", codec),
        Kind::Other => object.with("type", "other").with("codec", codec),
    };
    let object = object.with_some("name", track.name.as_deref());
    let object = match &track.frames {
        Err(encoding) => object.with("encoding", encoding_name(*encoding)),
        Ok(frames) => {
            let object = object.with("frames", frames.count).with("bytes", frames.bytes);
            if matches!(track.kind, Kind::Video { .. }) {
                object
                    .with("keyFrames", frames.key_frames)
                    .with("maxKeyFrameGapNs", frames.max_key_gap_ns)
            } else {
                object
            }
        }
    };
    object.with_some("keyId", track.key_id.as_deref())
}

fn encoding_name(encoding: TrackEncoding) -> &'static str {
    match encoding {
        TrackEncoding::Encrypted => "encrypted",
        _ => "compressed",
    }
}

fn write_text(info: &Info, output: &mut dyn Write) -> io::Result<()> {
    let container = match info.container {
        Container::Mp4 => "MP4",
        _ if info.is_matroska => "Matroska",
        _ => "WebM",
    };
    writeln!(output, "Container    {container}, {}", Count(info.size, "byte"))?;
    let state = if info.is_finished == Some(false) {
        ", not finished"
    } else {
        ""
    };
    writeln!(output, "Duration     {}{state}", Time(info.duration_ns))?;
    if let Some(title) = &info.title {
        writeln!(output, "Title        {}", clean(title))?;
    }
    if info.signatures > 0 {
        let count = info.signatures;
        writeln!(output, "Signatures   {count}, not checked: \"cadeau verify\" does it")?;
    }
    writeln!(output)?;
    for track in &info.tracks {
        write_track(track, output)?;
    }
    let has_more = !info.tags.is_empty() || !info.chapters.is_empty() || !info.attachments.is_empty();
    if has_more || !info.problems.is_empty() {
        writeln!(output)?;
    }
    for (index, tag) in info.tags.iter().enumerate() {
        let title = if index == 0 { "Tags" } else { "" };
        write!(output, "{title:<13}{} = {}", clean(&tag.name), clean(&tag.value))?;
        match tag.target {
            None => writeln!(output)?,
            Some(Target::Track(number)) => writeln!(output, " (track {number})")?,
            Some(Target::Chapter(start_ns)) => writeln!(output, " (chapter at {})", Time(start_ns))?,
        }
    }
    for (index, (start_ns, name)) in info.chapters.iter().enumerate() {
        let title = if index == 0 { "Chapters" } else { "" };
        writeln!(output, "{title:<13}{}  {}", Time(*start_ns), clean(name))?;
    }
    for (index, attachment) in info.attachments.iter().enumerate() {
        let title = if index == 0 { "Attached" } else { "" };
        let AttachmentInfo { name, media_type, size } = attachment;
        writeln!(
            output,
            "{title:<13}{} ({}, {})",
            clean(name),
            clean(media_type),
            Count(*size, "byte")
        )?;
    }
    for (index, problem) in info.problems.iter().enumerate() {
        let title = if index == 0 { "Problems" } else { "" };
        writeln!(output, "{title:<13}{}", problem::Text(problem))?;
    }
    Ok(())
}

fn write_track(track: &TrackInfo, output: &mut dyn Write) -> io::Result<()> {
    let codec = match track.codec.as_str() {
        "vp8" => "VP8".to_owned(),
        "vp9" => "VP9".to_owned(),
        "av1" => "AV1".to_owned(),
        "h264" => "H.264".to_owned(),
        "hevc" => "HEVC".to_owned(),
        "aac" | "mp3" | "flac" | "alac" => track.codec.to_ascii_uppercase(),
        "opus" => "Opus".to_owned(),
        "vorbis" => "Vorbis".to_owned(),
        "webvtt" => "WebVTT".to_owned(),
        "tx3g" => "3GPP".to_owned(),
        other => clean(other),
    };
    write!(output, "Track {:<7}", track.number)?;
    match track.kind {
        Kind::Video { width, height } => write!(output, "Video, {codec}, {width}x{height}")?,
        Kind::Audio { sample_rate, channels } => {
            write!(
                output,
                "Audio, {codec}, {sample_rate} Hz, {}",
                Count(channels.into(), "channel")
            )?;
        }
        Kind::Text => write!(output, "Text, {codec}")?,
        Kind::Other => write!(output, "Other, {codec}")?,
    }
    if let Some(name) = &track.name {
        write!(output, ", {}", quoted(name.as_ref()))?;
    }
    writeln!(output)?;
    if let Some(id) = &track.key_id {
        writeln!(output, "{:<13}encrypted, key ID {id}", "")?;
    }
    let frames = match &track.frames {
        Ok(frames) => frames,
        Err(encoding) => {
            let reason = match encoding {
                TrackEncoding::Encrypted => "without the key, its frames cannot be read",
                _ => "compressed: its frames cannot be read",
            };
            return writeln!(output, "{:<13}{reason}", "");
        }
    };
    let unit = if matches!(track.kind, Kind::Text) {
        "text"
    } else {
        "frame"
    };
    write!(output, "{:<13}{}", "", Count(frames.count, unit))?;
    if matches!(track.kind, Kind::Video { .. }) {
        write!(output, ", {}", Count(frames.key_frames, "key frame"))?;
        if frames.key_frames > 1 {
            write!(output, " at most {} apart", Time(frames.max_key_gap_ns))?;
        }
    }
    writeln!(output, ", {}", Count(frames.bytes, "byte"))
}
