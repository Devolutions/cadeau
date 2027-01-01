//! Tests of the cuts, joins and splits of any file.

use std::fs;
use std::io::Cursor;
use std::path::PathBuf;

use xmf_mp4::file::{
    copy_file, cut_file, join_files, split_file, CopyOptions, CutStart, FileError, Layout, MediaKind, Mismatch, Movie,
    Reader, SplitLimits, WriteError,
};
use xmf_mp4::{remux_file, Recording};

use crate::foreign::{ints, make_box};
use crate::outputs::TempDir;
use crate::reader::{audio_entry, file, packets, read, sizes, video_entry, TestTrack, DATA_START};
use crate::streams::{header, mux, small_frames};

/// Which packet is played during each millisecond, or nothing.
type Played = Vec<Option<Vec<u8>>>;

const MS: u64 = 1_000_000;

/// How long the test file is, in milliseconds.
const DURATION: usize = 4000;

/// How the frames of a group are shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Group {
    /// A group starts with its key frame.
    Closed,
    /// Two frames come before the key frame, and need the previous group.
    Open,
}

impl Group {
    /// Positions at which the frames are shown, in the order of the file.
    fn order(self) -> [u32; 10] {
        match self {
            Self::Closed => [0, 3, 1, 2, 6, 4, 5, 9, 7, 8],
            Self::Open => [2, 0, 1, 5, 3, 4, 8, 6, 7, 9],
        }
    }
}

/// Adds the packets of a track to the data, and returns its tables. They have a duration, a composition offset and data.
fn add_track(data: &mut Vec<u8>, samples: &[(u32, u32, Vec<u8>)], keyframes: &[u32]) -> Vec<Vec<u8>> {
    let len = |value: usize| u32::try_from(value).expect("small table");
    let offset = DATA_START + len(data.len());
    let lens: Vec<u32> = samples.iter().map(|sample| len(sample.2.len())).collect();
    let runs = |value: fn(&(u32, u32, Vec<u8>)) -> u32| {
        let runs = samples.iter().flat_map(|sample| ints(&[1, value(sample)]));
        [ints(&[0, len(samples.len())]), runs.collect()].concat()
    };
    let mut tables = vec![
        make_box(b"stts", &[&runs(|sample| sample.0)]),
        make_box(b"ctts", &[&runs(|sample| sample.1)]),
        make_box(b"stsc", &[&ints(&[0, 1, 1, len(samples.len()), 1])]),
        make_box(b"stco", &[&ints(&[0, 1, offset])]),
        sizes(&lens),
    ];
    if !keyframes.is_empty() {
        tables.push(make_box(
            b"stss",
            &[&ints(&[0, len(keyframes.len())]), &ints(keyframes)],
        ));
    }
    samples.iter().for_each(|sample| data.extend_from_slice(&sample.2));
    tables
}

fn edit_list(edits: &[u32]) -> Vec<u8> {
    let count = u32::try_from(edits.len() / 3).expect("small table");
    make_box(b"edts", &[&make_box(b"elst", &[&ints(&[0, count]), &ints(edits)])])
}

/// Returns a file with a video of 25 frames per second that has a key frame every 400 ms, compressed sound, a text every 500 ms, and
/// two chapters. `name` is in all the packets.
fn movie(name: u8, group: Group) -> Vec<u8> {
    late_movie(name, group, 0)
}

