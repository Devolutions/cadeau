//! Tests of the functions that cut, join and split recordings.

#![allow(clippy::unwrap_used)] // A panic is how a test fails.

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::Cursor;
use std::path::Path;

use xmf_webm::{
    check_file, cut, cut_file, join, join_files, remux_file, remux_file_with, repair_file, shorten, shorten_file,
    split, split_file, Chapter, CodecId, Colour, Dimensions, Frame, JoinError, Mismatch, Muxer, Packet, ParseError,
    Part, Problem, ProblemKind, Reader, Recovery, RemuxError, RemuxOptions, SegmentHeader, SplitLimits, Tag, TagTarget,
    TextCue, TextKind, Track, TrackNumber, TrackSettings,
};

use crate::corrupted::Random;
use crate::ebml::{element, uint, AUDIO, CHANNELS, CODEC_PRIVATE};
use crate::encryption::{change_key, stored, TestCipher, KEY_ID, OTHER_ID};
use crate::files::{self, block, cluster, comparable_recordings, track, TempDir, DELTA, KEYFRAME};

const MS: u64 = 1_000_000;
const SECOND: u64 = 1_000 * MS;

/// Codec whose pictures can be in another order than their times.
const H264: &[u8] = b"V_MPEG4/ISO/AVC";

/// Makes a copy of a file.
type Edit<'a> = &'a dyn Fn(&Path) -> Result<(), RemuxError>;

/// Time between two pictures. There is a keyframe each second.
const PICTURE: u64 = 100 * MS;
/// Duration of a packet of Opus.
const PACKET: u64 = 20 * MS;
/// Usual delay of the encoder.
const DELAY: u64 = 6_500_000;

/// What to put in a test file.
#[derive(Debug, Clone)]
struct Source {
    duration: u64,
    /// Where the sound starts and ends, if there is any.
    sound: Option<(u64, u64)>,
    channels: u8,
    video: Track,
    text_name: Option<&'static str>,
    /// Start, duration and text.
    texts: Vec<(u64, Option<u64>, &'static str)>,
    chapters: Vec<Chapter>,
    tags: Vec<Tag>,
    is_sorted: bool,
}

impl Source {
    fn new(duration: u64) -> Self {
        Self {
            duration,
            sound: Some((0, duration)),
            channels: 1,
            video: Track::video(CodecId::Vp8, Dimensions::new(64, 48)),
            text_name: None,
            texts: Vec::new(),
            chapters: Vec::new(),
            tags: Vec::new(),
            is_sorted: true,
        }
    }

    /// Uses a codec whose frames are not known: those of these files would not be valid after decryption.
    fn with_unknown_codec(mut self) -> Self {
        self.video = Track::video(CodecId::Other("V_TEST".into()), Dimensions::new(64, 48));
        self
    }

    fn silent(mut self) -> Self {
        self.sound = None;
        self
    }

    fn header(&self) -> SegmentHeader {
        let mut header = SegmentHeader::new("test");
        header.has_sorted_blocks = self.is_sorted;
        header.date_utc_ns = Some(1_000);
        header.add_track(self.video.clone()).unwrap();
        if self.sound.is_some() {
            header.add_track(opus(self.channels)).unwrap();
        }
        if let Some(name) = self.text_name {
            let mut track = Track::text(TextKind::Metadata);
            track.name = Some(name.into());
            header.add_track(track).unwrap();
        }
        header.chapters.clone_from(&self.chapters);
        header.tags.clone_from(&self.tags);
        header
    }

    /// The data of a frame is its number.
    fn encode(&self) -> Vec<u8> {
        let header = self.header();
        let number = |index| header.track_number(index).unwrap();
        let mut frames = Vec::new();
        for index in 0..self.duration / PICTURE {
            frames.push((index * PICTURE, number(0), None, index.to_string().into_bytes()));
        }
        if let Some((start, end)) = self.sound {
            for index in start / PACKET..end / PACKET {
                frames.push((index * PACKET, number(1), None, sound(index)));
            }
        }
        for (start, duration, text) in &self.texts {
            let track = number(header.tracks.len() - 1);
            frames.push((*start, track, *duration, text.as_bytes().to_vec()));
        }
        frames.sort_by_key(|(time, ..)| *time);

        let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header.clone()).unwrap();
        for (timestamp_ns, track, duration_ns, data) in frames {
            if header.track(track).unwrap().is_text() {
                let cue = TextCue::new(std::str::from_utf8(&data).unwrap());
                muxer.write_text(track, timestamp_ns, duration_ns, &cue).unwrap();
                continue;
            }
            let is_video = header.track(track).unwrap().is_video();
            muxer
                .write_frame(Frame {
                    track,
                    timestamp_ns,
                    is_keyframe: !is_video || timestamp_ns % SECOND == 0,
                    discard_padding_ns: None,
                    data: &data,
                })
                .unwrap();
        }
        muxer.set_end(self.duration);
        muxer.finalize().unwrap().into_inner()
    }
}

fn open(bytes: Vec<u8>) -> Reader<Cursor<Vec<u8>>> {
    Reader::new(Cursor::new(bytes)).unwrap()
}

fn opus(channels: u8) -> Track {
    let mut track = Track::audio(CodecId::Opus, 48_000.0, channels.into());
    track.codec_delay_ns = DELAY;
    track.seek_pre_roll_ns = 80 * MS;
    let head = [b"OpusHead\x01", &[channels, 0x38, 1, 0x80, 0xBB, 0, 0, 0, 0, 0][..]].concat();
    track.codec_private = Some(head);
    track
}

/// Packet of 20 ms with a number.
fn sound(index: u64) -> Vec<u8> {
    [&[31 << 3], index.to_string().as_bytes()].concat()
}

/// Frame of a result.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Read {
    track: u8,
    /// Without the delay, in microseconds.
    time_us: i64,
    duration: Option<u64>,
    is_keyframe: bool,
    padding_us: i64,
    data: Vec<u8>,
}

impl Read {
    fn number(&self) -> Option<u64> {
        let start = usize::from(self.data.first() == Some(&(31 << 3)));
        std::str::from_utf8(&self.data[start..]).ok()?.parse().ok()
    }
}

fn us(time_ns: u64) -> i64 {
    i64::try_from(time_ns / 1_000).unwrap()
}

fn read(file: &[u8]) -> (SegmentHeader, u64, Vec<Read>) {
    let mut reader = Reader::new(Cursor::new(file)).unwrap();
    let header = reader.header().clone();
    let mut frames = Vec::new();
    let mut last_ns = 0;
    while let Some(packet) = reader.next_frame().unwrap() {
        let frame = packet.frame;
        assert!(frame.timestamp_ns >= last_ns, "the blocks are not sorted");
        last_ns = frame.timestamp_ns;
        let delay_ns = header.track(frame.track).unwrap().codec_delay_ns;
        frames.push(Read {
            track: frame.track.get(),
            time_us: us(frame.timestamp_ns) - us(delay_ns),
            duration: packet.duration_ns,
            is_keyframe: frame.is_keyframe,
            padding_us: frame.discard_padding_ns.unwrap_or(0) / 1_000,
            data: frame.data.to_vec(),
        });
    }
    let duration = reader.duration_ns().unwrap();
    // The cues lead to every keyframe.
    let main = header.track_number(0).unwrap();
    if header.tracks[0].is_video() {
        for frame in frames
            .iter()
            .filter(|frame| frame.track == main.get() && frame.is_keyframe)
        {
            let time_ns = u64::try_from(frame.time_us).unwrap() * 1_000;
            assert_eq!(reader.seek(time_ns).unwrap(), Some(time_ns));
        }
    }
    (header, duration, frames)
}

fn of_track(frames: &[Read], track: u8) -> Vec<&Read> {
    frames.iter().filter(|frame| frame.track == track).collect()
}

