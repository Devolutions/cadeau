//! Tests of the functions that check and repair recordings.

#![allow(clippy::unwrap_used)] // A panic is how a test fails.

use std::fs;
use std::io::Cursor;

use xmf_webm::{
    check_file, repair_file, Chapter, CodecId, Dimensions, Frame, Mismatch, Muxer, ParseError, Problem, ProblemKind,
    Reader, Recovery, RemuxError, SegmentHeader, Tag, TextCue, TextKind, Track, TrackNumber,
};

use crate::corrupted::Random;
use crate::encryption::{change_key, stored, KEY_ID, OTHER_ID};
use crate::files::{comparable_recordings, TempDir};

const MS: u64 = 1_000_000;
const SECOND: u64 = 1_000 * MS;
const SIZE: Dimensions = Dimensions::new(640, 480);

const CLUSTER_ID: [u8; 4] = [0x1F, 0x43, 0xB6, 0x75];
const TRACKS_ID: [u8; 4] = [0x16, 0x54, 0xAE, 0x6B];

/// What to put in a recording. The clusters start at keyframes, and at least each 30 seconds.
#[derive(Debug, Clone, Copy)]
struct Source {
    seconds: u64,
    /// Seconds between two keyframes.
    keyframes: u64,
    has_sound: bool,
    is_live: bool,
    size: Dimensions,
}

const SOURCE: Source = Source {
    seconds: 60,
    keyframes: 5,
    has_sound: true,
    is_live: true,
    size: SIZE,
};

const FINISHED: Source = Source {
    is_live: false,
    ..SOURCE
};

/// Track, time in milliseconds, whether it is a keyframe, and data.
type Content = (u8, u64, bool, Vec<u8>);

/// Start of a picture of VP8, with its number.
fn picture(number: u64, is_keyframe: bool, size: Dimensions) -> Vec<u8> {
    let mut data = vec![u8::from(!is_keyframe), 0, 0];
    if is_keyframe {
        data.extend([0x9D, 0x01, 0x2A]);
        for side in [size.width, size.height] {
            data.extend(u16::try_from(side).unwrap().to_le_bytes());
        }
    }
    data.extend(format!("picture {number} {}", "-".repeat(80)).bytes());
    data
}

fn frame(track: TrackNumber, timestamp_ns: u64, is_keyframe: bool, data: &[u8]) -> Frame<'_> {
    Frame {
        track,
        timestamp_ns,
        is_keyframe,
        discard_padding_ns: None,
        data,
    }
}

impl Source {
    fn header(&self) -> SegmentHeader {
        let mut header = SegmentHeader::new("test");
        header.has_sorted_blocks = true;
        header.title = Some(b"title".to_vec());
        header.add_track(Track::video(CodecId::Vp8, self.size)).unwrap();
        if self.has_sound {
            let mut track = Track::audio(CodecId::Opus, 48_000.0, 1);
            track.codec_private = Some(b"OpusHead\x01\x01\0\0\x80\xBB\0\0\0\0\0".to_vec());
            header.add_track(track).unwrap();
        }
        header.add_track(Track::text(TextKind::Metadata)).unwrap();
        header.chapters.push(Chapter::new(SECOND, "chapter"));
        header.tags.push(Tag::new("KEY", "value"));
        header
    }

    /// Ten pictures and fifty packets of sound per second, and an event each 7 seconds.
    fn encode(&self) -> Vec<u8> {
        let header = self.header();
        let number = |index| header.track_number(index).unwrap();
        let (video, sound, events) = (number(0), number(1), number(header.tracks.len() - 1));
        let mut muxer = if self.is_live {
            Muxer::new_live(Cursor::new(Vec::new()), header).unwrap()
        } else {
            Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap()
        };
        for index in 0..self.seconds * 50 {
            let timestamp_ns = index * 20 * MS;
            if index % 5 == 0 {
                let is_keyframe = index % (50 * self.keyframes) == 0;
                let data = picture(index / 5, is_keyframe, self.size);
                muxer
                    .write_frame(frame(video, timestamp_ns, is_keyframe, &data))
                    .unwrap();
            }
            if self.has_sound {
                let data = [&[31 << 3], format!("sound {index}").as_bytes()].concat();
                muxer.write_frame(frame(sound, timestamp_ns, true, &data)).unwrap();
            }
            if index % 350 == 7 {
                let text = TextCue::new("event");
                muxer.write_text(events, timestamp_ns, Some(SECOND), &text).unwrap();
            }
        }
        muxer.finalize().unwrap().into_inner()
    }
}

