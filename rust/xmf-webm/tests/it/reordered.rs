//! Matroska files whose pictures can come after later ones that they need, such as the B-frames of H.264.

#![allow(clippy::unwrap_used)] // A panic is how a test fails.

use std::collections::BTreeSet;
use std::io::Cursor;

use xmf_webm::{
    copy_header, cut, join, shorten, split, CodecId, CopyWriter, Dimensions, Frame, MuxError, Muxer, Packet, Part,
    ProblemKind, Reader, Recording as Remuxer, Recovery, RemuxOptions, SegmentHeader, SplitLimits, Track,
};

use crate::corrupted::Random;
use crate::ebml::{element, uint, BLOCK, BLOCK_GROUP, PIXEL_HEIGHT, PIXEL_WIDTH, VIDEO};
use crate::files::{audio_track, block, block_payload, cluster, track, Recording, DELTA, KEYFRAME};

const MS: u64 = 1_000_000;
const CODEC: &[u8] = b"V_MPEG4/ISO/AVC";

/// Marks a block that must not be shown.
const INVISIBLE: u8 = 0x08;

/// Picture of a file. Its data is its number and those of the pictures that it needs.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Picture {
    number: u32,
    needs: Vec<u32>,
    time_ms: u64,
    is_keyframe: bool,
}

/// How the pictures of a file depend on each other.
#[derive(Debug, Clone, Copy)]
struct Structure {
    /// Pictures between two that others need.
    b_frames: u64,
    /// How many times there are such pictures from a keyframe to the next one.
    groups: u64,
    /// Whether the pictures just before a keyframe come after it, and need it.
    is_open: bool,
    /// Time between two pictures.
    step_ms: u64,
}

impl Structure {
    const USUAL: Self = Self {
        b_frames: 3,
        groups: 3,
        is_open: false,
        step_ms: 40,
    };

    fn random(random: &mut Random) -> Self {
        Self {
            b_frames: random.next() % 4,
            groups: 1 + random.next() % 5,
            is_open: random.next() % 2 == 0,
            step_ms: [20, 40, 100, 700][random.below(4)],
        }
    }

    /// Returns the pictures in the order of decoding.
    fn pictures(self, keyframes: u64, first_number: u32) -> Vec<Picture> {
        let mut pictures: Vec<Picture> = Vec::new();
        let mut add = |time: u64, is_keyframe: bool, needs: &[Option<u32>]| {
            let number = first_number + u32::try_from(pictures.len()).unwrap();
            pictures.push(Picture {
                number,
                needs: needs.iter().copied().flatten().collect(),
                time_ms: time * self.step_ms,
                is_keyframe,
            });
            number
        };
        // Position of the next picture, and the last one that others can need.
        let mut next = 0;
        let mut last = None;
        for _ in 0..keyframes {
            let mut add_group = |next: &mut u64, last: &mut Option<u32>, is_keyframe: bool, count: u64| {
                let needs = [last.filter(|_| !is_keyframe)];
                let later = add(*next + count, is_keyframe, &needs);
                // The one in the middle is needed by the others.
                let middle = count / 2;
                let middle_needs = [*last, Some(later)];
                let middle_number = (count > 0).then(|| add(*next + middle, false, &middle_needs));
                for index in (0..count).filter(|index| *index != middle) {
                    add(*next + index, false, &[*last, middle_number, Some(later)]);
                }
                *last = Some(later);
                *next += count + 1;
            };
            let leading = if self.is_open && last.is_some() {
                self.b_frames
            } else {
                0
            };
            add_group(&mut next, &mut last, true, leading);
            for _ in 0..self.groups {
                add_group(&mut next, &mut last, false, self.b_frames);
            }
        }
        pictures
    }
}