/// Checks that the sound has no gap, and returns when it ends, in microseconds.
fn check_sound(header: &SegmentHeader, frames: &[Read], track: u8) -> i64 {
    let settings = &header.tracks[usize::from(track) - 1];
    let head = settings.codec_private.as_ref().unwrap();
    let pre_skip = u64::from(u16::from_le_bytes([head[10], head[11]]));
    assert_eq!(
        pre_skip * 1_000_000 / 48,
        settings.codec_delay_ns,
        "two different delays"
    );

    let packets = of_track(frames, track);
    // Players can use the timestamps, or count the samples.
    let mut end = packets[0].time_us;
    for packet in packets {
        assert!(
            (packet.time_us - end).abs() <= 6_000,
            "gap of {} us",
            packet.time_us - end
        );
        assert!((0..20_000).contains(&packet.padding_us));
        let count = if packet.data[0] & 3 == 3 { packet.data[1] } else { 1 };
        end += i64::from(count) * 20_000 - packet.padding_us;
    }
    end
}

fn cut_bytes(file: &[u8], start_ns: u64, end_ns: Option<u64>) -> (Vec<u8>, Part) {
    let mut reader = Reader::new(Cursor::new(file)).unwrap();
    let (output, part) = cut(&mut reader, start_ns, end_ns, Cursor::new(Vec::new())).unwrap();
    (output.into_inner(), part)
}

fn join_bytes(files: &[Vec<u8>]) -> Result<(Vec<u8>, Vec<u64>), JoinError> {
    let mut readers: Vec<_> = files.iter().cloned().map(open).collect();
    join(&mut readers, Cursor::new(Vec::new())).map(|(output, starts)| (output.into_inner(), starts))
}

#[test]
fn a_cut_has_the_frames_between_the_times() {
    let mut random = Random(3);
    for is_sorted in [false, true] {
        let mut source = Source::new(20 * SECOND);
        source.is_sorted = is_sorted;
        let file = source.encode();
        for _ in 0..60 {
            let start_ms = random.next() % 19_000;
            let end_ms = start_ms + 1 + random.next() % 5_000;
            let (output, part) = cut_bytes(&file, start_ms * MS, Some(end_ms * MS));
            let real_start = start_ms / 1_000 * SECOND;
            let end = (end_ms * MS).min(source.duration);
            assert_eq!(
                (part.start_ns, part.end_ns),
                (real_start, end),
                "{start_ms} to {end_ms}"
            );

            let (header, duration, frames) = read(&output);
            assert_eq!(duration, end - real_start);
            let pictures: Vec<_> = of_track(&frames, 1);
            let numbers: Vec<_> = pictures.iter().map(|frame| frame.number().unwrap()).collect();
            let expected: Vec<_> = (real_start / PICTURE..end.div_ceil(PICTURE)).collect();
            assert_eq!(numbers, expected);
            assert!(pictures[0].is_keyframe && pictures[0].time_us == 0);

            let sounds: Vec<_> = of_track(&frames, 2);
            for frame in &sounds {
                let original = us(frame.number().unwrap() * PACKET) - us(DELAY);
                assert_eq!(frame.time_us, original - us(real_start));
            }
            // The decoder has at least 80 ms to be right.
            if real_start > 0 {
                assert!(
                    (-100_000..=-80_000).contains(&sounds[0].time_us),
                    "{}",
                    sounds[0].time_us
                );
            } else {
                assert_eq!(sounds[0].time_us, -us(DELAY));
            }
            // The sound of the recording ends a little before the picture, by the delay.
            let sound_end = us(end).min(us(source.duration - DELAY)) - us(real_start);
            assert_eq!(check_sound(&header, &frames, 2), sound_end);
        }
    }
}

#[test]
fn a_cut_can_be_cut_again() {
    let file = Source::new(20 * SECOND).encode();
    let (first, _) = cut_bytes(&file, 5 * SECOND, Some(15 * SECOND));
    let (second, part) = cut_bytes(&first, 3_500 * MS, Some(4_250 * MS));
    assert_eq!((part.start_ns, part.end_ns), (3 * SECOND, 4_250 * MS));
    let (direct, _) = cut_bytes(&file, 8 * SECOND, Some(9_250 * MS));
    assert_eq!(read(&second).2, read(&direct).2);
}

#[test]
fn a_cut_from_the_start_keeps_everything_there() {
    // The sound comes first, and the first keyframe only later.
    let mut header = SegmentHeader::new("test");
    let video = header
        .add_track(Track::video(CodecId::Vp8, Dimensions::new(2, 2)))
        .unwrap();
    let audio = header.add_track(opus(1)).unwrap();
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
    for index in 0..100 {
        let mut write = |track: TrackNumber, is_keyframe, data: &[u8]| {
            let frame = Frame {
                track,
                timestamp_ns: index * PACKET,
                is_keyframe,
                discard_padding_ns: None,
                data,
            };
            muxer.write_frame(frame).unwrap();
        };
        write(audio, true, &sound(index));
        if index >= 30 {
            write(video, index == 30, b"picture");
        }
    }
    let file = muxer.finalize().unwrap().into_inner();
    for start_ns in [0, 599 * MS] {
        let (output, part) = cut_bytes(&file, start_ns, Some(SECOND));
        assert_eq!(part.start_ns, 0);
        let (_, _, frames) = read(&output);
        assert_eq!(of_track(&frames, 1)[0].time_us, 600_000);
        assert_eq!(of_track(&frames, 2)[0].time_us, -us(DELAY));
    }
    let (output, part) = cut_bytes(&file, 600 * MS, None);
    assert_eq!((part.start_ns, part.end_ns), (600 * MS, 2_000 * MS - DELAY));
    assert_eq!(of_track(&read(&output).2, 1)[0].time_us, 0);
}

#[test]
fn a_cut_works_without_video_or_with_other_audio() {
    let mut header = SegmentHeader::new("test");
    let mut track = opus(1);
    let make = |header: &SegmentHeader| {
        let track = header.track_number(0).unwrap();
        let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header.clone()).unwrap();
        for index in 0..500 {
            muxer
                .write_frame(Frame {
                    track,
                    timestamp_ns: index * PACKET,
                    is_keyframe: true,
                    discard_padding_ns: None,
                    data: &sound(index),
                })
                .unwrap();
        }
        muxer.finalize().unwrap().into_inner()
    };
    header.add_track(track.clone()).unwrap();
    let (output, part) = cut_bytes(&make(&header), 4_015 * MS, Some(6 * SECOND));
    assert_eq!((part.start_ns, part.end_ns), (4 * SECOND, 6 * SECOND));
    let (header, duration, frames) = read(&output);
    assert_eq!((duration, check_sound(&header, &frames, 1)), (2 * SECOND, 2_000_000));

    // Without what Opus tells, only whole packets can be cut.
    track.codec_id = CodecId::Vorbis;
    track.codec_delay_ns = 0;
    let mut header = SegmentHeader::new("test");
    header.add_track(track).unwrap();
    let (output, part) = cut_bytes(&make(&header), 4_015 * MS, Some(6_001 * MS));
    assert_eq!((part.start_ns, part.end_ns), (4 * SECOND, 6_001 * MS));
    let frames = read(&output).2;
    let ends = [frames[0].clone(), frames[frames.len() - 1].clone()].map(|frame| (frame.time_us, frame.number()));
    assert_eq!(ends, [(0, Some(200)), (2_000_000, Some(300))]);
    assert!(frames.iter().all(|frame| frame.padding_us == 0));
}

