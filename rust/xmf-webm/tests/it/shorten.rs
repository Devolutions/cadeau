//! Tests of the function that copies a recording with shorter still parts.

#![allow(clippy::unwrap_used)] // A panic is how a test fails.

use std::fs;
use std::io::Cursor;

use xmf_webm::{
    shorten, shorten_file, Chapter, CodecId, Dimensions, Frame, Muxer, Packet, ParseError, Part, Reader, RemuxError,
    SegmentHeader, Tag, TextCue, TextKind, Track, TrackNumber,
};

use crate::corrupted::Random;
use crate::encryption::{encrypted_file, TestCipher, KEY_ID};
use crate::files::TempDir;

const MS: u64 = 1_000_000;
const SECOND: u64 = 1_000 * MS;

/// Duration of a packet of sound.
const PACKET: u64 = 20 * MS;

/// Recording with ten pictures per second. The times are in milliseconds.
#[derive(Debug, Default)]
struct Source {
    duration: u64,
    /// Number of pictures from a keyframe to the next one.
    keyframes: u64,
    has_sound: bool,
    /// When the picture changes.
    changes: Vec<u64>,
    /// Packets that can be heard.
    loud: Vec<u64>,
    /// Start and end.
    texts: Vec<(u64, u64)>,
    chapters: Vec<u64>,
}

/// Track, time in milliseconds, whether it is a keyframe, and data.
type Content = (u8, u64, bool, String);

impl Source {
    fn encode(&self) -> Vec<u8> {
        let mut header = SegmentHeader::new("test");
        let video = header
            .add_track(Track::video(CodecId::Vp8, Dimensions::new(64, 48)))
            .unwrap();
        let mut sound = Track::audio(CodecId::Opus, 48_000.0, 1);
        sound.codec_private = Some(b"OpusHead\x01\x01\0\0\x80\xBB\0\0\0\0\0".to_vec());
        let sound = self.has_sound.then(|| header.add_track(sound).unwrap());
        let text = header.add_track(Track::text(TextKind::Metadata)).unwrap();
        let chapters = self.chapters.iter().map(|time| Chapter::new(time * MS, "chapter"));
        header.chapters.extend(chapters);
        header.tags.push(Tag::new("NUMBER_OF_FRAMES", "1"));
        header.tags.push(Tag::new("COMMENT", "kept"));

        let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
        let write = |muxer: &mut Muxer<_>, track: TrackNumber, time: u64, is_keyframe: bool, data: &str| {
            let frame = Frame {
                track,
                timestamp_ns: time * MS,
                is_keyframe,
                discard_padding_ns: None,
                data: data.as_bytes(),
            };
            muxer.write_frame(frame).unwrap();
        };
        let mut texts = self.texts.clone();
        texts.sort_unstable();
        let mut texts = texts.into_iter().peekable();
        for time in (0..self.duration).step_by(20) {
            if time % 100 == 0 {
                let kind = if self.changes.contains(&time) { "new" } else { "same" };
                let is_keyframe = time / 100 % self.keyframes == 0;
                write(&mut muxer, video, time, is_keyframe, &format!("{kind} {time}"));
            }
            if let Some(sound) = sound {
                // The first byte tells that the packet lasts 20 ms.
                let kind = if self.loud.contains(&time) { "loud" } else { "quiet" };
                write(&mut muxer, sound, time, true, &format!("\u{8}{kind} {time}"));
            }
            while let Some((start, end)) = texts.next_if(|(start, _)| *start < time + 20) {
                let cue = TextCue::new("event");
                let duration = Some((end - start) * MS);
                muxer.write_text(text, start * MS, duration, &cue).unwrap();
            }
        }
        muxer.set_end(self.duration * MS);
        muxer.finalize().unwrap().into_inner()
    }
}

/// What the packets of [`Source`] tell about themselves.
fn is_active(_: &Track, packet: Packet<'_>) -> bool {
    let data = String::from_utf8_lossy(packet.frame.data);
    data.contains("new") || data.contains("loud")
}

/// Returns the header, the duration in milliseconds and the frames. A text has its duration as its data.
fn read(file: &[u8]) -> (SegmentHeader, u64, Vec<Content>) {
    let mut reader = Reader::new(Cursor::new(file)).unwrap();
    let mut frames = Vec::new();
    while let Some(packet) = reader.next_frame().unwrap() {
        let frame = packet.frame;
        let data = packet.duration_ns.map_or_else(
            || String::from_utf8(frame.data.to_vec()).unwrap(),
            |duration| (duration / MS).to_string(),
        );
        frames.push((frame.track.get(), frame.timestamp_ns / MS, frame.is_keyframe, data));
    }
    let duration = reader.duration_ns().unwrap() / MS;
    (reader.header().clone(), duration, frames)
}