/// Makes a file with these pictures, and sound all the time.
fn encode(pictures: &[Picture], flags: u8) -> Vec<u8> {
    let size = [uint(PIXEL_WIDTH, 64), uint(PIXEL_HEIGHT, 48)].concat();
    let tracks = [track(1, 1, CODEC, &element(VIDEO, &size)), audio_track(2)];
    let mut clusters: Vec<(u64, Vec<Vec<u8>>)> = Vec::new();
    let mut sound_ms = 0;
    for (index, picture) in pictures.iter().enumerate() {
        if picture.is_keyframe || picture.time_ms > clusters.last().unwrap().0 + 20_000 {
            clusters.push((picture.time_ms, Vec::new()));
        }
        let (start, blocks) = clusters.last_mut().unwrap();
        let relative = |time: u64| relative(time, *start);
        // The sound comes with the pictures that are decoded, not with those that are shown.
        let decoding_ms = pictures[index..].iter().map(|picture| picture.time_ms).min().unwrap();
        while sound_ms <= decoding_ms {
            blocks.push(block(2, relative(sound_ms), KEYFRAME, b"\x08sound"));
            sound_ms += 20;
        }
        let keyframe = if picture.is_keyframe { KEYFRAME } else { DELTA };
        let data = to_data(picture);
        blocks.push(block(1, relative(picture.time_ms), keyframe | flags, data.as_bytes()));
    }
    let clusters = clusters.iter().map(|(start, blocks)| cluster(*start, blocks));
    Recording::new(&tracks, clusters.collect()).encode_as("matroska")
}

/// Returns a time as a block has it, in a cluster that starts at `start`.
fn relative(time_ms: u64, start_ms: u64) -> i16 {
    let difference = i16::try_from(time_ms.abs_diff(start_ms)).unwrap();
    if time_ms < start_ms {
        -difference
    } else {
        difference
    }
}

fn to_data(picture: &Picture) -> String {
    let needs: Vec<_> = picture.needs.iter().map(u32::to_string).collect();
    format!("{}:{}", picture.number, needs.join(","))
}

fn open(file: &[u8]) -> Reader<Cursor<&[u8]>> {
    Reader::new(Cursor::new(file)).unwrap()
}

fn output() -> Cursor<Vec<u8>> {
    Cursor::new(Vec::new())
}

/// Reads the pictures that a file shows, with their numbers and times. Checks that each has all those that it needs, and that the
/// sound comes with them.
fn shown(file: &[u8]) -> Vec<(u32, u64)> {
    let mut reader = open(file);
    let mut decoded = BTreeSet::new();
    let mut shown = Vec::new();
    let mut sound_ns = 0;
    while let Some(packet) = reader.next_frame().unwrap() {
        let time_ns = packet.frame.timestamp_ns;
        if packet.frame.track.get() == 2 {
            assert!(time_ns >= sound_ns, "sound at {time_ns} after {sound_ns}");
            sound_ns = time_ns;
            continue;
        }
        let text = std::str::from_utf8(packet.frame.data).unwrap();
        let (number, needs) = text.split_once(':').unwrap();
        let to_number = |text: &str| text.parse::<u32>().unwrap();
        for need in needs.split(',').filter(|need| !need.is_empty()) {
            assert!(decoded.contains(&to_number(need)), "{number} needs {need}");
        }
        assert!(decoded.insert(to_number(number)), "{number} is there twice");
        if !packet.is_invisible {
            shown.push((to_number(number), time_ns / MS));
        }
    }
    // Two pictures never have the same time.
    let times: BTreeSet<_> = shown.iter().map(|(_, time)| time).collect();
    assert_eq!(times.len(), shown.len());
    shown
}

fn expected(pictures: &[Picture]) -> Vec<(u32, u64)> {
    let to_shown = |picture: &Picture| (picture.number, picture.time_ms);
    pictures.iter().map(to_shown).collect()
}

/// Returns how far the blocks of a file are from the order of their times, in milliseconds.
fn disorder_ms(file: &[u8]) -> u64 {
    let mut reader = open(file);
    let mut latest_ns = 0;
    let mut disorder_ns = 0;
    while let Some(packet) = reader.next_frame().unwrap() {
        latest_ns = packet.frame.timestamp_ns.max(latest_ns);
        disorder_ns = disorder_ns.max(latest_ns - packet.frame.timestamp_ns);
    }
    disorder_ns / MS
}