/// Returns the same file, with nothing at the start for some hundredths of a second.
fn late_movie(name: u8, group: Group, empty: u32) -> Vec<u8> {
    let edits = |media_time| {
        let nothing = [empty, u32::MAX, 1 << 16];
        let nothing = nothing.into_iter().filter(|_| empty > 0);
        edit_list(&nothing.chain([400, media_time, 1 << 16]).collect::<Vec<_>>())
    };
    let mut data = Vec::new();
    let mut frames = Vec::new();
    for number in 0..100u32 {
        let position = usize::try_from(number % 10).expect("small number");
        let shown = number - number % 10 + group.order()[position];
        let bytes = vec![b'v', name, u8::try_from(shown).expect("small number")];
        // Two frames wait for the first one that is shown.
        frames.push((40, (shown + 2 - number) * 40, bytes));
    }
    let keyframes: Vec<u32> = (0..10).map(|number| number * 10 + 1).collect();
    let tables = add_track(&mut data, &frames, &keyframes);
    let mut video = TestTrack::new(1, b"vide", video_entry(b"hvc1", &[]), &tables);
    video.extras = edits(80);

    // The decoder has a delay of 30 ms.
    let packets = (0..=201u8).map(|number| (20, 0, vec![b'a', name, number]));
    let tables = add_track(&mut data, &packets.collect::<Vec<_>>(), &[]);
    let mut sound = TestTrack::new(2, b"soun", audio_entry(b"mp4a", 0, 16, &[]), &tables);
    sound.extras = edits(30);
    sound.language = 0x15C7;

    let texts = (0..8u8).map(|number| (500, 0, vec![b't', name, number]));
    let tables = add_track(&mut data, &texts.collect::<Vec<_>>(), &[]);
    let mut text = TestTrack::new(
        3,
        b"sbtl",
        make_box(b"tx3g", &[&[0, 0, 0, 0, 0, 0, 0, 1], &[0; 30]]),
        &tables,
    );

    if empty > 0 {
        text.extras = edits(0);
    }

    let chapter = |seconds: u64, title: &[u8]| {
        let len = u8::try_from(title.len()).expect("short title");
        [&(seconds * 10_000_000).to_be_bytes()[..], &[len], title].concat()
    };
    let list = [
        &[1, 0, 0, 0, 0, 0, 0, 0, 2][..],
        &chapter(0, b"First"),
        &chapter(2, b"Second"),
    ]
    .concat();
    let chapters = make_box(b"udta", &[&make_box(b"chpl", &[&list])]);
    file(&data, &[video, sound, text], &chapters)
}

/// Returns what each track plays, and checks that the reader hides what is not played.
fn played(data: &[u8]) -> Vec<Played> {
    let mut reader = read(data.to_vec());
    assert!(reader.damage().is_none(), "{:?}", reader.damage());
    // Without the edit lists, the times are those of the packets.
    let mut plain = data.to_vec();
    while let Some(position) = plain.windows(4).position(|kind| kind == b"elst") {
        plain[position..position + 4].copy_from_slice(b"free");
    }
    let mut plain = read(plain);
    let raw = packets(&mut plain);

    let timescales: Vec<_> = reader.tracks().iter().map(|track| track.timescale).collect();
    let mut tracks = Vec::new();
    let mut track_numbers = Vec::new();
    for (position, track) in reader.tracks().iter().enumerate() {
        let raw: Vec<_> = raw.iter().filter(|packet| packet.0 == position).collect();
        let to_ms = |time: u64, timescale: u32| {
            let time = time * 1000 / u64::from(timescale);
            usize::try_from(time).expect("short file")
        };
        // The media time during each millisecond.
        let mut times = Vec::new();
        for edit in &track.edits {
            let len = to_ms(edit.duration, reader.info().timescale);
            let start = edit.media_time.map(|time| to_ms(time, track.timescale));
            times.extend((0..len).map(|ms| Some(start? + ms)));
        }
        if track.edits.is_empty() {
            let end = raw
                .iter()
                .map(|packet| packet.2 + i64::from(packet.3))
                .max()
                .unwrap_or(0);
            times.extend((0..to_ms(u64::try_from(end).expect("no edits"), track.timescale)).map(Some));
        }
        let at = |time: Option<usize>| {
            let time = i64::try_from(time?).expect("short file") * i64::from(track.timescale) / 1000;
            raw.iter()
                .position(|packet| (packet.2..packet.2 + i64::from(packet.3)).contains(&time))
        };
        let numbers: Vec<Option<usize>> = times.into_iter().map(at).collect();
        let data = numbers.iter().map(|number| Some(raw[(*number)?].5.clone()));
        tracks.push(data.collect::<Played>());
        track_numbers.push(numbers);
    }

    let mut counts = vec![0; tracks.len()];
    while let Some(packet) = reader.next_packet().expect("the packets are in the file") {
        let (track, number) = (packet.track, counts[packet.track]);
        counts[track] += 1;
        let first = track_numbers[track].iter().position(|played| *played == Some(number));
        assert_eq!(first.is_none(), packet.is_hidden, "track {track}, packet {number}");
        if let Some(first) = first {
            let start = packet.presentation_ns / 1_000_000;
            let end = start + i64::from(packet.duration) * 1000 / i64::from(timescales[track]);
            // The start or the end can be hidden.
            let first = i64::try_from(first).expect("short file");
            assert!(
                (start..end).contains(&first),
                "track {track}, packet {number}: {start} to {end}, at {first}"
            );
        }
    }
    tracks
}