#[test]
fn a_cut_moves_text_chapters_tags_and_the_date() {
    let chapter = |uid, start_ns, end_ns, title| {
        let mut chapter = Chapter::new(start_ns, title);
        (chapter.uid, chapter.end_ns) = (Some(uid), end_ns);
        chapter
    };
    let mut source = Source::new(100 * SECOND);
    source.text_name = Some("events");
    source.texts = vec![
        (0, None, "unknown"),
        (0, Some(100 * SECOND), "always"),
        (SECOND, Some(SECOND), "before"),
        (59_900 * MS, Some(600 * MS), "start"),
        (60_100 * MS, Some(100 * MS), "inside"),
        (60_200 * MS, None, "inside, unknown"),
        (69_900 * MS, Some(600 * MS), "end"),
        (70_000 * MS, Some(600 * MS), "after"),
    ];
    source.chapters = vec![
        chapter(1, 0, None, "before"),
        chapter(2, 50 * SECOND, None, "start"),
        chapter(3, 55 * SECOND, Some(58 * SECOND), "ended"),
        chapter(4, 65 * SECOND, Some(80 * SECOND), "end"),
        chapter(5, 70 * SECOND, None, "after"),
    ];
    let about = |target: Option<TagTarget>, name: &str| {
        let mut tag = Tag::new(name, "value");
        tag.targets = target.into_iter().collect();
        tag
    };
    let video = source.header().track_number(0).unwrap();
    source.tags = vec![
        about(None, "TITLE"),
        about(Some(TagTarget::Track(video)), "DURATION"),
        about(Some(TagTarget::Track(video)), "ENCODER"),
        about(Some(TagTarget::Chapter(1)), "ARTIST"),
        about(Some(TagTarget::Chapter(4)), "ACTOR"),
    ];
    let (output, _) = cut_bytes(&source.encode(), 60_300 * MS, Some(70 * SECOND));
    let (header, _, frames) = read(&output);

    let texts: Vec<_> = of_track(&frames, 3)
        .iter()
        .map(|frame| {
            let text = String::from_utf8(frame.data.clone()).unwrap();
            (
                frame.time_us / 1_000,
                frame.duration.map(|duration| duration / MS),
                text.trim().to_owned(),
            )
        })
        .collect();
    let expected = [
        (0, Some(10_000), "always"),
        (0, Some(500), "start"),
        (100, Some(100), "inside"),
        (200, None, "inside, unknown"),
        (9_900, Some(100), "end"),
    ];
    assert_eq!(
        texts,
        expected.map(|(time, duration, text)| (time, duration, text.to_owned()))
    );

    let chapters: Vec<_> = header
        .chapters
        .iter()
        .map(|chapter| (chapter.uid.unwrap(), chapter.start_ns, chapter.end_ns))
        .collect();
    // The third one ended the second one.
    assert_eq!(chapters, [(4, 5 * SECOND, Some(10 * SECOND))]);
    let names: Vec<_> = header
        .tags
        .iter()
        .map(|tag| tag.simple_tags[0].name.as_slice())
        .collect();
    assert_eq!(names, [&b"TITLE"[..], b"ENCODER", b"ACTOR"]);
    assert_eq!(header.date_utc_ns, Some(1_000 + 60_000_000_000));

    let (output, _) = cut_bytes(&source.encode(), 52 * SECOND, Some(54 * SECOND));
    let chapters = read(&output).0.chapters;
    assert_eq!((chapters.len(), chapters[0].uid, chapters[0].start_ns), (1, Some(2), 0));
}

/// A recording whose picture does not change between two times. The number of its pictures is their index.
fn still_file(start: u64, end: u64) -> Vec<u8> {
    let source = Source {
        texts: vec![
            (4 * SECOND, Some(40 * SECOND), "long"),
            (20 * SECOND, Some(SECOND), "early"),
        ],
        text_name: Some("events"),
        chapters: vec![Chapter::new(3 * SECOND, "active"), Chapter::new(20 * SECOND, "still")],
        ..Source::new(60 * SECOND)
    };
    let header = source.header();
    let mut reader = open(source.encode());
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header.clone()).unwrap();
    while let Some(packet) = reader.next_frame().unwrap() {
        let frame = packet.frame;
        let is_video = header.track(frame.track).unwrap().is_video();
        if !is_video || !(start..end).contains(&frame.timestamp_ns) {
            muxer.write_packet(packet).unwrap();
        }
    }
    muxer.set_end(60 * SECOND);
    muxer.finalize().unwrap().into_inner()
}

#[test]
fn a_cut_in_a_long_still_part_starts_where_it_was_asked() {
    // There is a key frame each second. The next picture after the still part is not one.
    let last = 5 * SECOND + 4 * PICTURE;
    let next = 50 * SECOND + 3 * PICTURE;
    let mut reader = open(still_file(last, next));
    let (start, end) = (30 * SECOND, 52 * SECOND);
    let (file, part) = cut(&mut reader, start, Some(end), Cursor::new(Vec::new())).unwrap();
    // The key frame and the 3 pictures after it are at 10 ms from each other.
    let real_start = start - 40 * MS;
    assert_eq!((part.start_ns, part.end_ns), (real_start, end));

    let (header, duration, frames) = read(file.get_ref());
    assert_eq!(duration, end - real_start);
    let first = 5 * SECOND / PICTURE;
    let pictures = of_track(&frames, 1);
    let expected = (first..first + 4)
        .map(|number| (us((number - first) * 10 * MS), Some(number)))
        .chain((next / PICTURE..end / PICTURE).map(|number| (us(number * PICTURE - real_start), Some(number))));
    assert!(pictures
        .iter()
        .map(|frame| (frame.time_us, frame.number()))
        .eq(expected));
    assert!(pictures[0].is_keyframe);

    // The sound is the one of the time that was asked.
    let sounds = of_track(&frames, 2);
    let is_right = |frame: &&&Read| {
        let time = i64::try_from(frame.number().unwrap() * PACKET / 1_000).unwrap();
        time - us(DELAY) == frame.time_us + us(real_start) || frame.time_us < 0
    };
    assert_eq!(sounds.iter().filter(is_right).count(), sounds.len());
    assert!(sounds[0].time_us <= 0);

    // So are the text that is still shown, and the chapters.
    let texts = of_track(&frames, 3);
    assert_eq!(texts.len(), 1);
    assert_eq!(
        (texts[0].time_us, texts[0].duration),
        (0, Some(44 * SECOND - real_start))
    );
    assert_eq!(header.chapters.len(), 1);

    // Pictures shortly before the start keep their times.
    let short = cut(&mut reader, last + 9 * SECOND, Some(end), Cursor::new(Vec::new()))
        .unwrap()
        .1;
    assert_eq!(short.start_ns, 5 * SECOND);
    let in_time = cut(&mut reader, 5 * SECOND, Some(end), Cursor::new(Vec::new()))
        .unwrap()
        .1;
    assert_eq!(in_time.start_ns, 5 * SECOND);
}

#[test]
fn nothing_can_be_between_the_times() {
    let file = Source::new(5 * SECOND).encode();
    for (start, end) in [(SECOND, Some(SECOND)), (2 * SECOND, Some(SECOND)), (6 * SECOND, None)] {
        let result = cut(&mut open(file.clone()), start, end, Cursor::new(Vec::new()));
        assert!(matches!(result, Err(RemuxError::NothingToCopy)), "{start}");
    }
    let result = join::<Cursor<Vec<u8>>, _>(&mut [], Cursor::new(Vec::new()));
    assert!(matches!(
        result,
        Err(JoinError {
            input: None,
            error: RemuxError::NothingToCopy,
            ..
        })
    ));
}

