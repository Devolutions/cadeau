//! Writes files in all the ways that XMF has, and compares what FFmpeg and our readers find in them.

use std::fs;
use std::io::BufReader;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};
use std::thread;

use xmf_media::{Container, Converter, ConverterSettings, Losses, RedactArea, Redactor, VideoCodec};
use xmf_webm::{FileOptions, InvalidPictures, SplitLimits, TextCue};

use crate::compare::{compare_encoded, compare_shown};
use crate::decode::{ffmpeg_pictures, ffmpeg_sound, our_pictures, our_sound, Shown};
use crate::movie::{Data, Kind, Track};
use crate::run::{failure, general, is_expected, make, make_inputs, Finding, Results};
use crate::script::{Script, EVENTS, TAGS};
use crate::{cases, compare, compare_cut, compare_join, ffprobe, mp4, protect, seek, webm, Difference, Failure, Movie};

const SECOND: u64 = 1_000_000_000;

/// Where the copy of a part starts and ends, in nanoseconds.
const CUT: (u64, u64) = (1_250_000_000, 2_250_000_000);

/// What is hidden: columns, rows, and times in nanoseconds.
const HIDDEN: RedactArea = {
    let mut area = area(16, 16, 40, 32);
    area.start_ns = 1_400_000_000;
    area.end_ns = 1_900_000_000;
    area
};

const fn area(x: u32, y: u32, width: u32, height: u32) -> RedactArea {
    RedactArea {
        x,
        y,
        width,
        height,
        start_ns: 0,
        end_ns: u64::MAX,
        picture_size: None,
        style: xmf_media::RedactStyle::Black,
    }
}

/// The formats and the codecs of the converter.
const CONVERSIONS: [(&str, VideoCodec, Container); 7] = [
    ("vp8.webm", VideoCodec::Vp8, Container::WebM),
    ("vp9.webm", VideoCodec::Vp9, Container::WebM),
    ("av1.webm", VideoCodec::Av1, Container::WebM),
    ("vp8.mp4", VideoCodec::Vp8, Container::Mp4),
    ("vp9.mp4", VideoCodec::Vp9, Container::Mp4),
    ("av1.mp4", VideoCodec::Av1, Container::Mp4),
    ("h264.mp4", VideoCodec::H264, Container::Mp4),
];