/// Returns the frames of a valid file.
fn frames(file: &[u8]) -> Vec<Content> {
    let mut reader = Reader::new(Cursor::new(file)).unwrap();
    let mut frames = Vec::new();
    while let Some(packet) = reader.next_frame().unwrap() {
        let frame = packet.frame;
        let time = frame.timestamp_ns / MS;
        frames.push((frame.track.get(), time, frame.is_keyframe, frame.data.to_vec()));
    }
    frames
}

fn clusters(file: &[u8]) -> Vec<usize> {
    let ids = file.windows(4).enumerate().filter(|(_, bytes)| *bytes == CLUSTER_ID);
    let mut positions: Vec<_> = ids.map(|(position, _)| position).collect();
    // The start of a finished file has this ID in its seek head.
    positions.retain(|position| file[position + 4] <= 1);
    positions
}

fn find(file: &[u8], bytes: &[u8]) -> usize {
    file.windows(bytes.len()).position(|part| part == bytes).unwrap()
}

/// Checks a file and repairs it. Returns the problems, without the one of live recordings, and the frames of the copy.
fn repair_with(mut recovery: Recovery<Cursor<&[u8]>>) -> (Vec<Problem>, Vec<Content>) {
    let mut problems = recovery.check().unwrap();
    let (copy, same_problems) = recovery.repair(Cursor::new(Vec::new())).unwrap();
    assert_eq!(problems, same_problems);
    problems.retain(|problem| problem.kind != ProblemKind::Unfinished);

    let copy = copy.into_inner();
    let mut again = Recovery::new(Cursor::new(&copy[..])).unwrap().check().unwrap();
    // Nothing can fill these.
    again.retain(|problem| problem.kind != ProblemKind::SoundGap);
    assert_eq!(again, []);
    (problems, frames(&copy))
}

fn repair(file: &[u8]) -> (Vec<Problem>, Vec<Content>) {
    repair_with(Recovery::new(Cursor::new(file)).unwrap())
}

fn kinds(problems: &[Problem]) -> Vec<ProblemKind> {
    problems.iter().map(|problem| problem.kind).collect()
}

/// Checks that the copy has all the frames, except between two times in milliseconds, where some can be missing.
fn assert_complete_except(actual: &[Content], original: &[u8], from: u64, to: u64) {
    let original = frames(original);
    let is_out = |(_, time, ..): &&Content| *time < from || *time >= to;
    let expected: Vec<_> = original.iter().filter(is_out).collect();
    let actual_out: Vec<_> = actual.iter().filter(is_out).collect();
    assert!(actual_out == expected, "{} and {}", actual_out.len(), expected.len());
    assert!(actual.iter().all(|frame| original.contains(frame)));
}

#[test]
fn good_files_have_no_problem() {
    for source in [SOURCE, FINISHED] {
        for has_sound in [true, false] {
            let file = Source { has_sound, ..source }.encode();
            let (problems, copy) = repair(&file);
            assert_eq!(problems, []);
            assert!(copy == frames(&file));
        }
    }
    for (name, file) in comparable_recordings() {
        let problems = Recovery::new(Cursor::new(&file)).unwrap().check().unwrap();
        let is_damaged = problems.iter().any(|problem| {
            matches!(
                problem.kind,
                ProblemKind::DamagedData | ProblemKind::DamagedHeader | ProblemKind::Truncated
            )
        });
        let is_expected = [
            "damaged cluster",
            "damaged live cluster",
            "damaged timecode at the end of the file",
            "timecode cut by the end of the file",
            "unknown track",
            "empty second block",
            "uneven fixed lacing",
            "too long lacing",
            "colour with an unknown element",
        ]
        .contains(&name);
        assert_eq!(is_damaged, is_expected, "{name}: {problems:?}");
    }
}

#[test]
fn live_recording_is_only_unfinished() {
    let file = SOURCE.encode();
    let problems = Recovery::new(Cursor::new(&file)).unwrap().check().unwrap();
    assert_eq!(kinds(&problems), [ProblemKind::Unfinished]);
}