#[test]
fn joined_recordings_follow_each_other() {
    let first = Source::new(3 * SECOND);
    let mut second = Source::new(2 * SECOND);
    second.channels = 2;
    let files = [first.encode(), second.encode(), first.encode()];
    let (output, starts) = join_bytes(&files).unwrap();
    // The picture lasts for longer than the sound.
    assert_eq!(starts, [0, 3 * SECOND, 5 * SECOND]);
    let (header, duration, frames) = read(&output);
    assert_eq!((duration, header.tracks.len()), (8 * SECOND, 2));
    assert_eq!(header.tracks[1].codec_private.as_ref().unwrap()[9], 2);
    let pictures = of_track(&frames, 1);
    assert_eq!(pictures.len(), 80);
    for (index, frame) in pictures.iter().enumerate() {
        assert_eq!(frame.time_us, us(PICTURE) * i64::try_from(index).unwrap());
        assert_eq!(frame.is_keyframe, index % 10 == 0);
    }
    assert_eq!(check_sound(&header, &frames, 2), us(8 * SECOND - DELAY));
    let sounds = of_track(&frames, 2);
    let is_first = |frame: &&&Read| frame.number() == Some(0);
    let times: Vec<_> = sounds
        .iter()
        .filter(is_first)
        .map(|frame| frame.time_us + us(DELAY))
        .collect();
    assert_eq!(times, [0, 3_000_000, 5_000_000]);
}

/// Moves everything later, as in a part of a live stream.
fn start_later(file: &[u8], delay: u64) -> Vec<u8> {
    let mut reader = open(file.to_vec());
    let mut header = reader.header().clone();
    for chapter in &mut header.chapters {
        chapter.start_ns += delay;
    }
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
    while let Some(mut packet) = reader.next_frame().unwrap() {
        packet.frame.timestamp_ns += delay;
        muxer.write_packet(packet).unwrap();
    }
    muxer.set_end(reader.duration_ns().unwrap() + delay);
    muxer.finalize().unwrap().into_inner()
}

#[test]
fn the_empty_start_of_the_next_recordings_is_left_out() {
    let first = Source::new(3 * SECOND).encode();
    let mut second = Source::new(2 * SECOND);
    second.text_name = Some("events");
    second.texts = vec![(500 * MS, Some(SECOND), "text")];
    second.chapters = vec![Chapter::new(SECOND, "one")];
    let second = second.encode();
    let (expected, starts) = join_bytes(&[first.clone(), second.clone(), second.clone()]).unwrap();
    let content = |file: &[u8]| {
        let (header, duration, frames) = read(file);
        let chapters: Vec<_> = header
            .chapters
            .iter()
            .map(|chapter| (chapter.start_ns, chapter.end_ns))
            .collect();
        let frames: Vec<_> = frames
            .into_iter()
            .map(|frame| {
                (
                    frame.track,
                    frame.time_us,
                    frame.is_keyframe,
                    frame.duration,
                    frame.data,
                )
            })
            .collect();
        (duration, chapters, frames)
    };
    for delay in [1_001 * MS, 10 * SECOND, 100_000 * SECOND] {
        let late = start_later(&second, delay);
        let (output, late_starts) = join_bytes(&[first.clone(), late.clone(), late]).unwrap();
        assert_eq!(late_starts, starts);
        // The IDs of the chapters are random.
        assert!(content(&output) == content(&expected), "{delay}");
    }
    // A short one stays, and so does the one of the first recording.
    let late = start_later(&second, 500 * MS);
    let (output, late_starts) = join_bytes(&[first.clone(), late]).unwrap();
    assert_eq!(late_starts, starts[..2]);
    assert_eq!(read(&output).1, 5_500 * MS);
    let (output, late_starts) = join_bytes(&[start_later(&first, 10 * SECOND), second]).unwrap();
    assert_eq!(late_starts, [0, 13 * SECOND]);
    assert_eq!(read(&output).1, 15 * SECOND);
}

#[test]
fn silence_replaces_missing_sound() {
    let mut late = Source::new(4 * SECOND);
    late.sound = Some((1_500 * MS, 2_500 * MS));
    let normal = Source::new(2 * SECOND);
    let silent = Source::new(3 * SECOND).silent();
    let files = [&silent, &normal, &late, &silent, &silent, &normal].map(Source::encode);
    let (output, starts) = join_bytes(&files).unwrap();
    assert_eq!(starts, [0, 3, 5, 9, 12, 15].map(|second| second * SECOND));
    let (header, _, frames) = read(&output);
    assert_eq!(of_track(&frames, 2)[0].time_us, -us(DELAY));
    assert_eq!(check_sound(&header, &frames, 2), us(17 * SECOND - DELAY));
    for frame in of_track(&frames, 2).iter().filter(|frame| frame.number() == Some(80)) {
        // Only the late sound and the normal ones have this packet.
        let time = frame.time_us + us(DELAY);
        assert!([4_600_000, 6_600_000, 16_600_000].contains(&time), "{time}");
    }
}