fn name(path: &Path) -> String {
    path.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

fn is_mp4(path: &Path) -> bool {
    path.extension().is_some_and(|extension| extension == "mp4")
}

pub(crate) fn difference(what: impl Into<String>, detail: impl Into<String>) -> Difference {
    Difference {
        what: what.into(),
        codec: String::new(),
        detail: detail.into(),
    }
}

/// What both programs found in a file.
#[derive(Debug, Clone)]
pub(crate) struct Content {
    movie: Movie,
    /// `None` when our decoders do not support the codec.
    pictures: Option<Vec<Shown>>,
    /// Number of samples that our decoder gives.
    sound_len: usize,
    /// Size and checksum of these samples.
    sound: Data,
    texts: Vec<Text>,
}

/// Returns the messages of `ffprobe` when it reads all the packets.
fn probe_messages(path: &Path) -> Result<String, Failure> {
    let args = ["-hide_banner", "-v", "warning", "-show_streams", "-show_packets"];
    let output = Command::new("ffprobe").args(args).arg(path).output()?;
    Ok(String::from_utf8_lossy(&output.stderr).trim().to_owned())
}

/// Time, kind and content of an event or of another text.
type Text = (u64, String, String);

/// Returns the texts of a file, as our readers give them.
fn texts(path: &Path) -> Result<Vec<Text>, Failure> {
    let mut texts = Vec::new();
    if is_mp4(path) {
        let file = BufReader::new(fs::File::open(path)?);
        let mut frames = xmf_mp4::Recording::parse(file)?.into_frames();
        while let Some(frame) = frames.next_frame()? {
            if let Some((kind, text)) = frame.event() {
                texts.push((frame.timestamp_ns, kind.to_owned(), text.to_owned()));
            }
        }
    } else {
        let mut reader = webm::open(path)?;
        let is_text =
            |track: &xmf_webm::Track| matches!(track.codec_id, xmf_webm::CodecId::WebVtt(_)) && !track.is_signatures();
        let is_text: Vec<bool> = reader.header().tracks.iter().map(is_text).collect();
        while let Some(packet) = reader.next_frame()? {
            let cue = is_text[usize::from(packet.frame.track.get()) - 1].then(|| TextCue::parse(packet.frame.data));
            if let Some(cue) = cue.flatten() {
                texts.push((
                    packet.frame.timestamp_ns,
                    cue.identifier.to_owned(),
                    cue.text.to_owned(),
                ));
            }
        }
    }
    Ok(texts)
}

/// Compares a recording with what the recorder received.
fn compare_script(script: &Script, content: &Content) -> Vec<Difference> {
    let mut found = Vec::new();
    let pictures = content.pictures.as_deref().unwrap_or(&[]);
    // Without sound and events, a picture has the time when it is encoded, which is up to one interval later.
    let is_exact = script.audio.is_some() || script.has_events;
    let max_late_ns = if is_exact { 1_100_000 } else { 101_000_000 };
    for (time, size) in script.pictures() {
        let even = |value: u32| value.next_multiple_of(2) as usize;
        let size = (even(size.0), even(size.1));
        let time_ns = i64::try_from(time).unwrap_or(i64::MAX) * 1_000_000;
        let is_near = |shown: &&Shown| (-1_100_000..=max_late_ns).contains(&(shown.time_ns - time_ns));
        match pictures.iter().find(is_near) {
            None => found.push(difference("picture not recorded", format!("at {time} ms"))),
            Some(shown) if shown.size != size => {
                let detail = format!("at {time} ms: {size:?} became {:?}", shown.size);
                found.push(difference("size of a recorded picture", detail));
            }

            Some(_) => {}
        }
    }
    let end_ns = i64::try_from(script.end).unwrap_or(i64::MAX) * 1_000_000;
    let duration_ns = content.movie.duration_ns.unwrap_or(0);
    // A picture of H.264 lasts as long as the one before.
    if (duration_ns - end_ns).abs() >= 100_000_000 - 1_000_000 {
        let detail = format!("{end_ns} became {duration_ns}");
        found.push(difference("duration of a recording", detail));
    }
    for (name, value) in TAGS.iter().filter(|_| script.has_tags) {
        let actual = content.movie.tags.get(*name);
        if actual.map(String::as_str) != Some(value) {
            found.push(difference("recorded tag", format!("{name}={value} became {actual:?}")));
        }
    }
    let count = 1 + usize::from(script.audio.is_some()) + usize::from(script.has_events);
    if content.movie.tracks.len() != count {
        let detail = format!("{count} became {}", content.movie.tracks.len());
        found.push(difference("number of recorded tracks", detail));
    }
    let expected = EVENTS.iter().filter(|_| script.has_events);
    let expected = expected.map(|(time, kind, text)| (time * 1_000_000, (*kind).to_owned(), (*text).to_owned()));
    found.extend(compare_texts(&expected.collect::<Vec<_>>(), &content.texts));
    found
}

fn compare_sound_len(expected: usize, actual: usize) -> Vec<Difference> {
    if expected == actual {
        return Vec::new();
    }
    vec![difference(
        "number of samples in the copy",
        format!("{expected} became {actual}"),
    )]
}

fn compare_texts(expected: &[Text], actual: &[Text]) -> Vec<Difference> {
    let is_same = |a: &Text, b: &Text| a.0.abs_diff(b.0) <= 1_100_000 && a.1 == b.1 && a.2 == b.2;
    if expected.len() == actual.len() && expected.iter().zip(actual).all(|(a, b)| is_same(a, b)) {
        return Vec::new();
    }
    vec![difference("events", format!("{expected:?} became {actual:?}"))]
}

/// Reads a file, and compares FFmpeg with our readers and decoders when it is there.
pub(crate) fn check(path: &Path, has_ffmpeg: bool, found: &mut Vec<Difference>) -> Result<Option<Content>, Failure> {
    let mut content = match protect::key_id_of(path) {
        Err(error) => {
            found.push(failure("our reader fails", &*error));
            None
        }
        Ok(None) if has_ffmpeg => check_with_ffmpeg(path, found)?,
        Ok(Some(id)) if has_ffmpeg => {
            let theirs = ffprobe::read_encrypted(path)?;
            // Some programs look into the frames before they are decrypted, and must not lose any.
            let counts = |movie: &Movie| movie.tracks.iter().map(|track| track.packets.len()).collect::<Vec<_>>();
            let (expected, actual) = (counts(&theirs), counts(&ffprobe::read(path)?));
            if expected != actual {
                found.push(difference(
                    "encrypted frames that FFmpeg drops",
                    format!("{expected:?} became {actual:?}"),
                ));
            }
            for line in probe_messages(path)?.lines() {
                // The decoders also say something, since they get encrypted frames.
                let is_about_file = line.starts_with("[matroska") || line.starts_with("[in#");
                if is_about_file && !line.contains("Could not find codec parameters") {
                    found.push(difference(format!("ffprobe says: {}", general(line)), line));
                }
            }
            let content = check_alone(path, found);
            if let Some(content) = &content {
                found.extend(protect::compare_encrypted(&theirs, &content.movie, &id));
                found.extend(protect::compare_with_openssl(path, &theirs, &content.movie, &id)?);
            }
            content
        }
        Ok(_) => check_alone(path, found),
    };
    if let Some(content) = &mut content {
        protect::remove_signatures(&mut content.movie);
    }
    Ok(content)
}

/// Reads a file without FFmpeg.
fn check_alone(path: &Path, found: &mut Vec<Difference>) -> Option<Content> {
    let movie = if is_mp4(path) {
        mp4::read(path)
    } else {
        webm::read(path)
    };
    let movie = match movie {
        Ok(movie) => movie,
        Err(error) => {
            found.push(failure("our reader fails", &*error));
            return None;
        }
    };
    let decoded = our_pictures(path).and_then(|pictures| Ok((pictures, our_sound(path)?, texts(path)?)));
    match decoded {
        Ok((pictures, sound, texts)) => {
            let sound = sound.unwrap_or_default();
            Some(Content {
                movie,
                pictures,
                sound_len: sound.len(),
                sound: sound_data(&sound),
                texts,
            })
        }
        Err(error) => {
            found.push(failure("our decoder fails", &*error));
            None
        }
    }
}

/// Reads a file with FFmpeg, which must have nothing to say.
pub(crate) fn probe(path: &Path, found: &mut Vec<Difference>) -> Result<Movie, Failure> {
    for line in probe_messages(path)?.lines().take(20) {
        found.push(difference(format!("ffprobe says: {}", general(line)), line));
    }
    found.dedup_by(|a, b| a.what == b.what);
    ffprobe::read(path)
}

fn sound_data(samples: &[f32]) -> Data {
    let bytes: Vec<u8> = samples.iter().flat_map(|sample| sample.to_le_bytes()).collect();
    Data::new(&bytes)
}

fn check_with_ffmpeg(path: &Path, found: &mut Vec<Difference>) -> Result<Option<Content>, Failure> {
    let warn = |found: &mut Vec<Difference>, program: &str, messages: &str| {
        // The first two are about FFmpeg and its options, and the last one is about the line before.
        let is_about_file = |line: &&str| {
            !line.contains("Discarding stream metadata")
                && !line.contains("Ignoring unsupported WebM alpha channel")
                && !line.contains("Last message repeated")
        };
        for line in messages.lines().filter(is_about_file) {
            let what = format!("{program} says: {}", general(line));
            if !found.iter().any(|other| other.what == what) {
                found.push(difference(what, line));
            }
        }
    };
    warn(found, "ffprobe", &probe_messages(path)?);
    let (their_pictures, messages) = ffmpeg_pictures(path)?;
    warn(found, "ffmpeg", &messages);
    let expected = match ffprobe::read(path) {
        Ok(expected) => expected,
        Err(error) => {
            found.push(failure("FFmpeg cannot read it", &*error));
            return Ok(None);
        }
    };
    let mut sounds = expected.tracks.iter().filter(|track| track.kind == Some(Kind::Audio));
    let is_opus = sounds.next().is_some_and(|track| track.codec == "opus");
    let (their_sound, messages) = ffmpeg_sound(path, is_opus)?;
    warn(found, "ffmpeg", &messages);
    let ours = if is_mp4(path) {
        mp4::read(path)
    } else {
        webm::read(path)
    };
    match ours {
        Ok(ours) => found.extend(compare(&expected, &ours, false)),
        Err(error) => found.push(failure("our reader fails", &*error)),
    }
    let pictures = match our_pictures(path) {
        Ok(pictures) => pictures,
        Err(error) => {
            found.push(failure("our decoder fails", &*error));
            return Ok(None);
        }
    };
    if let Some(pictures) = &pictures {
        found.extend(compare_shown(&their_pictures, pictures));
    }
    let mut sound_len = 0;
    let mut sound = sound_data(&[]);
    match our_sound(path) {
        Ok(Some(ours)) => {
            sound_len = ours.len();
            sound = sound_data(&ours);
            found.extend(compare_sound(&their_sound, &ours));
        }
        Ok(None) => {}
        Err(error) => found.push(failure("our sound decoder fails", &*error)),
    }
    let texts = match texts(path) {
        Ok(texts) => texts,
        Err(error) => {
            found.push(failure("our reader fails for the texts", &*error));
            Vec::new()
        }
    };
    Ok(Some(Content {
        movie: expected,
        pictures,
        sound_len,
        sound,
        texts,
    }))
}

/// Both decoders of Opus do not give exactly the same samples.
fn compare_sound(expected: &[f32], actual: &[f32]) -> Vec<Difference> {
    let mut found = Vec::new();
    if expected.len() != actual.len() {
        let detail = format!("{} became {}", expected.len(), actual.len());
        found.push(difference("number of decoded samples", detail));
    }
    let power = |samples: &mut dyn Iterator<Item = f32>| samples.map(|sample| f64::from(sample).powi(2)).sum::<f64>();
    let signal = power(&mut expected.iter().copied());
    let noise = power(&mut expected.iter().zip(actual).map(|(a, b)| a - b));
    if noise > signal / 1000.0 + 1e-3 {
        let detail = format!("the power is {signal:.3}, and the one of the difference {noise:.3}");
        found.push(difference("decoded sound", detail));
    }
    found
}

/// Returns the largest error of the brightness that is usual for a picture, as a ratio in decibels, without some pixels.
fn quality(a: &Shown, b: &Shown, is_ignored: impl Fn(usize, usize) -> bool) -> f64 {
    let pixels = a.luma.iter().zip(&b.luma).enumerate();
    let width = a.size.0.max(1);
    let errors = pixels
        .filter(|(index, _)| !is_ignored(index % width, index / width))
        .map(|(_, (a, b))| f64::from(a.abs_diff(*b)).powi(2));
    let (count, sum) = errors.fold((0.0, 0.0), |(count, sum), error| (count + 1.0, sum + error));
    10.0 * (255.0 * 255.0 * f64::max(count, 1.0) / f64::max(sum, 0.01)).log10()
}

/// Whether a file has no time for the cut and for what is hidden.
fn is_short(movie: &Movie) -> bool {
    movie.duration_ns.is_some_and(|duration_ns| duration_ns < 2_500_000_000)
}

fn is_hidden(x: usize, y: usize) -> bool {
    let is_in = |value: usize, start: u32, len: u32| {
        // The encoder can also change a few pixels around.
        (start as usize..(start + len) as usize).contains(&value)
    };
    is_in(x, HIDDEN.x, HIDDEN.width) && is_in(y, HIDDEN.y, HIDDEN.height)
}

/// Compares the pictures of a file with those of a copy that was encoded again.
fn compare_quality(source: &[Shown], copy: &[Shown], is_redacted: bool) -> Vec<Difference> {
    let mut found = Vec::new();
    // Pictures that are entirely black, because they have another size, are not repeated.
    let is_repeated = |shown: &&Shown| {
        let is_same = |other: &&Shown| (other.time_ns - shown.time_ns).abs() <= 1_100_000;
        is_redacted && shown.size != source[0].size && !copy.iter().any(|other| is_same(&other))
    };
    let source: Vec<&Shown> = source.iter().filter(|shown| !is_repeated(shown)).collect();
    if source.len() != copy.len() {
        let detail = format!("{} became {}", source.len(), copy.len());
        return vec![difference("number of shown pictures", detail)];
    }
    for (index, (a, b)) in source.iter().zip(copy).enumerate() {
        if a.size != b.size {
            let detail = format!("number {index}: {:?} became {:?}", a.size, b.size);
            found.push(difference("size of a picture", detail));
            break;
        }
        if (a.time_ns - b.time_ns).abs() > 1_100_000 {
            let detail = format!("number {index}: {} became {}", a.time_ns, b.time_ns);
            found.push(difference("time of a picture", detail));
            break;
        }
        let time_ns = u64::try_from(a.time_ns).unwrap_or(0);
        let is_black = is_redacted
            && a.size != source[0].size
            && (HIDDEN.start_ns - 100_000_000..HIDDEN.end_ns).contains(&time_ns);
        let ratio = if is_black {
            f64::INFINITY
        } else {
            quality(a, b, |x, y| is_redacted && is_hidden(x, y))
        };
        if ratio < 22.0 {
            let detail = format!("number {index}: {ratio:.1} dB");
            found.push(difference("quality of a picture", detail));
            break;
        }
        // The pictures are already hidden a little before. Those of another size are black.
        let is_hidden_time = (HIDDEN.start_ns..HIDDEN.end_ns).contains(&time_ns);
        if is_redacted && is_hidden_time {
            let mut pixels = b.luma.iter().enumerate();
            let bright = pixels.find(|(index, luma)| is_hidden(index % b.size.0, index / b.size.0) && **luma > 40);
            if let Some((_, luma)) = bright {
                let detail = format!("number {index} has a pixel of {luma} in the area");
                found.push(difference("content that must be hidden", detail));
                break;
            }
        }
    }
    found
}

/// Finds the pictures of a part of a file. They have moved together.
fn compare_part(source: &[Shown], part: &[Shown], (start, end): (i64, i64)) -> Vec<Difference> {
    let wanted: Vec<&Shown> = source
        .iter()
        .filter(|shown| (start..end).contains(&shown.time_ns))
        .collect();
    let Some(last) = wanted.last() else { return Vec::new() };
    let Some(position) = part.iter().rposition(|shown| shown.data == last.data) else {
        return vec![difference("pictures of the part", "the last one is not there")];
    };
    let shift = part[position].time_ns - last.time_ns;
    let is_there = |shown: &&&Shown| {
        let is_same =
            |other: &Shown| other.data == shown.data && (other.time_ns - shown.time_ns - shift).abs() <= 1_100_000;
        part.iter().any(is_same)
    };
    let missing = wanted.iter().filter(|shown| !is_there(shown)).count();
    if missing > 0 {
        let detail = format!("{missing} of {} are not there at the right time", wanted.len());
        return vec![difference("pictures of the part", detail)];
    }
    Vec::new()
}

/// Compares the pictures of a file with those of several files, one after the other.
fn compare_sequence(source: &[Shown], copy: &[Shown], times: usize) -> Vec<Difference> {
    let expected = source.iter().cycle().take(source.len() * times).map(|shown| shown.data);
    if expected.eq(copy.iter().map(|shown| shown.data)) {
        return Vec::new();
    }
    let detail = format!("{} pictures, {times} times, became {}", source.len(), copy.len());
    vec![difference("pictures", detail)]
}

/// Removes what the converter says that it loses.
fn remove_lost(movie: &mut Movie, losses: &Losses) {
    let mut is_first = [true; 2];
    movie.tracks.retain(|track| match track.kind {
        Some(Kind::Video) => std::mem::take(&mut is_first[0]) || !losses.other_video,
        // MP4 has the first sound that is in Opus.
        Some(Kind::Audio) if losses.sound => track.codec == "opus" && std::mem::take(&mut is_first[1]),
        Some(Kind::Text) => !losses.text,
        _ => true,
    });
    if losses.chapters {
        movie.chapters.clear();
    }
    if losses.tags {
        // Those of the file are kept.
        movie.tracks.iter_mut().for_each(|track| track.tags.clear());
    }
    if losses.transparency {
        for track in &mut movie.tracks {
            track.tags.remove("ALPHA_MODE");
            for packet in &mut track.packets {
                packet.has_addition = false;
            }
        }
    }
}

fn has_additions(track: &Track) -> bool {
    track.packets.iter().any(|packet| packet.has_addition)
}

/// Compares what has no time. Parts and repaired files have all of it.
fn compare_header(movie: &Movie, copy: &Movie) -> Vec<Difference> {
    let codecs = |movie: &Movie| -> Vec<String> { movie.tracks.iter().map(|track| track.codec.clone()).collect() };
    let mut found = Vec::new();
    if codecs(movie) != codecs(copy) {
        let detail = format!("{:?} became {:?}", codecs(movie), codecs(copy));
        found.push(difference("tracks", detail));
    }
    if movie.attachments != copy.attachments {
        let detail = format!("{} became {}", movie.attachments.len(), copy.attachments.len());
        found.push(difference("attachments", detail));
    }
    found
}

/// Encryption adds one byte to some packets of Opus, which changes nothing in the sound. Makes them the same again.
fn without_padding(source: &Movie, mut copy: Movie) -> Movie {
    for (track, other) in source.tracks.iter().zip(&mut copy.tracks) {
        for (packet, other) in track.packets.iter().zip(&mut other.packets) {
            if track.codec == "opus" && other.data.size == packet.data.size + 1 {
                other.data = packet.data;
            }
        }
    }
    copy
}

/// Players use the size of the header before they have a picture.
fn check_size(content: &Content) -> Option<Difference> {
    let first = content.pictures.as_ref()?.first()?;
    let mut videos = content
        .movie
        .tracks
        .iter()
        .filter(|track| track.kind == Some(Kind::Video));
    let properties = &videos.next()?.properties;
    let value = |name: &str| properties.get(name).and_then(|value| value.parse().ok());
    let size = (value("width")?, value("height")?);
    (size != first.size).then(|| {
        let detail = format!("{size:?}, and the first picture has {:?}", first.size);
        difference("size in the header", detail)
    })
}

/// Test of a file and of its copies.
struct Test<'a> {
    source: &'a Path,
    folder: &'a Path,
    has_ffmpeg: bool,
    is_signed: bool,
    /// What FFmpeg says about the source.
    messages: Vec<String>,
    findings: Vec<(String, &'static str, Difference)>,
    count: usize,
}

impl Test<'_> {
    fn output(&self, step: &str, extension: &str) -> PathBuf {
        let source = self.source.file_stem().unwrap_or_default().to_string_lossy();
        let origin = self.source.extension().unwrap_or_default().to_string_lossy();
        self.folder.join(format!("{step}-{source}-{origin}.{extension}"))
    }

    fn add(&mut self, path: &Path, step: &'static str, found: Vec<Difference>) {
        let file = name(path);
        self.findings
            .extend(found.into_iter().map(|difference| (file.clone(), step, difference)));
    }

    /// Runs a writer, then checks the file, and calls `judge` to compare it with the source.
    fn step(
        &mut self,
        step: &'static str,
        output: &Path,
        write: impl FnOnce(&Path) -> Result<(), Failure>,
        judge: impl FnOnce(&Content) -> Vec<Difference>,
    ) -> Result<Option<Content>, Failure> {
        self.count += 1;
        if let Err(error) = write(output) {
            self.add(output, step, vec![failure("error", &*error)]);
            return Ok(None);
        }
        let mut found = Vec::new();
        let content = check(output, self.has_ffmpeg, &mut found)?;
        found.extend(content.as_ref().and_then(check_size));
        found.retain(|found| !self.messages.contains(&found.what));
        if step == "live" {
            // The next event, which tells the duration of the one before, is not there yet.
            found.retain(|found| found.what != "durations");
        }
        if step == "repair-middle" {
            // Nothing tells that the content of a frame is damaged, and each decoder does something else with it.
            let is_decoder = |what: &str| {
                what.starts_with("our decoder") || what.starts_with("ffmpeg says") || what.contains("decoded")
            };
            found.retain(|found| !is_decoder(&found.what));
        }
        if let Some(content) = &content {
            found.extend(seek::check(output, &content.movie, self.has_ffmpeg)?);
            if self.is_signed {
                found.extend(protect::check_signature(output, step, content.movie.duration_ns)?);
            }
            found.extend(judge(content));
        }
        self.add(output, step, found);
        Ok(content)
    }

    fn run(&mut self) -> Result<(), Failure> {
        let source = self.source.to_owned();
        self.count += 1;
        let mut found = Vec::new();
        let content = check(&source, self.has_ffmpeg, &mut found)?;
        let is_encrypted = protect::key_id_of(&source).is_ok_and(|id| id.is_some());
        self.is_signed = protect::is_signed(&source).unwrap_or(false);
        if let Some(content) = &content {
            found.extend(seek::check(&source, &content.movie, self.has_ffmpeg)?);
            if self.is_signed {
                found.extend(protect::check_signature(&source, "source", content.movie.duration_ns)?);
                let output = self.output("changed", "webm");
                found.extend(protect::check_changes(&source, &output, self.has_ffmpeg)?);
            }
            if is_encrypted {
                found.extend(protect::check_refusal(&source)?);
            }
        }
        let script = source
            .file_stem()
            .and_then(|stem| Script::find(&stem.to_string_lossy()));
        if let Some((script, content)) = script.zip(content.as_ref()) {
            found.extend(compare_script(&script, content));
        }
        // What FFmpeg says about its own files is not about ours, and it says the same about their copies.
        if script.is_none() {
            let (messages, others) = found.into_iter().partition(|found| found.what.starts_with("ff"));
            let messages: Vec<Difference> = messages;
            self.messages = messages.into_iter().map(|found| found.what).collect();
            found = others;
        }
        self.add(&source, "source", found);
        let Some(content) = content else { return Ok(()) };
        let empty = Vec::new();
        let pictures = content.pictures.as_ref().unwrap_or(&empty);
        let movie = &content.movie;
        let same = |copy: &Content| {
            let mut found = compare(movie, &copy.movie, true);
            found.extend(compare_texts(&content.texts, &copy.texts));
            found.extend(compare_sound_len(content.sound_len, copy.sound_len));
            if content.sound_len == copy.sound_len && content.sound != copy.sound {
                found.push(difference(
                    "samples of the copy",
                    format!("{} became {}", content.sound, copy.sound),
                ));
            }
            let copied = copy.pictures.as_ref().unwrap_or(&empty);
            found.extend(compare_sequence(pictures, copied, 1));
            found
        };
        let extension = source.extension().unwrap_or_default().to_string_lossy().into_owned();

        type Copy = fn(&Path, &Path) -> Result<(), Failure>;
        let copies: [(&str, Copy); 3] = if is_mp4(&source) {
            [("remux", mp4::remux), ("copy", mp4::copy), ("live", mp4::copy_live)]
        } else {
            [("remux", webm::remux), ("copy", webm::copy), ("live", webm::copy_live)]
        };
        let copies = if is_mp4(&source) && !mp4::is_recording(movie) {
            &copies[..1]
        } else {
            &copies[..]
        };
        for &(step, copy) in copies {
            let output = self.output(step, &extension);
            let write = |output: &Path| copy(&source, output);
            self.step(step, &output, write, |copy| {
                let mut found = same(copy);
                // A live stream does not know its duration, nor how long the last chapter and the last event are shown.
                let is_end = |what: &str| matches!(what, "duration of file lost" | "times of chapter" | "durations");
                found.retain(|found| (step != "live" || !is_end(&found.what)) && !is_expected(step, found));
                found
            })?;
        }
        if !is_mp4(&source) && !content.movie.tracks.iter().any(has_additions) {
            self.change_key(&source, &content, is_encrypted, same)?;
        }
        if is_encrypted {
            self.encode_encrypted(&source);
        } else if !pictures.is_empty() {
            self.encode(&source, &content, pictures)?;
        }
        if !is_mp4(&source) {
            self.edit(&source, movie, pictures, &extension)?;
        }
        Ok(())
    }

    /// Encrypts and decrypts a file, and gives it another key.
    fn change_key(
        &mut self,
        source: &Path,
        content: &Content,
        is_encrypted: bool,
        same: impl Fn(&Content) -> Vec<Difference>,
    ) -> Result<(), Failure> {
        let keys: &[(&str, Option<usize>)] = if is_encrypted {
            &[("decrypt", None), ("new-key", Some(1))]
        } else {
            &[("encrypt", Some(0))]
        };
        // Both are read in the same way, since FFmpeg cannot read the content of one of them.
        let mut ours = content.clone();
        ours.movie = webm::read(source)?;
        protect::remove_signatures(&mut ours.movie);
        for (step, key) in keys {
            let output = self.output(step, "webm");
            let write = |output: &Path| protect::change_key(source, output, *key);
            self.step(step, &output, write, |copy| {
                let mut copy = copy.clone();
                match webm::read(&output) {
                    Ok(movie) => copy.movie = movie,
                    Err(error) => return vec![failure("our reader fails", &*error)],
                }
                let mut found = compare(&ours.movie, &without_padding(&ours.movie, copy.movie.clone()), true);
                copy.movie = content.movie.clone();
                found.extend(same(&copy));
                found
            })?;
        }
        Ok(())
    }

    /// Checks that the functions that need the pictures refuse an encrypted file.
    fn encode_encrypted(&mut self, source: &Path) {
        let output = self.output("convert", "webm");
        let convert = Converter::open(source)
            .map_err(Failure::from)
            .and_then(|mut converter| {
                let settings = ConverterSettings::new(VideoCodec::Vp8);
                Ok(converter.run(&output, settings, |_| ControlFlow::Continue(()))?)
            });
        let redact = Redactor::open(source).map_err(Failure::from).and_then(|mut redactor| {
            redactor.add_area(&HIDDEN)?;
            redactor.run(&output, |_| ControlFlow::Continue(()))?;
            Ok(())
        });
        for (step, is_done) in [("convert", convert.is_ok()), ("redact", redact.is_ok())] {
            self.count += 1;
            if is_done {
                self.add(&output, step, vec![difference("encrypted pictures are used", "")]);
            }
        }
    }

    /// Runs the functions that encode the pictures again.
    fn encode(&mut self, source: &Path, content: &Content, pictures: &[Shown]) -> Result<(), Failure> {
        let movie = &content.movie;
        for (suffix, codec, container) in CONVERSIONS {
            let output = self.output("convert", suffix);
            let convert = |output: &Path| {
                let mut settings = ConverterSettings::new(codec);
                settings.container = Some(container);
                settings.key_frame_interval = 1000;
                settings.quality = 10;
                let mut converter = Converter::open(source)?;
                converter.run(output, settings, |_| ControlFlow::Continue(()))?;
                Ok(())
            };
            let losses = Converter::open(source).map(|converter| converter.losses(codec, container));
            let losses = losses.unwrap_or_default();
            let is_same_format = is_mp4(source) == (container == Container::Mp4);
            self.step("convert", &output, convert, |copy| {
                let mut movie = movie.clone();
                remove_lost(&mut movie, &losses);
                let mut found = compare_encoded(&movie, &copy.movie, is_same_format);
                let texts: &[Text] = if losses.text { &[] } else { &content.texts };
                found.extend(compare_texts(texts, &copy.texts));
                found.extend(compare_sound_len(content.sound_len, copy.sound_len));
                found.extend(compare_quality(
                    pictures,
                    copy.pictures.as_deref().unwrap_or(&[]),
                    false,
                ));
                found
            })?;
        }
        if is_short(movie) || pictures[0].time_ns >= i64::try_from(HIDDEN.start_ns)? {
            return Ok(());
        }
        // The redactor only leaves out the tracks of other programs, such as sound in AAC, when it is told to.
        let drops_tracks = is_mp4(source) && !mp4::is_recording(movie);
        let mut kept = movie.clone();
        let mut kept_texts: &[Text] = &content.texts;
        if drops_tracks {
            let losses = Converter::open(source)?.losses(VideoCodec::Vp9, Container::Mp4);
            remove_lost(&mut kept, &losses);
            kept.tracks.retain(|track| track.kind != Some(Kind::Data));
            if losses.text {
                kept_texts = &[];
            }
        }
        let open = || -> Result<Redactor, Failure> {
            let mut redactor = Redactor::open(source)?;
            if drops_tracks {
                redactor.drop_tracks();
            }
            Ok(redactor)
        };
        let extension = source.extension().unwrap_or_default().to_string_lossy().into_owned();
        let output = self.output("redact", &extension);
        let redact = |output: &Path| {
            let mut redactor = open()?;
            redactor.add_area(&HIDDEN)?;
            redactor.run(output, |_| ControlFlow::Continue(()))?;
            Ok(())
        };
        self.step("redact", &output, redact, |copy| {
            let mut movie = kept.clone();
            // The transparency is dropped when everything is opaque, as in the files of the test.
            let mut losses = Losses::default();
            losses.transparency = true;
            remove_lost(&mut movie, &losses);
            let mut found = compare_encoded(&movie, &copy.movie, true);
            // The pictures are compared below.
            found.retain(|found| found.codec != "video" || found.what != "number of packets");
            found.extend(compare_texts(kept_texts, &copy.texts));
            found.extend(compare_sound_len(content.sound_len, copy.sound_len));
            found.extend(compare_quality(pictures, copy.pictures.as_deref().unwrap_or(&[]), true));
            found
        })?;
        // Without the sound, the texts and the tags of a time.
        let output = self.output("redact-all", &extension);
        let redact = |output: &Path| {
            let mut redactor = open()?;
            redactor.remove_texts(SECOND..2 * SECOND)?;
            redactor.silence_sound(SECOND..2 * SECOND)?;
            redactor.remove_tags();
            redactor.run(output, |_| ControlFlow::Continue(()))?;
            Ok(())
        };
        self.step("redact-all", &output, redact, |copy| {
            let copied = copy.pictures.as_deref().unwrap_or(&[]);
            let mut found = compare_sequence(pictures, copied, 1);
            if copy.movie.tracks.len() != kept.tracks.len() {
                let detail = format!("{} became {}", kept.tracks.len(), copy.movie.tracks.len());
                found.push(difference("number of tracks", detail));
            }
            found
        })?;
        Ok(())
    }

    /// Runs the functions that only exist for WebM and Matroska.
    fn edit(&mut self, source: &Path, movie: &Movie, pictures: &[Shown], extension: &str) -> Result<(), Failure> {
        fn shown(copy: &Content) -> &[Shown] {
            copy.pictures.as_deref().unwrap_or(&[])
        }
        // Some files do not start at zero.
        let first = movie.tracks.iter().filter_map(|track| track.packets.first());
        let first_ns = first.map(|packet| packet.time_ns).max().unwrap_or(0);
        let mut start = u64::try_from(first_ns / 1_000_000_000).unwrap_or(0) * SECOND;
        let duration_ns = u64::try_from(movie.duration_ns.unwrap_or(0)).unwrap_or(0);
        let is_long = duration_ns > 600 * SECOND;
        if is_long {
            start = duration_ns / SECOND * SECOND - 100 * SECOND;
        }
        let times = (start + CUT.0, start + CUT.1);
        let part = (i64::try_from(times.0)?, i64::try_from(times.1)?);
        let output = self.output("cut", extension);
        let cut = |output: &Path| webm::cut(source, output, times.0, times.1);
        let judge = |copy: &Content| {
            let mut found = compare_cut(movie, &copy.movie, part.0, part.1);
            found.extend(compare_part(pictures, shown(copy), part));
            found
        };
        if !is_short(movie) {
            self.step("cut", &output, cut, judge)?;
        }
        let output = self.output("join", extension);
        let join = |output: &Path| webm::join(source, output);
        self.step("join", &output, join, |copy| {
            let mut found = compare_join(movie, &copy.movie);
            found.extend(compare_sequence(pictures, shown(copy), 2));
            found
        })?;

        // Each part has its own findings, and all of them together have the pictures of the source.
        let limits = SplitLimits {
            max_duration_ns: Some(if is_long { duration_ns / 4 } else { SECOND }),
            max_size: None,
        };
        let path = |number: usize| self.output(&format!("split{number}"), extension);
        match xmf_webm::split_file_with(source, limits, path, FileOptions::from_output(source)) {
            Err(error) => {
                let output = self.output("split", extension);
                self.add(&output, "split", vec![failure("error", &error)]);
            }
            Ok(parts) => {
                let mut all = Vec::new();
                let mut last = PathBuf::new();
                for number in 1..=parts.len() {
                    let output = self.output(&format!("split{number}"), extension);
                    if let Some(content) =
                        self.step("split", &output, |_| Ok(()), |part| compare_header(movie, &part.movie))?
                    {
                        all.extend(content.pictures.unwrap_or_default());
                    }
                    last = output;
                }
                self.add(&last, "split", compare_sequence(pictures, &all, 1));
            }
        }

        // What is there before the damage must stay.
        for (step, damage) in [("repair-end", 0), ("repair-middle", 1), ("repair-start", 2)] {
            let mut content = fs::read(source)?;
            let len = content.len();
            let first_len = movie.tracks.first().and_then(|track| track.packets.first());
            let is_first_cut = first_len.is_some_and(|packet| packet.data.size > len / 2);
            if damage != 1 && (is_short(movie) || is_first_cut) {
                continue; // Nothing would stay.
            }
            match damage {
                0 => content.truncate(len * 7 / 10),
                1 => content[len / 2..len / 2 + 300.min(len / 4)].fill(0),
                // The end has the index and the list of events.
                _ => content.truncate(len - len / 50),
            }
            let input = self.output(&format!("{step}-input"), extension);
            fs::write(&input, content)?;
            let repair = |output: &Path| {
                let options = FileOptions::from_output(output);
                xmf_webm::repair_file_with(&input, output, None, options, InvalidPictures::Unchecked)?;
                Ok(())
            };
            let output = self.output(step, extension);
            self.step(step, &output, repair, |copy| {
                let copied = shown(copy);
                let is_known = |shown: &&Shown| {
                    let is_same =
                        |other: &Shown| other.data == shown.data && (other.time_ns - shown.time_ns).abs() <= 1_100_000;
                    pictures.iter().any(is_same)
                };
                let known = copied.iter().filter(is_known).count();
                // The damage in the middle can be in the content of a frame, which nothing tells.
                if known < copied.len() && damage != 1 {
                    let detail = format!("only {known} of {} are in the source", copied.len());
                    return vec![difference("pictures", detail)];
                }
                if copied.len() < pictures.len() / 3 {
                    let detail = format!("{} of {} stay", copied.len(), pictures.len());
                    return vec![difference("number of shown pictures", detail)];
                }
                compare_header(movie, &copy.movie)
            })?;
        }
        Ok(())
    }
}