fn open(file: &[u8]) -> Movie<Cursor<Vec<u8>>> {
    read(file.to_vec()).into_movie()
}

fn write(mut movie: Movie<Cursor<Vec<u8>>>) -> Vec<u8> {
    movie.write(Vec::new(), Layout::IndexFirst).expect("write")
}

fn join(files: &[Vec<u8>]) -> Vec<u8> {
    let mut joined = open(&files[0]);
    for file in &files[1..] {
        joined.append(open(file)).expect("the files are the same");
    }
    write(joined)
}

fn split(file: &[u8], limits: SplitLimits) -> (Vec<Vec<u8>>, Vec<(u64, u64)>) {
    let directory = TempDir::new(&format!("split_{:?}_{:?}", limits.max_duration_ns, limits.max_size));
    let input = directory.join("input.mp4");
    fs::write(&input, file).expect("write input");
    let path = |number| directory.join(&format!("{number}.mp4"));
    let parts = split_file(&input, limits, path).expect("split");
    let files = (1..=parts.len()).map(|number| fs::read(path(number)).expect("read a part"));
    let times = parts.iter().map(|part| (part.start_ns / MS, part.end_ns / MS));
    (files.collect(), times.collect())
}

/// The payload of a chapter list, without its header.
fn chapters(file: &[u8]) -> Vec<(u64, String)> {
    let Some(start) = file.windows(4).position(|kind| kind == b"chpl") else {
        return Vec::new();
    };
    let mut rest = &file[start + 12..];
    let count = rest[0];
    rest = &rest[1..];
    let mut chapters = Vec::new();
    for _ in 0..count {
        let time = u64::from_be_bytes(rest[..8].try_into().expect("8 bytes"));
        let len = usize::from(rest[8]);
        chapters.push((time / 10_000, String::from_utf8_lossy(&rest[9..9 + len]).into_owned()));
        rest = &rest[9 + len..];
    }
    chapters
}