#[test]
fn parts_can_be_joined_again() {
    let mut source = Source::new(20 * SECOND);
    source.text_name = Some("events");
    source.texts = vec![
        (2_500 * MS, Some(14 * SECOND), "long"),
        (12 * SECOND, Some(SECOND), "short"),
    ];
    source.chapters = vec![Chapter::new(0, "one"), Chapter::new(12 * SECOND, "two")];
    source.tags = vec![Tag::new("TITLE", "value")];
    let file = source.encode();
    let original = read(&file);

    for limit_ms in [1, 1_000, 3_000, 4_500, 19_900, 20_000] {
        let limits = SplitLimits {
            max_duration_ns: Some(limit_ms * MS),
            max_size: None,
        };
        let mut files = Vec::new();
        let result = split(&mut open(file.clone()), limits, |number| {
            assert_eq!(number, files.len() + 1);
            files.push(number);
            Ok(Cursor::new(Vec::new()))
        });
        let parts = result.unwrap();
        let length = (limit_ms * MS / SECOND).max(1) * SECOND;
        let expected: Vec<_> = (0..(20 * SECOND).div_ceil(length))
            .map(|index| index * length)
            .map(|start| (start, (start + length).min(20 * SECOND)))
            .collect();
        let parts: Vec<_> = parts.iter().map(|part| (part.start_ns, part.end_ns)).collect();
        assert_eq!(parts, expected);

        let files: Vec<_> = parts
            .iter()
            .map(|(start, end)| cut_bytes(&file, *start, Some(*end)).0)
            .collect();
        let (output, starts) = join_bytes(&files).unwrap();
        let (header, _, frames) = read(&output);
        let data = |frames: &[Read]| {
            of_track(frames, 1)
                .iter()
                .map(|frame| frame.data.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(data(&frames), data(&original.2));
        check_sound(&header, &frames, 2);
        // Each time adds at most the packet that is in both parts.
        for (index, start) in starts.iter().enumerate() {
            assert!(
                (parts[index].0..=parts[index].0 + index as u64 * PACKET).contains(start),
                "{start}"
            );
        }
        assert_eq!(header.tags, original.0.tags);
        assert_eq!(header.chapters.last().unwrap().titles, original.0.chapters[1].titles);
        let long: u64 = of_track(&frames, 3)
            .iter()
            .filter(|frame| frame.data.ends_with(b"long"))
            .map(|frame| frame.duration.unwrap())
            .sum();
        assert_eq!(long, 14 * SECOND);
    }
}

/// Start of a keyframe of VP8.
fn vp8_keyframe(width: u8, height: u8) -> Vec<u8> {
    vec![0x10, 0, 0, 0x9D, 0x01, 0x2A, width, 0, height, 0, 1, 2, 3]
}

/// Keyframes each second, from `start`, with their sizes, and sound from the start.
fn sized_file(video: Track, start: u64, sizes: &[(u8, u8)]) -> Vec<u8> {
    let mut header = SegmentHeader::new("test");
    let video = header.add_track(video).unwrap();
    let audio = header.add_track(opus(1)).unwrap();
    let pictures = (0..).zip(sizes).map(|(index, (width, height))| {
        let data = vp8_keyframe(*width, *height);
        (start + index * SECOND, video, data)
    });
    let end = start + sizes.len() as u64 * SECOND;
    let sounds = (0..end / PACKET).map(|index| (index * PACKET, audio, sound(index)));
    let mut frames: Vec<_> = pictures.chain(sounds).collect();
    frames.sort_by_key(|(time, ..)| *time);
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
    for (timestamp_ns, track, data) in frames {
        let frame = Frame {
            track,
            timestamp_ns,
            is_keyframe: true,
            discard_padding_ns: None,
            data: &data,
        };
        muxer.write_frame(frame).unwrap();
    }
    muxer.finalize().unwrap().into_inner()
}

fn size_of(file: &[u8]) -> Dimensions {
    match &read(file).0.tracks[0].settings {
        TrackSettings::Video(settings) => settings.size,
        _ => panic!("this is a video"),
    }
}

#[test]
fn a_part_has_the_size_of_its_first_picture() {
    let (wide, high) = (Dimensions::new(64, 48), Dimensions::new(48, 64));
    let sizes = [(64, 48), (64, 48), (48, 64), (48, 64)];
    let video = Track::video(CodecId::Vp8, wide);
    let file = sized_file(video.clone(), 0, &sizes);
    for (second, size) in [(0, wide), (1, wide), (2, high), (3, high)] {
        let part = cut_bytes(&file, second * SECOND, None).0;
        assert_eq!(size_of(&part), size, "from {second} s");
    }
    let parts = [
        cut_bytes(&file, 0, Some(2 * SECOND)).0,
        cut_bytes(&file, 2 * SECOND, None).0,
    ];
    assert_eq!(size_of(&join_bytes(&parts).unwrap().0), wide);

    // A header that was different from the start stays, and so does one with another shape.
    let other = Dimensions::new(100, 100);
    let file = sized_file(Track::video(CodecId::Vp8, other), 0, &sizes);
    assert_eq!(size_of(&cut_bytes(&file, 3 * SECOND, None).0), other);
    let mut shown = video;
    if let TrackSettings::Video(settings) = &mut shown.settings {
        settings.display_size = Some(Dimensions::new(128, 48));
    }
    let file = sized_file(shown, 0, &sizes);
    assert_eq!(size_of(&cut_bytes(&file, 3 * SECOND, None).0), wide);
}

#[test]
fn the_sound_before_the_first_picture_is_in_the_first_part() {
    for start in [MS, 480 * MS, 2_500 * MS] {
        let file = sized_file(
            Track::video(CodecId::Vp8, Dimensions::new(64, 48)),
            start,
            &[(64, 48); 4],
        );
        let limits = SplitLimits {
            max_duration_ns: Some(SECOND),
            max_size: None,
        };
        let mut reader = open(file);
        let parts = split(&mut reader, limits, |_| Ok(Cursor::new(Vec::new()))).unwrap();
        let starts: Vec<_> = parts.iter().map(|part| part.start_ns).collect();
        let second = start + SECOND;
        assert_eq!(starts, [0, second, second + SECOND, second + 2 * SECOND]);
    }
}

#[test]
fn a_still_recording_without_sound_is_one_part() {
    // As the recorder makes it: the only key frame is at 1 ms, and the next pictures come minutes later.
    let mut header = SegmentHeader::new("test");
    let track = header
        .add_track(Track::video(CodecId::Vp8, Dimensions::new(64, 48)))
        .unwrap();
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
    for index in 0..8 {
        let frame = Frame {
            track,
            timestamp_ns: MS + index * 60 * SECOND,
            is_keyframe: index == 0,
            discard_padding_ns: None,
            data: &vp8_keyframe(64, 48),
        };
        muxer.write_frame(frame).unwrap();
    }
    let file = muxer.finalize().unwrap().into_inner();
    for (max_duration_ns, max_size) in [(Some(SECOND), None), (Some(200 * SECOND), None), (None, Some(50))] {
        let limits = SplitLimits {
            max_duration_ns,
            max_size,
        };
        let mut outputs = 0;
        let parts = split(&mut open(file.clone()), limits, |_| {
            outputs += 1;
            Ok(Cursor::new(Vec::new()))
        });
        assert_eq!(parts.unwrap().len(), 1);
        assert_eq!(outputs, 1);
    }
}

#[test]
fn files_are_not_larger_than_the_limit() {
    let mut source = Source::new(60 * SECOND);
    source.text_name = Some("events");
    source.texts = vec![(100 * MS, Some(SECOND), "text")];
    let file = source.encode();
    for max_size in [8_000, 20_000, 50_000] {
        let limits = SplitLimits {
            max_duration_ns: None,
            max_size: Some(max_size),
        };
        let dir = TempDir::new(&format!("split-{max_size}"));
        let input = dir.join("input.webm");
        fs::write(&input, &file).unwrap();
        let parts = split_file(&input, limits, |number| dir.join(&format!("{number}.webm"))).unwrap();
        assert!(parts.len() > 1);
        let mut end = 0;
        for (index, part) in parts.iter().enumerate() {
            assert_eq!(part.start_ns, end);
            end = part.end_ns;
            let size = fs::metadata(dir.join(&format!("{}.webm", index + 1))).unwrap().len();
            assert!(size <= max_size, "{size} for {max_size}");
            // The limit is used, except by the last file.
            assert!(size > max_size / 3 || index + 1 == parts.len(), "{size} for {max_size}");
        }
        assert_eq!(end, source.duration);
    }
}

#[test]
fn text_tracks_chapters_and_tags_are_joined() {
    let mut sources = ["events", "events", "notes"].map(|name| {
        let mut source = Source::new(2 * SECOND);
        source.text_name = Some(name);
        // This goes over the end.
        source.texts = vec![(SECOND, Some(9 * SECOND), name)];
        let mut chapter = Chapter::new(500 * MS, name);
        chapter.uid = Some(7);
        source.chapters = vec![chapter];
        source
    });
    let about_chapter = |name| {
        let mut tag = Tag::new(name, "value");
        tag.targets = vec![TagTarget::Chapter(7)];
        tag
    };
    sources[0].tags = vec![Tag::new("TITLE", "first"), about_chapter("ACTOR")];
    sources[1].tags = vec![
        Tag::new("TITLE", "second"),
        Tag::new("COMMENT", "second"),
        about_chapter("ACTOR"),
    ];
    let (output, _) = join_bytes(&sources.map(|source| source.encode())).unwrap();
    let (header, _, frames) = read(&output);

    let names: Vec<_> = header.tracks.iter().filter_map(|track| track.name.as_deref()).collect();
    assert_eq!(names, [&b"events"[..], b"notes"]);
    let times = |track| {
        let texts = of_track(&frames, track);
        texts
            .iter()
            .map(|text| (text.time_us / 1_000, text.duration))
            .collect::<Vec<_>>()
    };
    assert_eq!(times(3), [(1_000, Some(SECOND)), (3_000, Some(SECOND))]);
    assert_eq!(times(4), [(5_000, Some(SECOND))]);

    let chapters: Vec<_> = header
        .chapters
        .iter()
        .map(|chapter| (chapter.start_ns, chapter.end_ns))
        .collect();
    let expected = [(500, Some(2_000)), (2_500, Some(4_000)), (4_500, None)];
    assert_eq!(
        chapters,
        expected.map(|(start, end)| (start * MS, end.map(|end| end * MS)))
    );
    let uids: Vec<_> = header.chapters.iter().map(|chapter| chapter.uid.unwrap()).collect();
    assert!(uids[0] == 7 && uids[1] != 7 && uids[2] != uids[1]);
    let tags: Vec<_> = header
        .tags
        .iter()
        .map(|tag| (tag.targets.clone(), tag.simple_tags[0].value.as_slice()))
        .collect();
    let expected = [
        (vec![], &b"first"[..]),
        (vec![TagTarget::Chapter(uids[0])], b"value"),
        (vec![], b"second"),
        (vec![TagTarget::Chapter(uids[1])], b"value"),
    ];
    assert_eq!(tags, expected);
}

#[test]
fn different_recordings_are_refused() {
    let base = Source::new(SECOND);
    let with_video = |video: Track| {
        let mut source = base.clone();
        source.video = video;
        source.encode()
    };
    let size = Dimensions::new(64, 48);
    let vp9 = |features: &[u8]| {
        let mut track = Track::video(CodecId::Vp9, size);
        track.codec_private = Some(features.to_vec());
        track
    };
    let mut coloured = Track::video(CodecId::Vp8, size);
    coloured.video_settings_mut().unwrap().colour = Some(Colour::full_range_bt709());
    let mut stretched = Track::video(CodecId::Vp8, size);
    stretched.video_settings_mut().unwrap().display_size = Some(Dimensions::new(100, 48));

    let first = base.encode();
    let main = with_video(vp9(&[1, 1, 0, 2, 1, 10, 3, 1, 8, 4, 1, 1]));
    for (first, second) in [
        (&first, with_video(Track::video(CodecId::Vp9, size))),
        (&first, with_video(coloured)),
        (&first, with_video(stretched)),
        (&main, with_video(vp9(&[1, 1, 1, 2, 1, 10, 3, 1, 8, 4, 1, 3]))),
    ] {
        let error = join_bytes(&[first.clone(), first.clone(), second]).unwrap_err();
        assert_eq!(error.input, Some(2));
        assert!(
            matches!(error.error, RemuxError::Mismatch(Mismatch::Video(_))),
            "{error:?}"
        );
    }

    // The size can change, and the level is the highest one.
    let mut larger = vp9(&[1, 1, 0, 2, 1, 31, 3, 1, 8, 4, 1, 0]);
    larger.video_settings_mut().unwrap().size = Dimensions::new(640, 480);
    let (output, _) = join_bytes(&[main, with_video(larger)]).unwrap();
    let header = read(&output).0;
    assert_eq!(
        header.tracks[0].codec_private.as_deref(),
        Some(&[1, 1, 0, 2, 1, 31, 3, 1, 8, 4, 1, 1][..])
    );
}

#[test]
fn other_audio_must_be_everywhere() {
    let make = |codec_private: Option<&[u8]>| {
        let mut header = SegmentHeader::new("test");
        header
            .add_track(Track::video(CodecId::Vp8, Dimensions::new(2, 2)))
            .unwrap();
        if let Some(data) = codec_private {
            let mut track = Track::audio(CodecId::Vorbis, 48_000.0, 2);
            track.codec_private = Some(data.to_vec());
            header.add_track(track).unwrap();
        }
        let tracks = header.tracks.len();
        let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header.clone()).unwrap();
        for index in 0..tracks {
            let frame = Frame {
                track: header.track_number(index).unwrap(),
                timestamp_ns: 0,
                is_keyframe: true,
                discard_padding_ns: None,
                data: b"frame",
            };
            muxer.write_frame(frame).unwrap();
        }
        muxer.finalize().unwrap().into_inner()
    };
    let same = [make(Some(b"a")), make(Some(b"a"))];
    assert_eq!(join_bytes(&same).unwrap().1, [0, 40 * MS]);
    for (files, input) in [
        ([make(Some(b"a")), make(Some(b"b"))], 1),
        ([make(Some(b"a")), make(None)], 1),
        ([make(None), make(Some(b"a"))], 0),
    ] {
        let error = join_bytes(&files).unwrap_err();
        assert_eq!(error.input, Some(input));
        assert!(
            matches!(error.error, RemuxError::Mismatch(Mismatch::Audio(_))),
            "{error:?}"
        );
    }
}

#[test]
fn pictures_that_come_after_later_ones_are_copied() {
    let dir = TempDir::new("order");
    let [input, sorted, output] = ["input.mkv", "sorted.mkv", "output.mkv"].map(|name| dir.join(name));
    let encode = |codec: &[u8], times: [i16; 4]| {
        // Two seconds are in order, then the pictures of each second have these times.
        let to_cluster = |second: u64| {
            let times = if second < 2 { [0, 100, 200, 300] } else { times };
            let to_block = |(index, time): (usize, i16)| {
                let flags = if index == 0 { KEYFRAME } else { DELTA };
                block(1, time, flags, format!("{second}.{index}").as_bytes())
            };
            let blocks: Vec<_> = times.into_iter().enumerate().map(to_block).collect();
            cluster(1_000 * second, &blocks)
        };
        let settings = [uint(crate::ebml::PIXEL_WIDTH, 64), uint(crate::ebml::PIXEL_HEIGHT, 48)];
        let settings = element(crate::ebml::VIDEO, &settings.concat());
        let track = track(1, 1, codec, &settings);
        files::Recording::new(&[track], (0..6).map(to_cluster).collect()).encode()
    };
    fs::write(&input, encode(H264, [0, 300, 100, 200])).unwrap();
    fs::write(&sorted, encode(H264, [0, 100, 200, 300])).unwrap();
    fs::write(&output, b"old").unwrap();

    let mut all = RemuxOptions::default();
    all.keep_all = true;
    let long = SplitLimits {
        max_duration_ns: Some(2 * SECOND),
        max_size: None,
    };
    let edits: [Edit<'_>; 7] = [
        &|input| cut_file(input, &output, 3 * SECOND, None).map(|_| ()),
        &|input| {
            join_files(&[sorted.as_path(), input], &output)
                .map(|_| ())
                .map_err(|error| error.error)
        },
        &|input| split_file(input, long, |_| output.clone()).map(|_| ()),
        &|input| shorten_file(input, &output, SECOND, |_, _| true).map(|_| ()),
        &|input| repair_file(input, &output, None).map(|_| ()),
        &|input| remux_file(input, &output),
        &|input| remux_file_with(input, &output, all.clone()),
    ];
    for (index, edit) in edits.iter().enumerate() {
        for input in [&input, &sorted] {
            edit(input).unwrap_or_else(|error| panic!("{index}: {error}"));
        }
    }

    // This is not a problem of the file.
    let kinds = |path| check_file(path).unwrap().into_iter().map(|problem| problem.kind);
    assert!(kinds(&input).eq(kinds(&sorted)));
    assert_eq!(cut_file(&input, &output, 0, Some(SECOND)).unwrap().end_ns, SECOND);
    // One picture before the end needs one after it.
    cut_file(&input, &output, 0, Some(2 * SECOND + 250 * MS)).unwrap();
    let mut reader = Reader::new(File::open(&output).unwrap()).unwrap();
    let mut pictures = Vec::new();
    while let Some(packet) = reader.next_frame().unwrap() {
        let time_ms = packet.frame.timestamp_ns / MS;
        pictures.push((time_ms, packet.is_invisible));
    }
    drop(reader);
    assert_eq!(
        pictures[8..],
        [(2_000, false), (2_300, true), (2_100, false), (2_200, false)]
    );

    // The codecs of WebM have no such pictures: this is damage, and does not prevent a copy.
    fs::write(&input, encode(b"V_VP9", [0, 300, 100, 200])).unwrap();
    cut_file(&input, &output, 3 * SECOND, None).unwrap();
}

#[test]
fn files_that_cannot_be_used_change_nothing() {
    let dir = TempDir::new("edit");
    let [input, output, invalid] = ["input.webm", "output.webm", "invalid.webm"].map(|name| dir.join(name));
    let file = Source::new(5 * SECOND).encode();
    fs::write(&input, &file).unwrap();
    fs::write(&output, b"old").unwrap();
    fs::write(&invalid, b"invalid").unwrap();

    assert!(cut_file(&input, &output, 9 * SECOND, None).is_err());
    assert!(cut_file(&invalid, &output, 0, None).is_err());
    let error = join_files(&[&input, &invalid], &output).unwrap_err();
    assert!(matches!(
        error,
        JoinError {
            input: Some(1),
            error: RemuxError::Parse(_),
            ..
        }
    ));
    assert_eq!(fs::read(&output).unwrap(), b"old");

    // The output is also an input.
    assert!(matches!(cut_file(&input, &input, 0, None), Err(RemuxError::Open(_))));
    let error = join_files(&[&input, &input], &input).unwrap_err();
    assert!(matches!(
        error,
        JoinError {
            input: None,
            error: RemuxError::Open(_),
            ..
        }
    ));
    let result = split_file(&input, SplitLimits::default(), |_| input.clone());
    assert!(matches!(result, Err(RemuxError::Open(_))));
    assert_eq!(fs::read(&input).unwrap(), file);

    // The same input can be used twice.
    assert_eq!(join_files(&[&input, &input], &output).unwrap(), [0, 5 * SECOND]);
    assert_eq!(read(&fs::read(&output).unwrap()).1, 10 * SECOND);
    assert_eq!(
        cut_file(&output, dir.join("cut.webm"), 7 * SECOND, None)
            .unwrap()
            .start_ns,
        7 * SECOND
    );
}

/// Returns what the functions make of a file, whose size must stay reasonable.
fn edit(input: &[u8]) {
    let len = |output: Cursor<Vec<u8>>| output.into_inner().len();
    // Joining can add silence, and each frame can be alone in a cluster.
    let limit = 4_096 + 64 * input.len();
    let Ok(mut reader) = Reader::new(Cursor::new(input)) else {
        return;
    };
    for (start, end) in [(0, None), (40 * MS, Some(90 * MS)), (SECOND, Some(u64::MAX))] {
        match cut(&mut reader, start, end, Cursor::new(Vec::new())) {
            Ok((output, _)) => assert!(len(output) <= limit),
            Err(RemuxError::Parse(ParseError::Io(error))) => panic!("{error}"),
            Err(_) => {}
        }
    }
    let limits = SplitLimits {
        max_duration_ns: Some(50 * MS),
        max_size: None,
    };
    let _ = split(&mut reader, limits, |number| {
        assert!(number <= input.len());
        Ok(Cursor::new(Vec::new()))
    });
    for pattern in [0, 1, 7] {
        // Nothing, everything, or something changes.
        let mut count = 0;
        let is_active = |_: &Track, _: Packet<'_>| {
            count += 1;
            pattern != 0 && count % pattern == 0
        };
        if let Ok((output, _)) = shorten(&mut reader, Cursor::new(Vec::new()), 0, is_active) {
            assert!(len(output) <= limit);
        }
    }
    let mut readers = [0; 3].map(|_| Reader::new(Cursor::new(input)).unwrap());
    if let Ok((output, _)) = join(&mut readers, Cursor::new(Vec::new())) {
        assert!(len(output) <= 40 << 20);
    }
}