/// Runs all the writers for a file, without FFmpeg. The copies go to `folder`.
///
/// Each line of the result has the name of the new file, a step, and a difference with its codec.
///
/// # Errors
///
/// Fails when the folder cannot be used.
pub fn check_saved_writers(source: &Path, folder: &Path) -> Result<Vec<String>, Failure> {
    let mut test = Test {
        source,
        folder,
        has_ffmpeg: false,
        is_signed: false,
        messages: Vec::new(),
        findings: Vec::new(),
        count: 0,
    };
    test.run()?;
    let lines = test.findings.iter().map(|(file, step, difference)| {
        let line = format!("{file}\t{step}\t{}\t{}", difference.what, difference.codec);
        line.trim_end().to_owned()
    });
    Ok(lines.collect())
}

/// Files that FFmpeg makes, for what the recorder does not write.
const MADE: [&str; 38] = [
    "alpha-vp8.webm",
    "chapters.webm",
    "colors-709.webm",
    "file-tags.webm",
    "film.mkv",
    "film.mp4",
    "fonts.mkv",
    "gap.webm",
    "h264-opus.mp4",
    "chapters.mp4",
    "chapters-list.mp4",
    "chapters-track.mp4",
    "covers.mp4",
    "hdr.mkv",
    "hdr.mp4",
    "hdr.webm",
    "hdr-av1.mkv",
    "late-sound.webm",
    "late-video.webm",
    "starts-later.webm",
    "text-webvtt.webm",
    "track-tags.webm",
    "two-sounds.webm",
    "two-videos.webm",
    "variable-rate.webm",
    "video-h264-bframes.mkv",
    "vp8-vorbis.webm",
    "vp9-opus.webm",
    "video-hevc.mkv",
    "video-vp9-10bit.mkv",
    "video-vp9-10bit.mp4",
    "video-vp9-444-10bit.mkv",
    "video-vp9-12bit.mkv",
    "video-av1-10bit.mkv",
    "video-av1-10bit.mp4",
    "video-hevc-10bit.mkv",
    "video-h264-10bit.mkv",
    "wide-pixels.webm",
];