#[test]
fn copies_keep_the_order_and_the_times() {
    let mut random = Random(3);
    for _ in 0..40 {
        let structure = Structure::random(&mut random);
        let pictures = structure.pictures(4, 0);
        let file = encode(&pictures, 0);
        let expected = expected(&pictures);
        assert_eq!(shown(&file), expected);

        let mut reader = open(&file);
        let mut copies = Vec::new();
        for keep_all in [false, true] {
            let mut options = RemuxOptions::default();
            options.keep_all = keep_all;
            options.cues_first = keep_all;
            let recording = Remuxer::parse_with(Cursor::new(&file), options).unwrap();
            copies.push(recording.remux(output()).unwrap());
        }
        copies.push(cut(&mut reader, 0, None, output()).unwrap().0);
        copies.push(join(&mut [open(&file)], output()).unwrap().0);
        copies.push(shorten(&mut reader, output(), 60_000 * MS, |_, _| true).unwrap().0);
        let (repaired, problems) = Recovery::new(Cursor::new(&file)).unwrap().repair(output()).unwrap();
        copies.push(repaired);
        let kinds: Vec<_> = problems.iter().map(|problem| problem.kind).collect();
        assert_eq!(kinds, [ProblemKind::NoIndex], "{structure:?}");

        let mut writer = CopyWriter::new(output(), copy_header(&mut reader).unwrap()).unwrap();
        reader.rewind();
        while let Some(packet) = reader.next_frame().unwrap() {
            writer.write(packet).unwrap();
        }
        copies.push(writer.finish(0).unwrap());

        for (index, copy) in copies.iter().enumerate() {
            assert_eq!(shown(copy.get_ref()), expected, "{index} {structure:?}");
            // The sound is not further from the pictures than before.
            let limit = disorder_ms(&file) + 40;
            assert!(disorder_ms(copy.get_ref()) <= limit, "{index} {structure:?}");
        }
    }
}

#[test]
fn a_cut_has_what_its_pictures_need() {
    let mut random = Random(5);
    for _ in 0..400 {
        let structure = Structure::random(&mut random);
        let pictures = structure.pictures(4, 0);
        let file = encode(&pictures, 0);
        let last_ms = pictures.iter().map(|picture| picture.time_ms).max().unwrap();
        let start_ms = random.next() % (last_ms + 1);
        let end_ms = start_ms + 1 + random.next() % (last_ms + 200);
        let end = Some(end_ms).filter(|_| random.next() % 4 > 0);

        let (copy, part) = cut(&mut open(&file), start_ms * MS, end.map(|end| end * MS), output()).unwrap();
        // There is one at 0.
        let mut keyframes = pictures.iter().rev().filter(|picture| picture.is_keyframe);
        let keyframe = keyframes.find(|picture| picture.time_ms <= start_ms).unwrap();
        assert_eq!(part.start_ns, keyframe.time_ms * MS);
        let is_kept =
            |picture: &&Picture| picture.time_ms >= keyframe.time_ms && end.map_or(true, |end| picture.time_ms < end);
        let to_shown = |picture: &Picture| (picture.number, picture.time_ms - keyframe.time_ms);
        let expected: Vec<_> = pictures.iter().filter(is_kept).map(to_shown).collect();
        let context = format!("{structure:?} {start_ms} {end:?}");
        assert_eq!(shown(copy.get_ref()), expected, "{context}");

        // The pictures that are not shown are not part of the duration, also when the copy is copied.
        let copy = copy.into_inner();
        let duration_ns = part.end_ns - part.start_ns;
        assert_eq!(open(&copy).duration_ns(), Some(duration_ns), "{context}");
        let (again, part) = cut(&mut open(&copy), 0, None, output()).unwrap();
        assert_eq!(part.end_ns, duration_ns, "{context}");
        assert_eq!(shown(again.get_ref()), expected, "{context}");
        // Nothing more than what is needed.
        let count = |file: &[u8]| {
            let mut reader = open(file);
            let mut count = 0;
            while let Some(packet) = reader.next_frame().unwrap() {
                count += usize::from(packet.frame.track.get() == 1);
            }
            count
        };
        assert!(count(&copy) <= expected.len() + 2, "{context}");
    }
}