#[test]
fn damaged_files_are_handled() {
    let mut source = Source::new(300 * MS);
    source.text_name = Some("events");
    source.texts = vec![(20 * MS, Some(200 * MS), "text")];
    source.chapters = vec![Chapter::new(0, "one"), Chapter::new(100 * MS, "two")];
    let mut inputs = vec![source.encode()];
    inputs.extend(comparable_recordings().into_iter().take(6).map(|(_, input)| input));
    let mut random = Random(5);
    for input in inputs {
        edit(&input);
        for _ in 0..400 {
            let mut corrupted = input.clone();
            for _ in 0..=random.below(3) {
                let offset = random.below(corrupted.len());
                corrupted[offset] = random.byte();
            }
            corrupted.truncate(corrupted.len() - random.below(40) * random.below(2));
            edit(&corrupted);
        }
    }
}

/// Checks that a copy only has frames of an encrypted file as they are there, and decrypts it.
fn decrypt_copy(copy: &[u8], encrypted: &[&[u8]]) -> Vec<u8> {
    let originals: Vec<_> = encrypted.iter().flat_map(|file| stored(file)).collect();
    assert!(stored(copy).iter().all(|frame| originals.contains(frame)));
    let header = Reader::new(Cursor::new(copy)).unwrap().header().clone();
    assert!(header.tracks.iter().all(|track| track.encryption.is_some()));
    change_key(copy, None)
}