/// Makes the files that need FFmpeg or the writer of WebM. Those that are already there are not made again.
pub(crate) fn make_sources(folder: &Path) -> Result<(), Failure> {
    make_inputs(folder)?;
    for case in cases::all() {
        if MADE.contains(&case.name.as_str()) {
            make(folder, &case)?;
        }
    }
    for codec in ["vp8", "vp9", "av1"] {
        let input = folder.join(format!("{codec}-full.webm"));
        let output = folder.join(format!("{codec}-chapters.webm"));
        if input.exists() && !output.exists() {
            webm::copy_with_chapters(&input, &output)?;
        }
    }
    Ok(())
}

/// Runs all the writers for some files. The copies go to `folder`.
///
/// # Errors
///
/// Fails when FFmpeg cannot be started, or when the folder cannot be used.
pub(crate) fn run(sources: &[PathBuf], folder: &Path, jobs: usize) -> Result<Results, Failure> {
    fs::create_dir_all(folder)?;
    let next = AtomicUsize::new(0);
    let results = Mutex::new(Results::default());
    thread::scope(|scope| {
        for _ in 0..jobs {
            scope.spawn(|| {
                while let Some(source) = sources.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let mut test = Test {
                        source,
                        folder,
                        has_ffmpeg: true,
                        is_signed: false,
                        messages: Vec::new(),
                        findings: Vec::new(),
                        count: 0,
                    };
                    let result = test.run();
                    let mut results = results.lock().unwrap_or_else(PoisonError::into_inner);
                    if let Err(error) = result {
                        results.not_made.push((name(source), error.to_string()));
                    }
                    let mut files: Vec<&str> = test.findings.iter().map(|(file, ..)| file.as_str()).collect();
                    files.sort_unstable();
                    files.dedup();
                    results.file_count += test.count;
                    results.good_count += test.count.saturating_sub(files.len());
                    let findings = test.findings.into_iter().map(|(file, step, difference)| Finding {
                        file,
                        weight: 1,
                        step,
                        difference,
                    });
                    results.findings.extend(findings);
                }
            });
        }
    });
    Ok(results.into_inner()?)
}