#[test]
fn a_cut_plays_what_is_between_the_times() {
    for group in [Group::Closed, Group::Open] {
        let original = movie(1, group);
        let all = played(&original);
        assert_eq!(all.iter().map(Vec::len).collect::<Vec<_>>(), [DURATION; 3]);
        let key_offset = if group == Group::Open { 80 } else { 0 };
        for (start, end) in [
            (0, 4000),
            (0, 1),
            (1, 40),
            (437, 1234),
            (480, 800),
            (800, 1200),
            (1999, 2001),
            (3990, 9999),
        ] {
            let end_ms = end.min(4000);
            let mut movie = open(&original);
            let end = (end < 4000).then_some(end * MS);
            let part = movie.cut(start * MS, end, CutStart::Exact).expect("not empty");
            assert_eq!((part.start_ns, part.end_ns), (start * MS, end_ms * MS));
            assert_eq!(movie.duration_ns(), (end_ms - start) * MS);
            let copied = write(movie);
            let range = |start: u64| usize::try_from(start).expect("small")..usize::try_from(end_ms).expect("small");
            let expected: Vec<_> = all.iter().map(|track| track[range(start)].to_vec()).collect();
            assert!(played(&copied) == expected, "{group:?} {start} to {end_ms}");

            // At the key frame before, or at the start if there is none.
            let mut movie = open(&original);
            let part = movie.cut(start * MS, end, CutStart::KeyFrame).expect("not empty");
            let keyframe = (start.max(key_offset) - key_offset) / 400 * 400 + key_offset;
            let keyframe = keyframe.min(start);
            assert_eq!((part.start_ns, part.end_ns), (keyframe * MS, end_ms * MS), "{start}");
            let copied = write(movie);
            let expected: Vec<_> = all.iter().map(|track| track[range(keyframe)].to_vec()).collect();
            assert!(played(&copied) == expected, "{group:?} {keyframe} to {end_ms}");
            // Nothing else of the video is before.
            let first = read(copied)
                .next_packet()
                .expect("read")
                .map(|packet| (packet.track, packet.presentation_time));
            if keyframe >= key_offset {
                assert!(matches!(first, Some((0, 0)) | Some((1, _))), "{first:?}");
            }

            // A copy that was cut can be cut again.
            if end_ms - start > 400 {
                let mut movie = open(&original);
                movie.cut(start * MS, end, CutStart::Exact);
                let mut movie = open(&write(movie));
                movie.cut(200 * MS, Some(400 * MS), CutStart::Exact).expect("not empty");
                let expected: Vec<_> = all.iter().map(|track| track[range(start)][200..400].to_vec()).collect();
                assert!(
                    played(&write(movie)) == expected,
                    "{group:?} {start} to {end_ms}, twice"
                );
            }
        }
        for (start, end) in [(4000, None), (u64::MAX, None), (5, Some(5)), (5, Some(4))] {
            let mut movie = open(&original);
            let result = movie.cut(start.saturating_mul(MS), end.map(|end: u64| end * MS), CutStart::Exact);
            assert_eq!(result, None);
            assert_eq!(movie.duration_ns(), 4000 * MS, "it does not change");
        }
    }
}

#[test]
fn a_cut_only_has_what_it_needs() {
    let mut movie = open(&movie(1, Group::Closed));
    movie
        .cut(1500 * MS, Some(1600 * MS), CutStart::Exact)
        .expect("not empty");
    let copied = write(movie);
    let mut reader = read(copied.clone());
    // 1970-01-01 at the start, and one second more.
    assert_eq!(reader.info().created, Some(2));
    assert_eq!(chapters(&copied), [(0, "First".to_owned())]);
    let numbers: Vec<_> = packets(&mut reader)
        .iter()
        .map(|packet| (packet.0, packet.5[2]))
        .collect();
    let of_track = |track| {
        let packets = numbers.iter().filter(move |packet| packet.0 == track);
        let mut numbers: Vec<_> = packets.map(|packet| packet.1).collect();
        numbers.sort_unstable();
        numbers
    };
    // Up to 1560 ms from the key frame at 1200 ms. The last frame in the order of the file is after the end, and others need it.
    assert_eq!(of_track(0), (30..40).collect::<Vec<_>>());
    // The sound comes from the key frame too.
    assert_eq!(of_track(1), (61..82).collect::<Vec<_>>());
    assert_eq!(of_track(2), [3]);

    let mut movie = open(&self::movie(1, Group::Closed));
    movie.cut(2500 * MS, None, CutStart::KeyFrame).expect("not empty");
    assert_eq!(chapters(&write(movie)), [(0, "Second".to_owned())]);
    let mut movie = open(&self::movie(1, Group::Closed));
    movie.cut(1200 * MS, None, CutStart::KeyFrame).expect("not empty");
    assert_eq!(
        chapters(&write(movie)),
        [(0, "First".to_owned()), (800, "Second".to_owned())]
    );
}