#[test]
fn copy_is_complete() {
    let file = SOURCE.encode();
    let mut recovery = Recovery::new(Cursor::new(&file)).unwrap();
    assert_eq!(recovery.header().unwrap().tracks.len(), 3);
    let (copy, _) = recovery.repair(Cursor::new(Vec::new())).unwrap();
    let mut reader = Reader::new(copy).unwrap();
    assert_eq!(reader.duration_ns(), Some(60 * SECOND));
    assert_eq!(reader.seek(33 * SECOND).unwrap(), Some(30 * SECOND));
    let header = reader.header();
    assert_eq!(header.title.as_deref(), Some(&b"title"[..]));
    assert_eq!(header.chapters.len(), 1);
    assert_eq!(header.tags.len(), 1);
}

#[test]
fn missing_end_is_found() {
    for source in [SOURCE, FINISHED] {
        let file = source.encode();
        let cluster = clusters(&file)[6];
        for len in [cluster + 1_000, cluster + 1_001, cluster + 2] {
            let (problems, copy) = repair(&file[..len]);
            assert_eq!(kinds(&problems), [ProblemKind::Truncated], "{len}");
            let problem = problems[0];
            assert_eq!(problem.offset + problem.size, len as u64);
            let last = copy.last().unwrap().1;
            assert_eq!(problem.time_ns / MS, last);
            assert!((29_900..31_000).contains(&last), "{last}");
            // Only a finished file tells how much is lost.
            let end = (problem.time_ns + problem.duration_ns) / MS;
            assert_eq!(end, if source.is_live { last } else { 59_980 });
            assert_complete_except(&copy, &file, last + 1, u64::MAX);
        }

        // The size of a file is often written before its data.
        let zeros = [&file[..cluster + 1_000], &[0; 5_000]].concat();
        let (problems, copy) = repair(&zeros);
        assert_eq!(problems.len(), 1);
        assert_complete_except(&copy, &file, 29_900, u64::MAX);
        assert!(copy.last().unwrap().1 >= 30_000);
    }
}

#[test]
fn copy_goes_on_after_a_damaged_part() {
    for source in [SOURCE, FINISHED] {
        let file = source.encode();
        let start = clusters(&file)[6];
        let with = |change: &dyn Fn(&mut Vec<u8>)| {
            let mut file = file.clone();
            change(&mut file);
            file
        };
        let damaged = [
            with(&|file| file[start + 1_000..start + 3_000].fill(0)),
            with(&|file| file[start + 1_000..start + 1_500].fill(0xFF)),
            with(&|file| drop(file.drain(start + 1_000..start + 1_777))),
            with(&|file| drop(file.splice(start + 1_000..start + 1_000, [0x55; 100]))),
            with(&|file| file[start] = 0),
        ];
        for (index, damaged) in damaged.iter().enumerate() {
            let (problems, copy) = repair(damaged);
            let problem = problems.iter().find(|problem| problem.kind == ProblemKind::DamagedData);
            let problem = problem.unwrap_or_else(|| panic!("{index}: {problems:?}"));
            // It goes on at the next cluster.
            let time = problem.time_ns / MS;
            assert!((29_900..31_000).contains(&time), "{index}: {problem:?}");
            let end = (problem.time_ns + problem.duration_ns) / MS;
            assert!((34_980..=35_000).contains(&end), "{index}: {problem:?}");
            let next = usize::try_from(problem.offset + problem.size).unwrap();
            assert_eq!(damaged[next..next + 4], CLUSTER_ID, "{index}");
            assert_complete_except(&copy, &file, time, end);
        }
    }
}

#[test]
fn wrong_size_loses_nothing() {
    let file = FINISHED.encode();
    let start = clusters(&file)[6];
    for size in [100, 50_000, 10_000_000u32] {
        let mut damaged = file.clone();
        damaged[start + 8..start + 12].copy_from_slice(&size.to_be_bytes());
        let (problems, copy) = repair(&damaged);
        assert_eq!(kinds(&problems), [ProblemKind::DamagedData], "{size}");
        assert_eq!((problems[0].offset, problems[0].size), (start as u64, 0), "{size}");
        assert!(copy == frames(&file), "{size}");
    }
}