#[test]
fn encrypted_recordings_are_cut_and_split_like_others() {
    let mut source = Source::new(10 * SECOND).with_unknown_codec();
    source.text_name = Some("events");
    source.texts = vec![(1_500 * MS, Some(5 * SECOND), "long"), (4 * SECOND, None, "short")];
    source.chapters = vec![Chapter::new(5 * SECOND, "chapter")];
    // Encryption makes some packets of sound longer, but only once.
    let clear = change_key(&change_key(&source.encode(), Some(KEY_ID)), None);
    let encrypted = change_key(&clear, Some(KEY_ID));

    for (start_ms, end_ms) in [
        (0, None),
        (0, Some(3_333)),
        (2_500, Some(6_010)),
        (7_000, None),
        (9_990, None),
    ] {
        let end = end_ms.map(|end| end * MS);
        let (expected, expected_part) = cut_bytes(&clear, start_ms * MS, end);
        let (copy, part) = cut_bytes(&encrypted, start_ms * MS, end);
        assert_eq!(part, expected_part);
        assert_eq!(read(&decrypt_copy(&copy, &[&encrypted])), read(&expected));

        // The key changes nothing, and still works afterwards.
        let mut reader = open(encrypted.clone());
        reader.add_cipher(KEY_ID, TestCipher(7));
        let (same, _) = cut(&mut reader, start_ms * MS, end, Cursor::new(Vec::new())).unwrap();
        assert!(same.into_inner() == copy);
        reader.seek(0).unwrap();
        let first = reader.next_frame().unwrap().unwrap();
        assert_eq!(first.frame.data, b"0");
    }

    let limits = SplitLimits {
        max_duration_ns: Some(3 * SECOND),
        max_size: None,
    };
    let mut files = Vec::new();
    let split_all = |file: &[u8]| {
        let dir = TempDir::new("split_encrypted");
        let input = dir.join("input.webm");
        fs::write(&input, file).unwrap();
        let parts = split_file(&input, limits, |number| dir.join(&format!("{number}.webm"))).unwrap();
        (1..=parts.len())
            .map(|number| fs::read(dir.join(&format!("{number}.webm"))).unwrap())
            .collect::<Vec<_>>()
    };
    let expected = split_all(&clear);
    assert_eq!(expected.len(), 4);
    for (copy, expected) in split_all(&encrypted).into_iter().zip(&expected) {
        assert_eq!(read(&decrypt_copy(&copy, &[&encrypted])), read(expected));
        files.push(copy);
    }

    // The parts can be joined again.
    let (joined, starts) = join_bytes(&files).unwrap();
    let (expected, expected_starts) = join_bytes(&expected).unwrap();
    assert_eq!(starts, expected_starts);
    // Chapters that are in several parts get other IDs.
    let read_without_ids = |file: &[u8]| {
        let mut content = read(file);
        for chapter in &mut content.0.chapters {
            chapter.uid = None;
        }
        content
    };
    let joined = decrypt_copy(&joined, &[&encrypted]);
    assert_eq!(read_without_ids(&joined), read_without_ids(&expected));
}

#[test]
fn nothing_is_added_to_encrypted_tracks() {
    // Half a second is missing.
    let mut short = Source::new(2 * SECOND).with_unknown_codec();
    short.sound = Some((0, 1_500 * MS));
    let short = change_key(&short.encode(), Some(KEY_ID));
    let normal = Source::new(2 * SECOND).with_unknown_codec();
    let normal = change_key(&normal.encode(), Some(KEY_ID));
    let (joined, starts) = join_bytes(&[short.clone(), normal.clone()]).unwrap();
    assert_eq!(starts, [0, 2 * SECOND]);
    let (_, duration, frames) = read(&decrypt_copy(&joined, &[&short, &normal]));
    assert_eq!(duration, 4 * SECOND);
    let sound = of_track(&frames, 2);
    let hole = sound.windows(2).find(|pair| pair[1].time_us - pair[0].time_us > 30_000);
    let hole = hole.map(|pair| (pair[0].time_us / 1_000, pair[1].time_us / 1_000));
    assert!(matches!(hole, Some((1_460..=1_500, 1_980..=2_020))), "{hole:?}");
}