#[test]
fn joined_files_play_one_after_the_other() {
    for group in [Group::Closed, Group::Open] {
        let mut second = open(&movie(2, group));
        second
            .cut(830 * MS, Some(2010 * MS), CutStart::Exact)
            .expect("not empty");
        let files = [movie(1, group), write(second), movie(3, Group::Closed)];
        let joined = join(&files);
        let mut expected = vec![Played::new(); 3];
        for file in &files {
            for (all, track) in expected.iter_mut().zip(played(file)) {
                all.extend(track);
            }
        }
        assert!(played(&joined) == expected, "{group:?}");
        let reader = read(joined.clone());
        assert_eq!(reader.duration_ns(), (4000 + 1180 + 4000) * MS);
        assert_eq!(
            reader
                .tracks()
                .iter()
                .map(|track| track.entries.len())
                .collect::<Vec<_>>(),
            [1; 3]
        );
        let expected = [
            (0, "First"),
            (2000, "Second"),
            (4000, "First"),
            (5170, "Second"),
            (5180, "First"),
            (7180, "Second"),
        ];
        let chapters = chapters(&joined);
        let chapters: Vec<_> = chapters.iter().map(|(time, title)| (*time, title.as_str())).collect();
        assert_eq!(chapters, expected);
        // The same goes for a copy in fragments, whose times go on.
        let fragments = open(&joined)
            .write(Vec::new(), Layout::Fragments { min_duration_ns: 0 })
            .expect("write");
        assert!(read(fragments).duration_ns() >= 9180 * MS);
    }
}

#[test]
fn a_file_that_starts_later_follows_at_once() {
    let files = |empty| {
        [
            movie(1, Group::Open),
            late_movie(2, Group::Open, empty),
            movie(3, Group::Open),
        ]
    };
    let usual = played(&join(&files(0)));
    for empty in [101, 1000, 360_000] {
        let joined = join(&files(empty));
        assert!(played(&joined) == usual, "{empty}");
        // The chapter at 2 s was before the first picture, except in the first case.
        let second = if empty == 101 { 4990 } else { 4000 };
        let times: Vec<_> = chapters(&joined).iter().map(|(time, _)| *time).collect();
        assert_eq!(times, [0, 2000, 4000, second, 8000, 10_000]);
    }
    // A short time is a part of the recording.
    let joined = played(&join(&files(100)));
    assert!(joined.iter().all(|track| track.len() == 13_000));
    // So is the one at the start of the first file.
    let first = [late_movie(1, Group::Open, 300), movie(2, Group::Open)];
    assert!(played(&join(&first)).iter().all(|track| track.len() == 11_000));
}

#[test]
fn parts_of_a_file_can_be_joined_again() {
    for group in [Group::Closed, Group::Open] {
        let original = movie(1, group);
        let all = played(&original);
        let shift = if group == Group::Open { 80 } else { 0 };
        let by_time = |ms: u64| SplitLimits {
            max_duration_ns: Some(ms * MS),
            max_size: None,
        };
        let by_size = |max_size| SplitLimits {
            max_duration_ns: None,
            max_size: Some(max_size),
        };
        let time = |ms: u64| if ms == 0 || ms == 4000 { ms } else { ms + shift };
        let many: Vec<_> = (0..10)
            .map(|number| (time(number * 400), time(number * 400 + 400)))
            .collect();
        for (limits, expected) in [
            (SplitLimits::default(), Some(vec![(0, 4000)])),
            (by_time(5000), Some(vec![(0, 4000)])),
            (by_time(4000), Some(vec![(0, 4000)])),
            (
                by_time(1700),
                Some(vec![(0, time(1600)), (time(1600), time(3200)), (time(3200), 4000)]),
            ),
            (by_time(1), None),
            (by_size(1), None),
            (by_size(3000), None),
        ] {
            let (files, parts) = split(&original, limits);
            if let Some(expected) = expected {
                assert_eq!(parts, expected, "{limits:?}");
            }
            if limits.max_size == Some(3000) {
                assert!(files.iter().all(|file| file.len() <= 3000));
                assert!((2..5).contains(&files.len()), "{} files", files.len());
            } else if parts.len() > 3 {
                let has_first = group == Group::Open && parts[0] == (0, 80);
                assert_eq!(parts[usize::from(has_first)..].len(), many.len());
                assert_eq!(parts.last(), many.last());
            }
            let mut played_parts = vec![Played::new(); 3];
            for file in &files {
                for (all, track) in played_parts.iter_mut().zip(played(file)) {
                    all.extend(track);
                }
            }
            assert!(played_parts == all, "{group:?} {limits:?}");
            let joined = join(&files);
            assert!(played(&joined) == all, "{group:?} {limits:?}");
            // The video has no frame twice.
            assert_eq!(read(joined).tracks()[0].packet_count(), 100, "{group:?} {limits:?}");
        }
    }
}