#[test]
fn pictures_wait_for_a_keyframe() {
    // Clusters start at 0, 30, 45, 75 and 90 seconds, and the one at 75 seconds has no keyframe.
    let source = Source {
        seconds: 100,
        keyframes: 45,
        ..SOURCE
    };
    let file = source.encode();
    let starts = clusters(&file);
    assert_eq!(starts.len(), 5);
    let mut damaged = file.clone();
    damaged[starts[2] + 500..starts[2] + 900].fill(0);
    let (problems, copy) = repair(&damaged);
    assert_eq!(
        kinds(&problems),
        [ProblemKind::DamagedData, ProblemKind::MissingKeyframe]
    );
    let lost = problems[1];
    assert_eq!((lost.time_ns, lost.duration_ns), (75 * SECOND, 15 * SECOND), "{lost:?}");
    let has = |track: u8, from: u64, to: u64| {
        let is_in = |(number, time, ..): &&Content| *number == track && (from..to).contains(time);
        copy.iter().filter(is_in).count()
    };
    assert_eq!((has(1, 75_000, 90_000), has(1, 90_000, 100_000)), (0, 100));
    // Sound and events do not need it.
    assert_eq!((has(2, 75_000, 90_000), has(3, 75_000, 90_000)), (750, 2));

    // The first keyframe is lost.
    let mut damaged = file;
    damaged[starts[0] + 20..starts[0] + 200].fill(0);
    let (problems, copy) = repair(&damaged);
    assert_eq!(
        kinds(&problems),
        [ProblemKind::DamagedData, ProblemKind::MissingKeyframe]
    );
    assert_eq!(copy.iter().find(|frame| frame.0 == 1).unwrap().1, 45_000);
}

#[test]
fn wrong_times_are_corrected() {
    let source = Source {
        has_sound: false,
        ..SOURCE
    };
    let file = source.encode();
    let start = clusters(&file)[6];
    let timecode = start + 12;
    assert_eq!(file[timecode..timecode + 4], [0xE7, 0x82, 0x75, 0x30]);
    for bytes in [[0x00, 0x30], [0xF5, 0x30]] {
        let mut damaged = file.clone();
        damaged[timecode + 2..timecode + 4].copy_from_slice(&bytes);
        let (problems, copy) = repair(&damaged);
        assert_eq!(kinds(&problems), [ProblemKind::WrongTime]);
        // The pictures follow the previous one.
        assert_eq!(problems[0].time_ns, 29_900 * MS);
        let expected: Vec<_> = frames(&file).into_iter().map(|(.., data)| data).collect();
        let actual: Vec<_> = copy.iter().map(|(.., data)| data.clone()).collect();
        assert!(actual == expected);
        assert_complete_except(
            &copy
                .into_iter()
                .filter(|frame| !(29_900..35_000).contains(&frame.1))
                .collect::<Vec<_>>(),
            &file,
            29_900,
            35_000,
        );
    }

    // A single picture.
    let block = start + find(&file[start..], b"picture 310");
    let relative = block - 3 - 3;
    assert_eq!(file[relative..relative + 2], 1_000u16.to_be_bytes());
    for bytes in [[0x43, 0xE8], [0xC3, 0xE8]] {
        let mut damaged = file.clone();
        damaged[relative..relative + 2].copy_from_slice(&bytes);
        let (problems, copy) = repair(&damaged);
        assert_eq!(kinds(&problems), [ProblemKind::WrongTime]);
        let mut expected = frames(&file);
        let wrong = expected
            .iter_mut()
            .find(|frame| frame.3.ends_with(&picture(310, false, SIZE)));
        wrong.unwrap().1 = 30_900;
        assert!(copy == expected);
    }
}

#[test]
fn copy_stops_at_another_recording() {
    for source in [SOURCE, FINISHED] {
        let file = source.encode();
        let first = clusters(&file)[0];
        for other in [&file[..], &file[first..]] {
            let both = [&file, other].concat();
            let (problems, copy) = repair(&both);
            assert_eq!(kinds(&problems), [ProblemKind::AnotherRecording]);
            assert_eq!(problems[0].offset, file.len() as u64);
            assert!(copy == frames(&file));
        }
    }
    let extra = [&FINISHED.encode(), &b"something else"[..]].concat();
    let (problems, copy) = repair(&extra);
    assert_eq!(kinds(&problems), [ProblemKind::ExtraBytes]);
    assert_eq!(problems[0].size, 14);
    assert!(copy == frames(&extra));
}