fn shorten_bytes(file: &[u8], max_pause: u64) -> (Vec<u8>, Vec<(u64, u64)>) {
    let mut reader = Reader::new(Cursor::new(file)).unwrap();
    let (copy, removed) = shorten(&mut reader, Cursor::new(Vec::new()), max_pause * MS, is_active).unwrap();
    let to_ms = |part: Part| (part.start_ns / MS, part.end_ns / MS);
    (copy.into_inner(), removed.into_iter().map(to_ms).collect())
}

fn to_copy(removed: &[(u64, u64)], time: u64) -> u64 {
    let before = removed.iter().filter(|(start, _)| *start < time);
    time - before.map(|(start, end)| end.min(&time) - start).sum::<u64>()
}

/// Checks what is always true, and returns the parts that were removed.
fn check(source: &Source, max_pause: u64) -> Vec<(u64, u64)> {
    let file = source.encode();
    let (copy, removed) = shorten_bytes(&file, max_pause);
    let (_, _, before) = read(&file);
    let (_, duration, after) = read(&copy);
    assert_eq!(duration, to_copy(&removed, source.duration), "{source:?}");

    // What changes, what can be heard and the texts are all there, at the right times.
    let is_kept = |frame: &&Content| frame.3.contains("new") || frame.3.contains("loud") || frame.1 == 0;
    for frame in before.iter().filter(is_kept) {
        let moved = (frame.0, to_copy(&removed, frame.1), frame.2, frame.3.clone());
        assert!(after.contains(&moved), "{moved:?} {removed:?} {source:?}");
    }
    let texts = after.iter().filter(|frame| frame.3.parse::<u64>().is_ok());
    let texts: Vec<_> = texts
        .map(|frame| (frame.1, frame.1 + frame.3.parse::<u64>().unwrap()))
        .collect();
    let mut expected: Vec<_> = source.texts.clone();
    expected.sort_unstable();
    let moved = expected
        .iter()
        .map(|(start, end)| (to_copy(&removed, *start), to_copy(&removed, *end)));
    assert_eq!(texts, moved.collect::<Vec<_>>());

    // The sound has no hole, and no picture has the time of another one.
    let times = |track: u8| after.iter().filter(move |frame| frame.0 == track).map(|frame| frame.1);
    let pictures: Vec<_> = times(1).collect();
    assert!(pictures.windows(2).all(|times| times[0] < times[1]), "{pictures:?}");
    if source.has_sound {
        let sounds: Vec<_> = times(2).collect();
        assert!(
            sounds.windows(2).all(|times| times[1] - times[0] == PACKET / MS),
            "{sounds:?}"
        );
    }

    // Each picture can be decoded: the ones before it are there, from a keyframe.
    let number = |frame: &Content| frame.3.split(' ').nth(1).unwrap().parse::<u64>().unwrap() / 100;
    let mut last = None;
    for frame in after.iter().filter(|frame| frame.0 == 1) {
        let number = number(frame);
        assert!(
            frame.2 || last == number.checked_sub(1),
            "{frame:?} {removed:?} {source:?}"
        );
        last = Some(number);
    }
    removed
}

/// All the times with a change every 100 ms.
fn moving(ranges: &[(u64, u64)]) -> Vec<u64> {
    ranges
        .iter()
        .flat_map(|(start, end)| (*start..*end).step_by(100))
        .collect()
}

#[test]
fn still_parts_get_shorter() {
    let mut source = Source {
        duration: 20_000,
        keyframes: 20,
        changes: moving(&[(0, 5000), (15_000, 20_000)]),
        has_sound: true,
        ..Source::default()
    };
    // The last change is at 4900. A second stays, of which 100 ms at the end.
    assert_eq!(check(&source, 1000), [(5800, 14_900)]);
    source.has_sound = false;
    assert_eq!(check(&source, 1000), [(5800, 14_900)]);
    assert_eq!(check(&source, 10_000), [(14_800, 14_900)]);
    assert_eq!(check(&source, 10_100), []);

    // The pictures from the last keyframe on are at equal distances.
    let (copy, _) = shorten_bytes(&source.encode(), 1000);
    let (_, _, frames) = read(&copy);
    let start = frames.iter().position(|frame| frame.3 == "new 4900").unwrap();
    let times: Vec<_> = frames[start..start + 12].iter().map(|frame| frame.1).collect();
    assert_eq!(frames[start + 1].3, "same 14000");
    assert_eq!(frames[start + 11].3, "new 15000");
    assert!(
        times.windows(2).all(|times| (90..=91).contains(&(times[1] - times[0]))),
        "{times:?}"
    );

    // At both ends of the recording.
    source.changes = moving(&[(8000, 9000)]);
    assert_eq!(check(&source, 2000), [(1900, 7900), (10_800, 19_900)]);
    source.changes.clear();
    assert_eq!(check(&source, 2000), [(1900, 19_900)]);
}

#[test]
fn sound_and_text_end_a_still_part() {
    let source = Source {
        duration: 30_000,
        keyframes: 10,
        has_sound: true,
        loud: vec![10_000, 10_020],
        texts: vec![(20_000, 20_000), (25_000, 28_000)],
        ..Source::default()
    };
    assert_eq!(
        check(&source, 1000),
        [
            (900, 9900),
            (10_940, 19_900),
            (20_900, 24_900),
            (25_900, 27_900),
            (28_900, 29_900)
        ]
    );
}