#[test]
fn encrypted_recordings_with_other_keys_are_not_joined() {
    let source = Source::new(2 * SECOND);
    let clear = source.encode();
    let encrypted = change_key(&clear, Some(KEY_ID));
    let other_key = change_key(&clear, Some(OTHER_ID));
    let silent = change_key(&source.silent().encode(), Some(KEY_ID));

    let dir = TempDir::new("join_encrypted");
    let output = dir.join("output.webm");
    let paths = [dir.join("1.webm"), dir.join("2.webm")];
    let join_paths = |first: &[u8], second: &[u8]| {
        fs::write(&output, b"untouched").unwrap();
        fs::write(&paths[0], first).unwrap();
        fs::write(&paths[1], second).unwrap();
        let error = join_files(&paths, &output).unwrap_err();
        assert_eq!(fs::read(&output).unwrap(), b"untouched");
        (error.input, error.error)
    };
    for (first, second) in [
        (&encrypted, &other_key),
        (&encrypted, &clear),
        (&clear, &encrypted),
        (&clear, &silent),
    ] {
        let error = join_paths(first, second);
        assert!(
            matches!(error, (Some(1), RemuxError::Mismatch(Mismatch::Encryption(_)))),
            "{error:?}"
        );
    }
    for (first, second, input) in [(&encrypted, &silent, 1), (&silent, &encrypted, 0)] {
        let error = join_paths(first, second);
        assert!(
            matches!(error, (Some(index), RemuxError::Mismatch(Mismatch::Audio(_))) if index == input),
            "{error:?}"
        );
    }
}

/// Headers of a stream at 51.2 kHz that only has blocks of 2048 samples, or 40 ms. Each packet gives half of that.
fn vorbis_headers() -> Vec<u8> {
    let mut identification = b"\x01vorbis\0\0\0\0\x01".to_vec();
    identification.extend_from_slice(&51_200u32.to_le_bytes());
    identification.extend_from_slice(&[0; 12]);
    identification.extend_from_slice(&[0xBB, 1]);
    // One mode after its count on 6 bits, which is 0, then the last bit.
    let setup = b"\x05vorbis\0\0\0\0\0\x80";
    [&[2, 30, 0], &identification[..], setup].concat()
}

/// Two blocks of three packets that each last 20 ms, as `mkvmerge` makes them.
#[test]
fn packets_of_a_block_have_their_own_times() {
    check_packets_of_a_block(b"A_OPUS", &opus(1).codec_private.unwrap());
    check_packets_of_a_block(b"A_VORBIS", &vorbis_headers());
}

fn check_packets_of_a_block(codec_id: &[u8], codec_private: &[u8]) {
    let packets = |text: &str| -> Vec<u8> {
        // Two packets of 4 bytes, then the last one. The first byte tells how long they last.
        let mut data = vec![2, 4, 4];
        for index in 0..3 {
            data.extend_from_slice(format!("\u{8}{text}{index} ").as_bytes());
        }
        data
    };
    let xiph_lacing = 2;
    let laced = |timecode, text| block(1, timecode, KEYFRAME | xiph_lacing, &packets(text));
    let sound = [
        element(CODEC_PRIVATE, codec_private),
        element(AUDIO, &uint(CHANNELS, 1)),
    ]
    .concat();
    let file = files::Recording::new(
        &[track(1, 2, codec_id, &sound)],
        vec![cluster(0, &[laced(0, "a"), laced(60, "b")])],
    )
    .encode();
    let times = |file: &[u8]| -> Vec<(u64, String)> {
        let mut reader = Reader::new(Cursor::new(file)).unwrap();
        let mut times = Vec::new();
        while let Some(packet) = reader.next_frame().unwrap() {
            assert_eq!(packet.duration_ns, None);
            let text = String::from_utf8_lossy(&packet.frame.data[1..3]).into_owned();
            times.push((packet.frame.timestamp_ns / MS, text));
        }
        times
    };
    let expected = [(0, "a0"), (20, "a1"), (40, "a2"), (60, "b0"), (80, "b1"), (100, "b2")];
    let expected: Vec<_> = expected.map(|(time, text)| (time, text.to_owned())).to_vec();
    assert_eq!(times(&file), expected);

    let mut reader = Reader::new(Cursor::new(&file)).unwrap();
    let (part, _) = cut(&mut reader, 0, None, Cursor::new(Vec::new())).unwrap();
    assert_eq!(times(part.get_ref()), expected);
    let (short, _) = shorten(&mut reader, Cursor::new(Vec::new()), SECOND, |_, _| true).unwrap();
    assert_eq!(times(short.get_ref()), expected);

    // This was a hole in the sound.
    let mut recovery = Recovery::new(Cursor::new(&file)).unwrap();
    let sound_gap = |problem: &Problem| problem.kind == ProblemKind::SoundGap;
    assert!(!recovery.check().unwrap().iter().any(sound_gap));
    let (copy, _) = recovery.repair(Cursor::new(Vec::new())).unwrap();
    assert_eq!(times(copy.get_ref()), expected);
}

/// This would take many minutes if the time grew with the square of the number of chapters.
#[test]
fn recordings_with_very_many_chapters_are_joined() {
    const COUNT: u64 = 20_000;

    let input = |first_uid: u64| {
        let mut header = SegmentHeader::new("test");
        let track = header
            .add_track(Track::video(CodecId::Vp8, Dimensions::new(16, 16)))
            .expect("the track fits");
        for uid in first_uid..first_uid + COUNT {
            let mut chapter = Chapter::new(0, "A");
            chapter.uid = Some(uid);
            header.chapters.push(chapter);
            header.tags.push(Tag {
                targets: vec![TagTarget::Chapter(uid)],
                ..Tag::new("TITLE", "a")
            });
        }
        let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).expect("the header is valid");
        muxer
            .write_frame(Frame {
                track,
                timestamp_ns: 0,
                is_keyframe: true,
                discard_padding_ns: None,
                data: b"frame",
            })
            .expect("the frame is written");
        let file = muxer.finalize().expect("the file is finished");
        Reader::new(Cursor::new(file.into_inner())).expect("the file is valid")
    };
    // Half of the IDs of the second one are already used.
    let mut inputs = [input(1), input(COUNT / 2 + 1)];
    let (output, _) = join(&mut inputs, Cursor::new(Vec::new())).expect("the files are joined");
    let output = Reader::new(Cursor::new(output.into_inner())).expect("the output is valid");
    let header = output.header();
    let uids: BTreeSet<_> = header.chapters.iter().filter_map(|chapter| chapter.uid).collect();
    assert_eq!(uids.len() as u64, 2 * COUNT);
    let targets: BTreeSet<_> = header.tags.iter().flat_map(|tag| tag.targets.clone()).collect();
    assert_eq!(targets, uids.into_iter().map(TagTarget::Chapter).collect());
}

#[test]
fn tags_of_webm_files_have_no_target_of_matroska() {
    let mut header = SegmentHeader::new("test");
    let track = header
        .add_track(Track::video(CodecId::Vp8, Dimensions::new(16, 16)))
        .unwrap();
    header.tags.push(Tag {
        targets: vec![TagTarget::Edition(1), TagTarget::Track(track), TagTarget::Attachment(2)],
        ..Tag::new("TITLE", "a")
    });
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
    muxer
        .write_frame(Frame {
            track,
            timestamp_ns: 0,
            is_keyframe: true,
            discard_padding_ns: None,
            data: b"frame",
        })
        .unwrap();
    let file = muxer.finalize().unwrap().into_inner();
    // The IDs of the two elements.
    for id in [[0x63, 0xC9, 0x81], [0x63, 0xC6, 0x81]] {
        assert!(!file.windows(3).any(|bytes| bytes == id));
    }
    let reader = Reader::new_complete(Cursor::new(file)).unwrap();
    assert_eq!(reader.header().tags[0].targets, [TagTarget::Track(track)]);
}