#[test]
fn index_is_checked() {
    let file = FINISHED.encode();
    let cues = file.windows(4).rposition(|id| id == [0x1C, 0x53, 0xBB, 0x6B]).unwrap();
    // The position of a cluster in the last cue.
    let position = file.windows(1).rposition(|id| id == [0xF1]).unwrap() + 3;
    assert!(position > cues);
    let mut wrong = file.clone();
    wrong[position] ^= 0x10;
    let (problems, copy) = repair(&wrong);
    assert_eq!(kinds(&problems), [ProblemKind::WrongIndex]);
    assert_eq!(problems[0].offset, cues as u64);
    assert!(copy == frames(&file));

    // Another element takes its place.
    let mut missing = file;
    missing[cues..cues + 4].copy_from_slice(&[0x12, 0x54, 0xC3, 0x67]);
    assert_eq!(kinds(&repair(&missing).0), [ProblemKind::NoIndex]);
}

#[test]
fn header_of_another_recording_can_be_used() {
    let file = SOURCE.encode();
    let other = Source { seconds: 1, ..FINISHED }.encode();
    let first = clusters(&file)[0];
    let tracks = find(&file, &TRACKS_ID);
    let mut damaged = file.clone();
    damaged[tracks + 8..tracks + 24].fill(0);

    for damaged in [&file[first - 5..], &file[500..], &damaged] {
        let mut recovery = Recovery::new(Cursor::new(damaged)).unwrap();
        assert!(recovery.header().is_none());
        assert_eq!(kinds(&recovery.check().unwrap()), [ProblemKind::DamagedHeader]);
        let error = recovery.repair(Cursor::new(Vec::new())).unwrap_err();
        assert!(
            matches!(error, RemuxError::Parse(ParseError::Invalid { .. })),
            "{error:?}"
        );

        let recovery = Recovery::with_header_of(Cursor::new(damaged), Cursor::new(&other)).unwrap();
        // What describes the other recording is not used.
        assert_eq!(recovery.header().unwrap().title, None);
        assert_eq!(recovery.header().unwrap().chapters, []);
        let (problems, copy) = repair_with(recovery);
        assert_eq!(problems[0].kind, ProblemKind::DamagedHeader);
        assert_complete_except(
            &copy,
            &file,
            0,
            if damaged.len() < file.len() - first { 5_000 } else { 0 },
        );
    }
}

#[test]
fn header_is_found_after_damage() {
    let file = SOURCE.encode();
    let first = clusters(&file)[0];
    let tags = file[..first]
        .windows(4)
        .rposition(|id| id == [0x12, 0x54, 0xC3, 0x67])
        .unwrap();
    // Before and after the information and the tracks.
    for position in [10, tags] {
        let mut damaged = file.clone();
        damaged[position..position + 4].fill(0);
        let (problems, copy) = repair(&damaged);
        assert_eq!(kinds(&problems), [ProblemKind::DamagedHeader]);
        assert!(copy == frames(&file));
    }
}

#[test]
fn wrong_header_is_refused() {
    let file = SOURCE.encode();
    let open = |file: &[u8], other: &[u8]| {
        let recovery = Recovery::with_header_of(Cursor::new(file.to_vec()), Cursor::new(other.to_vec()));
        recovery.map(|_| ()).map_err(|error| match error {
            RemuxError::WrongHeader(mismatch) => mismatch,
            error => panic!("{error:?}"),
        })
    };
    let other_size = Source {
        size: Dimensions::new(320, 200),
        ..SOURCE
    };
    let no_sound = Source {
        has_sound: false,
        ..SOURCE
    };
    let mut other_codec = file.clone();
    let codec = find(&other_codec, b"V_VP8") + 4;
    other_codec[codec] = b'9';

    // Whether the header of the file can be read or not.
    for damaged in [&file[..], &file[500..]] {
        assert_eq!(open(damaged, &file), Ok(()));
        for other in [&other_size.encode(), &other_codec] {
            assert!(matches!(open(damaged, other), Err(Mismatch::Video(_))));
        }
    }
    assert!(matches!(open(&file, &no_sound.encode()), Err(Mismatch::Video(_))));

    // A track that cannot be read comes from the other file.
    let mut unknown_track = file.clone();
    let track_type = find(&file, &[0x83, 0x81, 1]) + 2;
    unknown_track[track_type] = 0x21;
    let recovery = Recovery::with_header_of(Cursor::new(&unknown_track[..]), Cursor::new(&file)).unwrap();
    assert!(repair_with(recovery).1 == frames(&file));
}