#[test]
fn tracks_follow_those_of_the_same_kind() {
    let sound = |id, language, kind: &[u8; 4], name| {
        let mut data = Vec::new();
        let samples = [(1000, 0, vec![b'a', name]), (1000, 0, vec![b'b', name])];
        let tables = add_track(&mut data, &samples, &[]);
        let mut track = TestTrack::new(id, b"soun", audio_entry(kind, 0, 16, &[]), &tables);
        track.language = language;
        (track, data)
    };
    let one = |(track, data): (TestTrack, Vec<u8>)| file(&data, &[track], &[]);
    let two = {
        let ((first, first_data), (mut second, second_data)) =
            (sound(1, 0x15C7, b"mp4a", 1), sound(2, 0x1A41, b"mp4a", 2));
        second.tables = second
            .tables
            .replace(&DATA_START.to_be_bytes(), &(DATA_START + 4).to_be_bytes());
        file(&[first_data, second_data].concat(), &[first, second], &[])
    };
    let mut joined = open(&two);
    joined
        .append(open(&one(sound(9, 0x1A41, b"mp4a", 3))))
        .expect("same codec");
    let copied = write(joined);
    let tracks = played(&copied);
    assert_eq!((tracks[0].len(), tracks[1].len()), (2000, 4000));
    assert_eq!(
        tracks[1][2500],
        Some(vec![b'a', 3]),
        "it follows the one with the same language"
    );

    // The other way, the second track is new.
    let mut joined = open(&one(sound(1, 0x1A41, b"mp4a", 3)));
    joined.append(open(&two)).expect("same codec");
    let copied = write(joined);
    let ids: Vec<_> = read(copied.clone()).tracks().iter().map(|track| track.id).collect();
    assert_eq!(ids, [1, 2]);
    let tracks = played(&copied);
    assert_eq!(tracks[0][2500], Some(vec![b'a', 2]));
    assert_eq!(
        (tracks[1][1999].clone(), tracks[1][2000].clone()),
        (None, Some(vec![b'a', 1]))
    );

    let mut joined = open(&one(sound(1, 0x1A41, b"mp4a", 3)));
    let result = joined.append(open(&one(sound(1, 0x1A41, b"ac-3", 3))));
    assert_eq!(result, Err(Mismatch::Audio));
    assert_eq!(joined.duration_ns(), 2000 * MS, "it does not change");
    let video = |kind: &[u8; 4]| {
        let mut data = Vec::new();
        let tables = add_track(&mut data, &[(40, 0, vec![1])], &[]);
        file(
            &data,
            &[TestTrack::new(1, b"vide", video_entry(kind, &[]), &tables)],
            &[],
        )
    };
    let mut joined = open(&video(b"vp09"));
    assert_eq!(joined.append(open(&video(b"av01"))), Err(Mismatch::Video));
    joined
        .append(open(&one(sound(1, 0x1A41, b"mp4a", 3))))
        .expect("another kind");
    joined.append(open(&video(b"vp09"))).expect("same codec");
    let tracks = played(&write(joined));
    // The first picture stays until the second one.
    assert_eq!(tracks[0].len(), 2080);
    assert!(tracks[0].iter().all(Option::is_some));

    // The first picture of the next file comes after 100 ms.
    let late = {
        let mut data = Vec::new();
        let tables = add_track(&mut data, &[(40, 100, vec![2]), (40, 100, vec![3])], &[]);
        file(
            &data,
            &[TestTrack::new(1, b"vide", video_entry(b"vp09", &[]), &tables)],
            &[],
        )
    };
    let joined = join(&[video(b"vp09"), late.clone(), late]);
    let expected = [(1, 140), (2, 40), (3, 140), (2, 40), (3, 40)];
    let expected = expected.iter().flat_map(|(name, len)| vec![Some(vec![*name]); *len]);
    assert_eq!(played(&joined), [expected.collect::<Played>()]);
    assert_eq!(read(joined).tracks()[0].edits, []);
}

/// Same as `str::replace`, for the first position.
trait Replace {
    fn replace(&self, from: &[u8], to: &[u8]) -> Vec<u8>;
}