#[test]
fn the_parts_of_a_file_can_be_joined() {
    let mut random = Random(7);
    for _ in 0..60 {
        let structure = Structure::random(&mut random);
        let pictures = structure.pictures(5, 0);
        let file = encode(&pictures, 0);
        let limits = SplitLimits {
            max_duration_ns: Some((structure.groups * (structure.b_frames + 1) + 5) * structure.step_ms * MS),
            max_size: None,
        };
        // The outputs of a split are not returned.
        let parts = split(&mut open(&file), limits, |_| Ok(output())).unwrap();
        let ends = parts.iter().skip(1).map(|next| Some(next.start_ns)).chain([None]);
        let to_part = |(part, end): (&Part, Option<u64>)| cut(&mut open(&file), part.start_ns, end, output()).unwrap();
        let parts: Vec<_> = parts
            .iter()
            .zip(ends)
            .map(to_part)
            .map(|(part, _)| part.into_inner())
            .collect();
        assert!(parts.len() > 1);
        let mut inputs: Vec<_> = parts.iter().map(|part| open(part)).collect();
        let (joined, _) = join(&mut inputs, output()).unwrap();
        let joined = shown(joined.get_ref());
        let expected = expected(&pictures);
        // Also in the same order, with nothing twice.
        let numbers = |pictures: &[(u32, u64)]| pictures.iter().map(|(number, _)| *number).collect::<Vec<_>>();
        assert_eq!(numbers(&joined), numbers(&expected), "{structure:?}");
        // The sound of each part can end a little after its pictures.
        for ((_, joined), (_, expected)) in joined.iter().zip(&expected) {
            assert!(joined.abs_diff(*expected) <= 30 * parts.len() as u64, "{structure:?}");
        }
    }
}

#[test]
fn joined_files_follow_each_other() {
    let [first, second] = [0, 1_000].map(|number| Structure::USUAL.pictures(2, number));
    let mut inputs = [&first, &second].map(|pictures| encode(pictures, 0));
    let mut readers: Vec<_> = inputs.iter_mut().map(|input| open(input)).collect();
    let (joined, starts) = join(&mut readers, output()).unwrap();
    // The last picture lasts 40 ms, although the one before it in the file is not the one that is shown before.
    let last_ms = first.iter().map(|picture| picture.time_ms).max().unwrap();
    let start_ms = starts[1] / MS;
    assert!(
        (last_ms + 40..last_ms + 60).contains(&start_ms),
        "{start_ms} after {last_ms}"
    );
    let later = second
        .iter()
        .map(|picture| (picture.number, picture.time_ms + start_ms));
    let all: Vec<_> = expected(&first).into_iter().chain(later).collect();
    assert_eq!(shown(joined.get_ref()), all);
}

#[test]
fn seeking_finds_the_last_keyframe() {
    let mut random = Random(9);
    for _ in 0..40 {
        let structure = Structure::random(&mut random);
        // Two keyframes in each cluster.
        let pictures = structure.pictures(6, 0);
        let size = [uint(PIXEL_WIDTH, 64), uint(PIXEL_HEIGHT, 48)].concat();
        let tracks = [track(1, 1, CODEC, &element(VIDEO, &size))];
        let mut clusters: Vec<(u64, Vec<Vec<u8>>)> = Vec::new();
        let mut count = 0;
        for picture in &pictures {
            count += u64::from(picture.is_keyframe);
            if picture.is_keyframe && count % 2 == 1 {
                clusters.push((picture.time_ms, Vec::new()));
            }
            let (start, blocks) = clusters.last_mut().unwrap();
            let relative = relative(picture.time_ms, *start);
            let keyframe = if picture.is_keyframe { KEYFRAME } else { DELTA };
            blocks.push(block(1, relative, keyframe, to_data(picture).as_bytes()));
        }
        let clusters = clusters.iter().map(|(start, blocks)| cluster(*start, blocks));
        let file = Recording::new(&tracks, clusters.collect()).encode_as("matroska");
        let mut reader = open(&file);
        for picture in &pictures {
            let mut keyframes = pictures.iter().rev().filter(|other| other.is_keyframe);
            let keyframe = keyframes.find(|other| other.time_ms <= picture.time_ms).unwrap();
            let found = reader.seek(picture.time_ms * MS).unwrap();
            assert_eq!(found, Some(keyframe.time_ms * MS), "{structure:?} {picture:?}");
            let packet = reader.next_frame().unwrap().unwrap();
            assert_eq!(packet.frame.data, to_data(keyframe).as_bytes());
        }
    }
}