#[test]
fn hole_in_the_sound_is_found() {
    let mut header = SegmentHeader::new("test");
    let video = header.add_track(Track::video(CodecId::Vp8, SIZE)).unwrap();
    let sound = header.add_track(Track::audio(CodecId::Opus, 48_000.0, 1)).unwrap();
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
    // Nothing changes on the screen, and the sound stops for 400 ms, then for 2 seconds.
    for (track, time, is_keyframe) in [
        (video, 0, true),
        (sound, 0, true),
        (sound, 20, true),
        (sound, 440, true),
        (sound, 2_460, true),
        (video, 20_000, false),
    ] {
        muxer
            .write_frame(frame(track, time * MS, is_keyframe, &[31 << 3, 0]))
            .unwrap();
    }
    let file = muxer.finalize().unwrap().into_inner();
    let problems = Recovery::new(Cursor::new(&file)).unwrap().check().unwrap();
    assert_eq!(kinds(&problems), [ProblemKind::SoundGap]);
    assert_eq!((problems[0].time_ns, problems[0].duration_ns), (460 * MS, 2_000 * MS));
}

#[test]
fn caller_can_check_the_pictures() {
    let file = SOURCE.encode();
    let mut recovery = Recovery::new(Cursor::new(&file)).unwrap();
    let mut count = 0;
    let mut is_right = |track: &Track, packet: xmf_webm::Packet<'_>| {
        assert!(track.is_video());
        count += 1;
        // Until the next keyframe, for instance.
        !(12 * SECOND..15 * SECOND).contains(&packet.frame.timestamp_ns)
    };
    let problems = recovery.check_pictures(&mut is_right).unwrap();
    let (copy, same) = recovery
        .repair_and_check_pictures(Cursor::new(Vec::new()), &mut is_right)
        .unwrap();
    assert_eq!(problems, same);
    assert_eq!(count, 2 * 600);
    assert_eq!(kinds(&problems), [ProblemKind::Unfinished, ProblemKind::InvalidPicture]);
    assert_eq!(
        (problems[1].time_ns, problems[1].duration_ns),
        (12 * SECOND, 3 * SECOND)
    );
    // The next pictures can need them.
    assert!(frames(&copy.into_inner()) == frames(&file));
}

#[test]
fn damaged_pictures_can_be_left_out() {
    let file = SOURCE.encode();
    let repair = |wrong: &[u64]| {
        let mut recovery = Recovery::new(Cursor::new(&file)).unwrap();
        let mut last = None;
        let (copy, problems) = recovery
            .repair_without_invalid_pictures(Cursor::new(Vec::new()), |_, packet| {
                let time = packet.frame.timestamp_ns / MS;
                // It never receives what comes after a damaged picture.
                assert!(last.is_none() || packet.frame.is_keyframe, "{time}");
                last = Some(time).filter(|time| wrong.contains(time));
                last.is_none()
            })
            .unwrap();
        let mut copy = Recovery::new(Cursor::new(copy.into_inner())).unwrap();
        assert_eq!(copy.check().unwrap(), []);
        let (copy, _) = copy.repair(Cursor::new(Vec::new())).unwrap();
        let copy = copy.into_inner();
        let reader = Reader::new(Cursor::new(&copy)).unwrap();
        assert_eq!(reader.duration_ns(), Some(60 * SECOND));
        let problems: Vec<_> = problems
            .iter()
            .filter(|problem| problem.kind != ProblemKind::Unfinished)
            .map(|problem| {
                assert_eq!(problem.kind, ProblemKind::InvalidPicture);
                assert!(problem.size > 0);
                (problem.time_ns / MS, problem.duration_ns / MS)
            })
            .collect();
        (problems, frames(&copy))
    };
    let without = |ranges: &[(u64, u64)]| {
        let is_lost = |frame: &Content| {
            let is_inside = |(start, end): &(u64, u64)| (*start..*end).contains(&frame.1);
            frame.0 == 1 && ranges.iter().any(is_inside)
        };
        let mut frames = frames(&file);
        frames.retain(|frame| !is_lost(frame));
        frames
    };

    assert_eq!(repair(&[]), (vec![], frames(&file)));
    // Two places, the second one with a keyframe that is damaged too.
    let (problems, copy) = repair(&[12_300, 31_000, 35_000]);
    assert_eq!(problems, [(12_300, 2_700), (31_000, 9_000)]);
    assert!(copy == without(&[(12_300, 15_000), (31_000, 40_000)]));
    // The start and the end.
    let (problems, copy) = repair(&[0, 58_000]);
    assert_eq!((problems[0], problems[1].0), ((0, 5_000), 58_000));
    assert!((1_900..=2_000).contains(&problems[1].1), "{problems:?}");
    assert!(copy == without(&[(0, 5_000), (58_000, 60_000)]));
}