impl Replace for Vec<u8> {
    fn replace(&self, from: &[u8], to: &[u8]) -> Vec<u8> {
        let position = self.windows(from.len()).position(|bytes| bytes == from).expect("found");
        [&self[..position], to, &self[position + from.len()..]].concat()
    }
}

#[test]
fn sound_without_compression_is_cut_at_the_sample() {
    let data: Vec<u8> = (0..=255).cycle().take(4 * 3000).collect();
    let tables = [
        make_box(b"stts", &[&ints(&[0, 1, 3000, 1])]),
        make_box(b"stsc", &[&ints(&[0, 1, 1, 3000, 1])]),
        make_box(b"stco", &[&ints(&[0, 1, DATA_START])]),
        make_box(b"stsz", &[&ints(&[0, 4, 3000])]),
    ];
    let track = TestTrack::new(1, b"soun", audio_entry(b"twos", 0, 16, &[]), &tables);
    let original = file(&data, &[track], &[]);
    let cut = |start: u64, end| {
        let mut movie = open(&original);
        movie.cut(start * MS, end, CutStart::KeyFrame).expect("not empty");
        write(movie)
    };
    let all = played(&original);
    let (first, second) = (cut(0, Some(1234 * MS)), cut(1234, None));
    assert!(played(&first)[0] == all[0][..1234]);
    assert!(played(&second)[0] == all[0][1234..]);
    assert!(played(&join(&[first, second])) == all);
}

#[test]
fn files_are_edited_from_paths() {
    let directory = TempDir::new("files_are_edited_from_paths");
    let path = |name: &str| directory.join(name);
    fs::write(path("a.mp4"), movie(1, Group::Closed)).expect("write input");
    fs::write(path("b.mp4"), movie(2, Group::Closed)).expect("write input");

    let mut options = CopyOptions::default();
    options.tracks = Some(vec![2, 3]);
    copy_file(path("a.mp4"), path("copy.mp4"), &options).expect("copy");
    let copied = fs::read(path("copy.mp4")).expect("read output");
    let kinds: Vec<_> = read(copied).tracks().iter().map(|track| track.kind).collect();
    assert_eq!(kinds, [MediaKind::Audio, MediaKind::Text]);

    let part = cut_file(path("a.mp4"), path("cut.mp4"), 900 * MS, None, CutStart::KeyFrame).expect("cut");
    assert_eq!((part.start_ns, part.end_ns), (800 * MS, 4000 * MS));
    let starts = join_files(&[path("cut.mp4"), path("b.mp4"), path("cut.mp4")], path("join.mp4")).expect("join");
    assert_eq!(starts, [0, 3200 * MS, 7200 * MS]);

    // What cannot be done does not change the output.
    fs::write(path("output.mp4"), b"previous").expect("write output");
    let result = cut_file(path("a.mp4"), path("output.mp4"), 4000 * MS, None, CutStart::KeyFrame);
    assert!(matches!(result, Err(FileError::Nothing)), "{result:?}");
    options.tracks = Some(vec![7]);
    let result = copy_file(path("a.mp4"), path("output.mp4"), &options);
    assert!(matches!(result, Err(FileError::Nothing)), "{result:?}");
    let error = join_files(&[path("a.mp4"), path("missing.mp4")], path("output.mp4")).expect_err("missing");
    assert_eq!(error.input, Some(1));
    assert!(matches!(error.error, FileError::Open(_)), "{error:?}");
    let error = join_files::<PathBuf>(&[], path("output.mp4")).expect_err("no file");
    assert!(
        matches!((error.input, &error.error), (None, FileError::Nothing)),
        "{error:?}"
    );
    assert_eq!(fs::read(path("output.mp4")).expect("read output"), b"previous");

    // Neither does an output that is an input.
    let before = fs::read(path("a.mp4")).expect("read input");
    let result = copy_file(path("a.mp4"), path("a.mp4"), &CopyOptions::default());
    assert!(matches!(result, Err(FileError::Open(_))), "{result:?}");
    let error = join_files(&[path("b.mp4"), path("a.mp4")], path("a.mp4")).expect_err("same file");
    assert!(
        matches!((error.input, &error.error), (None, FileError::Open(_))),
        "{error:?}"
    );
    let result = split_file(path("a.mp4"), SplitLimits::default(), |_| path("a.mp4"));
    assert!(matches!(result, Err(FileError::Open(_))), "{result:?}");
    assert_eq!(fs::read(path("a.mp4")).expect("read input"), before);
}