#[test]
fn a_shorter_copy_has_what_its_pictures_need() {
    let mut random = Random(13);
    let mut shortened = 0;
    for _ in 0..150 {
        let structure = Structure::random(&mut random);
        let pictures = structure.pictures(8, 0);
        let file = encode(&pictures, 0);
        let is_changed: BTreeSet<_> = (0..random.below(4)).map(|_| random.below(pictures.len())).collect();
        let is_active = |track: &Track, packet: Packet<'_>| {
            let text = std::str::from_utf8(packet.frame.data).unwrap_or_default();
            let number = text.split(':').next().and_then(|number| number.parse().ok());
            track.is_video() && number.is_some_and(|number| is_changed.contains(&number))
        };
        let (copy, removed) = shorten(&mut open(&file), output(), 300 * MS, is_active).unwrap();
        shortened += usize::from(!removed.is_empty());
        let shown = shown(copy.get_ref());
        for number in &is_changed {
            assert!(
                shown.iter().any(|(other, _)| *other as usize == *number),
                "{structure:?}"
            );
        }
        // They are still shown in the same order.
        let mut by_time = shown.clone();
        by_time.sort_unstable_by_key(|(_, time)| *time);
        let time = |number: u32| pictures[number as usize].time_ms;
        assert!(
            by_time.windows(2).all(|pair| time(pair[0].0) < time(pair[1].0)),
            "{structure:?}"
        );
    }
    assert!(shortened > 100, "{shortened}");
}

#[test]
fn a_repaired_file_has_what_its_pictures_need() {
    let mut random = Random(17);
    let mut checked = 0;
    for _ in 0..200 {
        let structure = Structure::random(&mut random);
        let pictures = structure.pictures(5, 0);
        let mut file = encode(&pictures, 0);
        for _ in 0..=random.below(3) {
            // After the header.
            let position = 300 + random.below(file.len() - 300);
            let end = (position + 1 + random.below(60)).min(file.len());
            file[position..end].fill(0);
        }
        let Ok((copy, problems)) = Recovery::new(Cursor::new(&file)).unwrap().repair(output()) else {
            continue;
        };
        let mut reader = open(copy.get_ref());
        let mut decoded = BTreeSet::<u32>::new();
        while let Some(packet) = reader.next_frame().unwrap() {
            let text = std::str::from_utf8(packet.frame.data).unwrap();
            if packet.frame.track.get() == 2 {
                continue;
            }
            // What was changed inside a frame cannot be found.
            if text.contains('\0') {
                break;
            }
            checked += 1;
            let (number, needs) = text.split_once(':').unwrap();
            for need in needs.split(',').filter_map(|need| need.parse::<u32>().ok()) {
                assert!(
                    decoded.contains(&need),
                    "{number} needs {need} {structure:?} {decoded:?} {problems:?}"
                );
            }
            decoded.insert(number.parse().unwrap());
        }
    }
    assert!(checked > 3_000, "{checked}");
}

/// The last cluster can end with pictures that are shown before its keyframe.
#[test]
fn the_index_is_right_wherever_a_file_stops() {
    let structure = Structure {
        is_open: true,
        ..Structure::USUAL
    };
    let pictures = structure.pictures(3, 0);
    for len in 1..=pictures.len() {
        let file = encode(&pictures[..len], 0);
        let mut recovery = Recovery::new(Cursor::new(&file)).unwrap();
        let (copy, _) = recovery.repair(output()).unwrap();
        let mut copy = Recovery::new(Cursor::new(copy.into_inner())).unwrap();
        assert_eq!(copy.check().unwrap(), [], "{len} pictures");
    }
}

#[test]
fn invisible_frames_are_only_kept_in_matroska() {
    let pictures = Structure::USUAL.pictures(1, 0);
    let file = encode(&pictures, INVISIBLE);
    let (copy, _) = cut(&mut open(&file), 0, None, output()).unwrap();
    assert_eq!(shown(copy.get_ref()), []);

    let size = [uint(PIXEL_WIDTH, 64), uint(PIXEL_HEIGHT, 48)].concat();
    let payload = block_payload(1, 0, INVISIBLE, b"a");
    let blocks = [
        block(1, 0, KEYFRAME | INVISIBLE, b"a"),
        element(BLOCK_GROUP, &element(BLOCK, &payload)),
    ];
    let tracks = [track(1, 1, b"V_VP8", &element(VIDEO, &size))];
    let file = Recording::new(&tracks, vec![cluster(0, &blocks)]);
    for (document, is_invisible) in [("webm", false), ("matroska", true)] {
        let file = file.encode_as(document);
        let mut reader = open(&file);
        for _ in 0..2 {
            assert_eq!(reader.next_frame().unwrap().unwrap().is_invisible, is_invisible);
        }
        // The copy is a WebM file, since VP8 is allowed there.
        let (copy, _) = cut(&mut open(&file), 0, None, output()).unwrap();
        let mut reader = open(copy.get_ref());
        assert!(!reader.is_matroska());
        assert!(!reader.next_frame().unwrap().unwrap().is_invisible);
        assert!(!copy
            .get_ref()
            .windows(4)
            .any(|bytes| bytes[..3] == [0x81, 0, 0] && bytes[3] & INVISIBLE != 0));
    }
}