#[test]
fn nothing_is_left_when_all_the_pictures_are_damaged() {
    let mut header = SegmentHeader::new("test");
    let video = header.add_track(Track::video(CodecId::Vp8, SIZE)).unwrap();
    let mut muxer = Muxer::new_live(Cursor::new(Vec::new()), header).unwrap();
    for index in 0..10 {
        let data = picture(index, index == 0, SIZE);
        muxer
            .write_frame(frame(video, index * 100 * MS, index == 0, &data))
            .unwrap();
    }
    let file = muxer.finalize().unwrap();
    let mut recovery = Recovery::new(file).unwrap();
    let result = recovery.repair_without_invalid_pictures(Cursor::new(Vec::new()), |_, _| false);
    assert!(matches!(result, Err(RemuxError::NothingToCopy)));
}

#[test]
fn files_can_be_checked_and_repaired() {
    let dir = TempDir::new("repair");
    let path = |name| dir.join(name);
    let file = SOURCE.encode();
    fs::write(path("damaged.webm"), &file[500..]).unwrap();
    fs::write(path("other.webm"), &file).unwrap();
    fs::write(path("text.webm"), "This is not a recording.").unwrap();
    let other = path("other.webm");

    assert_eq!(check_file(&other).unwrap().len(), 1);
    assert_eq!(
        kinds(&check_file(path("damaged.webm")).unwrap()),
        [ProblemKind::DamagedHeader]
    );
    assert!(matches!(check_file(path("text.webm")), Err(RemuxError::Parse(_))));
    assert!(matches!(check_file(path("missing.webm")), Err(RemuxError::Open(_))));

    // Nothing is written when this fails.
    let output = path("output.webm");
    repair_file(path("damaged.webm"), &output, None).unwrap_err();
    repair_file(path("text.webm"), &output, Some(&other)).unwrap_err();
    assert!(!output.exists());
    for input in ["damaged.webm", "other.webm"] {
        let error = repair_file(path("damaged.webm"), path(input), Some(&other)).unwrap_err();
        assert!(matches!(error, RemuxError::Open(_)), "{error:?}");
    }
    assert!(fs::read(&other).unwrap() == file);
    assert!(fs::read(path("damaged.webm")).unwrap() == file[500..]);

    let problems = repair_file(path("damaged.webm"), &output, Some(&other)).unwrap();
    assert_eq!(kinds(&problems), [ProblemKind::DamagedHeader]);
    assert_eq!(check_file(&output).unwrap(), []);
}

#[test]
fn any_damage_gives_a_good_copy() {
    let mut random = Random(16);
    for source in [SOURCE, FINISHED] {
        let file = Source { seconds: 12, ..source }.encode();
        for _ in 0..150 {
            let mut damaged = file.clone();
            for _ in 0..=random.below(3) {
                let start = random.below(damaged.len());
                let end = (start + (1 << random.below(12))).min(damaged.len());
                match random.below(4) {
                    0 => damaged[start..end].fill(0),
                    1 => damaged[start..end].iter_mut().for_each(|byte| *byte = random.byte()),
                    2 => drop(damaged.drain(start..end)),
                    _ => damaged.truncate(start.max(1)),
                }
            }
            let Ok(recovery) = Recovery::with_header_of(Cursor::new(&damaged[..]), Cursor::new(&file)) else {
                continue;
            };
            let mut recovery = recovery;
            if recovery.repair(Cursor::new(Vec::new())).is_ok() {
                repair_with(recovery);
            }
        }
    }
}