#[test]
fn only_pictures_of_silent_parts_are_compared() {
    let source = Source {
        duration: 30_000,
        keyframes: 20,
        has_sound: true,
        loud: (0..10_500).chain(15_000..30_000).step_by(20).collect(),
        changes: moving(&[(0, 30_000)]),
        ..Source::default()
    };
    let mut reader = Reader::new(Cursor::new(source.encode())).unwrap();
    let mut pictures = Vec::new();
    let output = Cursor::new(Vec::new());
    let (_, removed) = shorten(&mut reader, output, SECOND, |track, packet| {
        if track.is_video() {
            pictures.push(packet.frame.timestamp_ns / MS);
        }
        is_active(track, packet)
    })
    .unwrap();
    assert_eq!(removed, []);
    // From the keyframe before the part.
    assert_eq!(pictures, (10_000..15_000).step_by(100).collect::<Vec<_>>());
}

#[test]
fn repeated_pictures_keep_a_distance() {
    // All of them are needed, as there is no other keyframe.
    let source = Source {
        duration: 60_000,
        keyframes: 10_000,
        changes: vec![0, 59_000],
        ..Source::default()
    };
    let (start, end) = check(&source, 100)[0];
    assert_eq!(59_000 - (end - start), 590 * 5);
}

#[test]
fn chapters_move_and_statistics_are_removed() {
    let source = Source {
        duration: 20_000,
        keyframes: 10,
        chapters: vec![0, 500, 7000, 19_950],
        ..Source::default()
    };
    let (copy, removed) = shorten_bytes(&source.encode(), 1000);
    assert_eq!(removed, [(900, 19_900)]);
    let (header, _, _) = read(&copy);
    let starts: Vec<_> = header.chapters.iter().map(|chapter| chapter.start_ns / MS).collect();
    assert_eq!(starts, [0, 500, 900, 950]);
    assert_eq!(header.tags, [Tag::new("COMMENT", "kept")]);
}

#[test]
fn random_recordings_keep_what_changes() {
    let mut random = Random(11);
    let mut count = 0;
    for _ in 0..150 {
        let duration = 1000 + random.next() % 300 * 100;
        let mut times = |count: usize, step: u64| -> Vec<u64> {
            let count = random.below(count);
            (0..count).map(|_| random.next() % (duration / step) * step).collect()
        };
        let source = Source {
            duration,
            changes: times(12, 100),
            loud: times(6, 20),
            texts: times(4, 20)
                .into_iter()
                .map(|start| (start, (start + 700).min(duration)))
                .collect(),
            keyframes: 1 + times(2, 100).len() as u64 * 7 + times(30, 100).len() as u64,
            has_sound: times(3, 100).len() != 1,
            chapters: Vec::new(),
        };
        let source = Source {
            loud: if source.has_sound { source.loud } else { Vec::new() },
            ..source
        };
        for max_pause in [0, 100, 700, 2000] {
            count += check(&source, max_pause).len();
        }
    }
    assert!(count > 1000, "{count}");
}

#[test]
fn files_that_cannot_be_used_change_nothing() {
    let dir = TempDir::new("shorten");
    let [input, output, empty] = ["input.webm", "output.webm", "empty.webm"].map(|name| dir.join(name));
    let source = Source {
        duration: 10_000,
        keyframes: 10,
        ..Source::default()
    };
    let file = source.encode();
    fs::write(&input, &file).unwrap();
    fs::write(&output, b"old").unwrap();
    let first = file.windows(4).position(|bytes| bytes == b"same").unwrap();
    fs::write(&empty, &file[..first - 5]).unwrap();

    let result = shorten_file(&empty, &output, SECOND, is_active);
    assert!(matches!(result, Err(RemuxError::NothingToCopy)), "{result:?}");
    assert_eq!(fs::read(&output).unwrap(), b"old");
    let result = shorten_file(&input, &input, SECOND, is_active);
    assert!(matches!(result, Err(RemuxError::Open(_))), "{result:?}");
    assert_eq!(fs::read(&input).unwrap(), file);
    assert_eq!(shorten_file(&input, &output, SECOND, is_active).unwrap().len(), 1);
    assert_eq!(fs::read(&output).unwrap(), shorten_bytes(&file, 1000).0);
}

#[test]
fn encrypted_recordings_are_refused_even_with_the_key() {
    let file = encrypted_file(7, 0);
    for has_key in [false, true] {
        let mut reader = Reader::new(Cursor::new(&file)).unwrap();
        if has_key {
            reader.add_cipher(KEY_ID, TestCipher(7));
        }
        let error = shorten(&mut reader, Cursor::new(Vec::new()), SECOND, |_, _| true).unwrap_err();
        assert!(
            matches!(error, RemuxError::Parse(ParseError::Encoded { .. })),
            "{error:?}"
        );
    }
}