#[test]
fn a_recording_that_was_cut_is_not_shown_from_its_key_frame() {
    // `Recording` ignores what the edit list of the video hides.
    let directory = TempDir::new("a_recording_that_was_cut");
    let (input, output) = (directory.join("input.mp4"), directory.join("output.mp4"));
    let recording = mux(header(), &small_frames(20, 5), Some(800));
    let mut movie = open(&recording);
    let end_ns = movie.duration_ns();
    movie.cut(end_ns / 2, None, CutStart::Exact).expect("not empty");
    let cut = write(movie);
    fs::write(&input, &cut).expect("write input");
    remux_file(&input, &output).expect("remux");
    let copied = fs::read(&output).expect("read output");
    assert!(played(&copied) == played(&cut));
    assert!(Recording::parse(Cursor::new(copied)).is_ok());
}

#[test]
fn damaged_lists_do_not_stop_an_edit() {
    let original = movie(1, Group::Open);
    for len in (0..original.len()).step_by(61) {
        // The index is at the end, so this damages it instead of cutting the file.
        let mut damaged = original.clone();
        damaged[len] ^= 0xFF;
        let Ok(reader) = Reader::new(Cursor::new(damaged)) else {
            continue;
        };
        let mut movie = reader.into_movie();
        if movie.cut(1000 * MS, Some(3000 * MS), CutStart::Exact).is_none() {
            continue;
        }
        let result = movie.write(Vec::new(), Layout::IndexFirst);
        assert!(!matches!(result, Err(WriteError::NoPackets)), "{len}");
    }
}

#[test]
fn what_ffmpeg_shows_at_a_wrong_time_is_not_written() {
    // The text that starts before the cut is shorter, and no edit list hides its start.
    let input = movie(1, Group::Closed);
    let mut cut = open(&input);
    cut.cut(700 * MS, None, CutStart::Exact).expect("it has packets");
    let cut = write(cut);
    let mut reader = read(cut.clone());
    let texts: Vec<_> = packets(&mut reader)
        .into_iter()
        .filter(|packet| packet.0 == 2)
        .collect();
    assert_eq!((texts[0].2, texts[1].2), (0, i64::from(texts[0].3)));
    assert_eq!(
        reader.tracks()[2].to_ns(texts[0].3.into()),
        300_000_000,
        "until the next text"
    );
    assert_eq!(played(&cut)[2], played(&input)[2][700..]);

    // The same file, where frames that are shown early have negative offsets instead of an edit list.
    let mut negative = input.clone();
    let find = |data: &[u8], kind: &[u8; 4]| data.windows(4).position(|bytes| bytes == kind).expect("box") + 4;
    let offsets = find(&negative, b"ctts");
    negative[offsets] = 1;
    for number in 0..100 {
        let place = offsets + 12 + 8 * number;
        let offset = i32::from_be_bytes(negative[place..place + 4].try_into().expect("4 bytes"));
        negative[place..place + 4].copy_from_slice(&(offset - 80).to_be_bytes());
    }
    let edits = find(&negative, b"elst");
    negative[edits + 12..edits + 16].copy_from_slice(&0u32.to_be_bytes());
    let shown = played(&negative);
    assert_eq!(shown, played(&input));

    let joined = join(&[negative.clone(), negative]);
    let offsets = find(&joined, b"ctts");
    let count = u32::from_be_bytes(joined[offsets + 4..offsets + 8].try_into().expect("4 bytes"));
    for number in 0..usize::try_from(count).expect("small table") {
        let place = offsets + 12 + 8 * number;
        assert!(joined[place] < 0x80, "offset {number} is negative");
    }
    for (joined, shown) in played(&joined).iter().zip(&shown) {
        assert_eq!(*joined, [&shown[..], shown].concat());
    }
}