/// Checks that the copy only has frames of the original, and returns them without encryption.
fn decrypted_frames(copy: &[u8], original: &[u8]) -> Vec<Content> {
    let originals: std::collections::HashSet<_> = stored(original).into_iter().collect();
    assert!(stored(copy).iter().all(|frame| originals.contains(frame)));
    frames(&change_key(copy, None))
}

#[test]
fn encrypted_recordings_are_repaired_without_the_key() {
    // Encryption makes some packets of sound longer, but only once.
    let clear = change_key(&change_key(&FINISHED.encode(), Some(KEY_ID)), None);
    let encrypted = change_key(&clear, Some(KEY_ID));
    assert_eq!(Recovery::new(Cursor::new(&encrypted[..])).unwrap().check().unwrap(), []);

    let start = clusters(&encrypted)[6];
    let mut damaged = encrypted.clone();
    damaged[start + 1_000..start + 3_000].fill(0);
    for damaged in [&damaged[..], &encrypted[..encrypted.len() / 2]] {
        let mut recovery = Recovery::new(Cursor::new(damaged)).unwrap();
        let is_right = |_: &Track, _: xmf_webm::Packet<'_>| panic!("encrypted pictures cannot be checked");
        let (copy, problems) = recovery
            .repair_and_check_pictures(Cursor::new(Vec::new()), is_right)
            .unwrap();
        assert_eq!(problems, recovery.check().unwrap());
        let problem = problems[0];
        assert!(matches!(
            problem.kind,
            ProblemKind::DamagedData | ProblemKind::Truncated
        ));
        let copy = copy.into_inner();
        let frames = decrypted_frames(&copy, &encrypted);
        let time = problem.time_ns / MS;
        assert_complete_except(&frames, &clear, time, time + problem.duration_ns.max(60 * SECOND) / MS);
        assert!(frames.iter().any(|frame| frame.1 + 100 >= time));
    }

    // A hole in the sound.
    let mut source = Reader::new(Cursor::new(&encrypted[..])).unwrap();
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), SOURCE.header()).unwrap();
    source.add_cipher(KEY_ID, crate::encryption::TestCipher(7));
    while let Some(packet) = source.next_frame().unwrap() {
        let is_missing = (10 * SECOND..11 * SECOND).contains(&packet.frame.timestamp_ns);
        if packet.frame.track.get() != 3 && !(packet.frame.track.get() == 2 && is_missing) {
            muxer.write_frame(packet.frame).unwrap();
        }
    }
    let file = change_key(&muxer.finalize().unwrap().into_inner(), Some(KEY_ID));
    let problems = Recovery::new(Cursor::new(&file[..])).unwrap().check().unwrap();
    assert_eq!(kinds(&problems), [ProblemKind::SoundGap]);
    assert_eq!((problems[0].time_ns, problems[0].duration_ns), (10 * SECOND, SECOND));
}

#[test]
fn header_of_an_encrypted_recording_can_be_used() {
    let clear = SOURCE.encode();
    let encrypted = change_key(&clear, Some(KEY_ID));
    let other_key = change_key(&clear, Some(OTHER_ID));
    let open =
        |file: &[u8], other: &[u8]| Recovery::with_header_of(Cursor::new(file.to_vec()), Cursor::new(other.to_vec()));
    let is_refused = |result: Result<Recovery<_>, RemuxError>, is_encryption: bool| match result {
        Err(RemuxError::WrongHeader(mismatch)) => {
            assert_eq!(matches!(mismatch, Mismatch::Encryption(_)), is_encryption);
        }
        result => panic!("{result:?}"),
    };

    let damaged = &encrypted[500..];
    let (copy, _) = open(damaged, &encrypted)
        .unwrap()
        .repair(Cursor::new(Vec::new()))
        .unwrap();
    assert!(decrypted_frames(&copy.into_inner(), &encrypted).len() > 3_000);
    // Frames that are not encrypted must not be in a track that tells that they are, nor the other way around.
    is_refused(open(&clear[500..], &encrypted), true);
    is_refused(open(damaged, &clear), false);
    for other in [&clear, &other_key] {
        is_refused(open(&encrypted, other), true);
    }
}