#[test]
fn a_muxer_takes_pictures_in_the_order_of_decoding() {
    let mut header = SegmentHeader::new("tests");
    let video = Track::video(CodecId::Other(CODEC.to_vec()), Dimensions::new(64, 48));
    let video = header.add_track(video).unwrap();
    let audio = Track::audio(CodecId::Other(b"A_AAC".to_vec()), 48_000.0, 2);
    let audio = header.add_track(audio).unwrap();
    let mut muxer = Muxer::new_seekable(output(), header).unwrap();
    let frame = |track, time_ms: u64, is_keyframe| Frame {
        track,
        timestamp_ns: time_ms * MS,
        is_keyframe,
        discard_padding_ns: None,
        data: b"data",
    };
    muxer.write_frame(frame(video, 80, true)).unwrap();
    muxer.write_frame(frame(audio, 10, true)).unwrap();
    muxer.write_frame(frame(video, 0, false)).unwrap();
    muxer.write_frame(frame(audio, 30, true)).unwrap();
    muxer.write_frame(frame(video, 40, false)).unwrap();
    // The sound itself stays in order.
    let error = muxer.write_frame(frame(audio, 20, true)).unwrap_err();
    assert!(matches!(error, MuxError::NonMonotonicTimestamp { previous_ns, .. } if previous_ns == 30 * MS));
    // Further than what the cluster can have, on both sides.
    muxer.write_frame(frame(video, 100_000, false)).unwrap();
    muxer.write_frame(frame(video, 60_000, false)).unwrap();
    muxer.write_frame(frame(audio, 70_000, true)).unwrap();
    let file = muxer.finalize().unwrap().into_inner();

    let file = crate::ebml::File::read(file);
    let frames: Vec<_> = file
        .frames()
        .iter()
        .map(|frame| (frame.track, frame.timecode))
        .collect();
    let expected = [
        (1, 80),
        (2, 10),
        (1, 0),
        (2, 30),
        (1, 40),
        (1, 100_000),
        (1, 60_000),
        (2, 70_000),
    ];
    assert_eq!(frames, expected);
    assert_eq!(file.cluster_positions().len(), 3);
    assert_eq!(file.floats(&[crate::ebml::INFO, crate::ebml::DURATION]), [100_000.0]);
}

#[test]
fn wrong_times_do_not_change_the_order() {
    let mut random = Random(19);
    for _ in 0..150 {
        let structure = Structure::random(&mut random);
        let mut pictures = structure.pictures(3, 0);
        for _ in 0..=random.below(4) {
            let index = random.below(pictures.len());
            let picture = &mut pictures[index];
            if !picture.is_keyframe {
                picture.time_ms = (picture.time_ms + random.next() % 900).saturating_sub(random.next() % 1_500);
            }
        }
        let file = encode(&pictures, 0);
        let numbers = |file: &[u8]| {
            let mut reader = open(file);
            let mut numbers = Vec::new();
            while let Some(packet) = reader.next_frame().unwrap() {
                if packet.frame.track.get() == 1 {
                    numbers.push(packet.frame.data.to_vec());
                }
            }
            numbers
        };
        let expected = numbers(&file);
        let mut reader = open(&file);
        let copies = [
            cut(&mut reader, 0, None, output()).unwrap().0,
            shorten(&mut reader, output(), 60_000 * MS, |_, _| true).unwrap().0,
            Recovery::new(Cursor::new(&file)).unwrap().repair(output()).unwrap().0,
        ];
        for copy in copies {
            assert_eq!(numbers(copy.get_ref()), expected);
        }
    }
}
