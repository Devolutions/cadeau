//! Tests of the reader, against frames that are known or read in another way.

use std::cell::RefCell;
use std::io::{self, Cursor, Read, Seek, SeekFrom};
use std::rc::Rc;

use xmf_webm::{CodecId, Dimensions, Frame, Muxer, ParseError, Reader, Recording, RemuxOptions, SegmentHeader, Track};

use crate::corrupted::Random;
use crate::ebml::{
    element, uint, File, BLOCK_DURATION, CLUSTER, CUES, CUE_CLUSTER_POSITION, CUE_POINT, CUE_RELATIVE_POSITION,
    CUE_TIME, CUE_TRACK, CUE_TRACK_POSITIONS, DEFAULT_DURATION, DURATION, INFO, PIXEL_HEIGHT, PIXEL_WIDTH,
    REFERENCE_BLOCK, SEEK, SEEK_HEAD, SEEK_ID, SEEK_POSITION, TIMECODE, TIMECODE_SCALE, TRACKS, VIDEO, VOID,
};
use crate::files::{
    self, audio_track, audio_video_recording, block, block_group, cluster, comparable_recordings, track,
    video_recording, video_track, DELTA, KEYFRAME,
};

const MS: u64 = 1_000_000;

/// Track in the file, timestamp in milliseconds, whether it is a keyframe, and data.
type Packet = (u8, u64, bool, Vec<u8>);

fn read_all<R: Read + Seek>(reader: &mut Reader<R>) -> Result<Vec<Packet>, ParseError> {
    let mut packets = Vec::new();
    while let Some(packet) = reader.next_frame()? {
        let frame = packet.frame;
        let data = frame.data.to_vec();
        packets.push((frame.track.get(), frame.timestamp_ns / MS, frame.is_keyframe, data));
    }
    Ok(packets)
}

fn open(bytes: &[u8]) -> Reader<Cursor<&[u8]>> {
    Reader::new(Cursor::new(bytes)).expect("open the file")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Cues {
    None,
    /// Before the clusters, for one keyframe out of a few.
    First(usize),
    /// After the clusters, for one keyframe out of a few.
    Last(usize),
    /// At a position where there is something else.
    Wrong,
}

/// Recording with random frames.
pub(crate) struct Generated {
    pub(crate) bytes: Vec<u8>,
    pub(crate) packets: Vec<Packet>,
    /// Track whose keyframes are sought.
    main_track: u8,
}

pub(crate) fn generate(random: &mut Random, cues: Cues, is_live: bool) -> Generated {
    let has_video = random.below(6) > 0;
    let main_track = if has_video { 2 } else { 1 };
    // Keyframes can be missing in many clusters, or be in the middle of one.
    let keyframe_interval = [1, 3, 10, 40][random.below(4)];
    let mut packets = Vec::new();
    let mut clusters = Vec::new();
    let mut keyframes = Vec::new();
    // Position of each keyframe in its cluster.
    let mut block_positions = Vec::new();
    let has_block_positions = random.below(3) > 0;
    let mut time = random.below(3) as u64 * 50;
    for index in 0..random.below(12) {
        let start = time;
        let first = packets.len();
        for _ in 0..=random.below(12) {
            let is_video = has_video && random.below(3) > 0;
            let number = if is_video { 2 } else { 1 };
            let is_keyframe = !is_video || random.below(keyframe_interval) == 0;
            let data = vec![random.byte(); 1 + random.below(300)];
            if is_keyframe && number == main_track {
                keyframes.push((index, time));
            }
            packets.push((number, time, is_keyframe, data));
            time += random.below(40) as u64;
        }
        time += 1;

        // The timecode of a cluster can be the one of any of its blocks.
        let blocks = &packets[first..];
        let timecode = if random.below(3) > 0 {
            start
        } else {
            blocks[random.below(blocks.len())].1
        };
        let encode = |(number, time, is_keyframe, data): &Packet, random: &mut Random| {
            let relative = i64::try_from(*time).expect("short file") - i64::try_from(timecode).expect("short file");
            let relative = i16::try_from(relative).expect("short cluster");
            let flags = if *is_keyframe { KEYFRAME } else { DELTA };
            match random.below(3) {
                0 if *is_keyframe => block_group(*number, relative, data, &[]),
                0 => block_group(*number, relative, data, &[uint(REFERENCE_BLOCK, 1)]),
                1 => [element(VOID, &[0xA3; 5]), block(*number, relative, flags, data)].concat(),
                _ => block(*number, relative, flags, data),
            }
        };
        let mut encoded = Vec::new();
        for packet in blocks {
            encoded.push(encode(packet, random));
            if packet.2 && packet.0 == main_track {
                let void_len = |bytes: &[u8]| if bytes[0] == 0xEC { 9 + 5 } else { 0 };
                let last = encoded.last().expect("block");
                let start = cluster(timecode, &encoded).len() - last.len();
                let position = (start + void_len(last)) as u64;
                // Some are wrong.
                let error = if random.below(8) == 0 {
                    random.next() >> random.below(64)
                } else {
                    0
                };
                block_positions.push(position.wrapping_add(error));
            }
        }
        clusters.push(cluster(timecode, &encoded));
    }

    let tracks = if has_video {
        vec![audio_track(1), video_track(2, &[])]
    } else {
        vec![audio_track(1)]
    };
    let mut recording = files::Recording::new(&tracks, clusters);
    recording.is_live = is_live;
    let without_cues = File::read(recording.encode());
    let info = recording.info.clone();
    let encode_cues = |positions: &[u64], step: usize| {
        let points = keyframes.iter().zip(&block_positions).step_by(step);
        let points = points.map(|((cluster, time), block_position)| {
            let position = positions.get(*cluster).copied().unwrap_or(0);
            let mut position = [uint(CUE_TRACK, main_track.into()), uint(CUE_CLUSTER_POSITION, position)].concat();
            if has_block_positions {
                position.extend(uint(CUE_RELATIVE_POSITION, *block_position));
            }
            element(
                CUE_POINT,
                &[uint(CUE_TIME, *time), element(CUE_TRACK_POSITIONS, &position)].concat(),
            )
        });
        element(CUES, &points.collect::<Vec<_>>().concat())
    };
    // The sizes do not depend on the positions, hence the second try is right.
    let positions = without_cues.cluster_positions();
    match cues {
        Cues::None => {}
        Cues::First(step) => {
            let moved: Vec<_> = positions
                .iter()
                .map(|position| position + encode_cues(&[], step).len() as u64)
                .collect();
            recording.tags = encode_cues(&moved, step);
        }
        Cues::Last(_) | Cues::Wrong => {
            let step = if let Cues::Last(step) = cues { step } else { 1 };
            let seek_head = |position| {
                let seek = [uint(SEEK_ID, CUES.into()), uint(SEEK_POSITION, position)].concat();
                element(SEEK_HEAD, &element(SEEK, &seek))
            };
            let head_len = seek_head(0).len() as u64;
            let error = if cues == Cues::Wrong { 7 } else { 0 };
            let moved: Vec<_> = positions.iter().map(|position| position + head_len + error).collect();
            let segment_len = without_cues.bytes.len() - without_cues.segment().payload.start;
            recording.info = [seek_head(head_len + segment_len as u64), info].concat();
            recording.trailer = encode_cues(&moved, step);
        }
    }
    Generated {
        bytes: recording.encode(),
        packets,
        main_track,
    }
}

/// Index of the frame where reading must continue after seeking to `time`.
fn sought(packets: &[Packet], main_track: u8, time: u64) -> Option<usize> {
    let is_keyframe = |packet: &&Packet| packet.0 == main_track && packet.2;
    let last = packets.iter().filter(is_keyframe).rfind(|packet| packet.1 <= time);
    let found = last.or_else(|| packets.iter().find(is_keyframe))?;
    // The data is random, but it can be the same twice.
    packets.iter().position(|packet| std::ptr::eq(packet, found))
}

/// Seeks to `time`, and checks where it leads.
fn check_seek<R: Read + Seek>(reader: &mut Reader<R>, file: &Generated, count: usize, time: u64) {
    let packets = &file.packets[..count];
    let expected = sought(packets, file.main_track, time);
    let found = reader.seek(time.saturating_mul(MS)).expect("seek");
    assert_eq!(found, expected.map(|index| packets[index].1 * MS), "seek to {time}");
    assert_eq!(
        read_all(reader).expect("read"),
        packets[expected.unwrap_or(0)..],
        "seek to {time}"
    );
}

pub(crate) const ALL_CUES: [Cues; 6] = [
    Cues::None,
    Cues::First(1),
    Cues::First(4),
    Cues::Last(1),
    Cues::Last(3),
    Cues::Wrong,
];

#[test]
fn every_time_can_be_sought() {
    let mut random = Random(7);
    for index in 0..300 {
        for cues in ALL_CUES {
            let file = generate(&mut random, cues, index % 2 == 0);
            let mut reader = open(&file.bytes);
            assert_eq!(read_all(&mut reader).expect("read"), file.packets, "{index} {cues:?}");
            let end = file.packets.last().map_or(0, |packet| packet.1);
            for _ in 0..12 {
                check_seek(&mut reader, &file, file.packets.len(), random.next() % (end + 50));
            }
            check_seek(&mut reader, &file, file.packets.len(), 0);
            check_seek(&mut reader, &file, file.packets.len(), u64::MAX);
            // The first time is different, since nothing is known yet.
            for _ in 0..4 {
                check_seek(
                    &mut open(&file.bytes),
                    &file,
                    file.packets.len(),
                    random.next() % (end + 50),
                );
            }
        }
    }
}

#[test]
fn files_cut_anywhere_can_be_read_and_sought() {
    let mut random = Random(8);
    for index in 0..12 {
        let file = generate(&mut random, ALL_CUES[index % 6], index % 4 < 2);
        let mut last_count = 0;
        for len in 0..file.bytes.len() {
            let mut reader = match Reader::new(Cursor::new(&file.bytes[..len])) {
                Ok(reader) => reader,
                Err(ParseError::Truncated { .. }) => {
                    assert_eq!(last_count, 0);
                    continue;
                }
                Err(error) => panic!("{error}"),
            };
            let packets = read_all(&mut reader).expect("read");
            assert_eq!(packets, file.packets[..packets.len()]);
            assert!(packets.len() >= last_count, "{len} bytes have fewer frames");
            last_count = packets.len();
            for time in [0, random.next() % 2000, u64::MAX] {
                check_seek(&mut reader, &file, last_count, time);
            }
        }
        assert!(last_count + 1 >= file.packets.len());
    }
}

/// File that another part of the test writes.
#[derive(Clone, Default)]
struct Shared {
    file: Rc<RefCell<Vec<u8>>>,
    position: u64,
}

impl Read for Shared {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let file = self.file.borrow();
        let mut rest = file.get(usize_of(self.position)..).unwrap_or(&[]);
        let count = rest.read(buffer)?;
        self.position += count as u64;
        Ok(count)
    }
}

impl io::Write for Shared {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let mut file = self.file.borrow_mut();
        let end = usize_of(self.position) + bytes.len();
        if file.len() < end {
            file.resize(end, 0);
        }
        file[usize_of(self.position)..end].copy_from_slice(bytes);
        self.position = end as u64;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Seek for Shared {
    fn seek(&mut self, target: SeekFrom) -> io::Result<u64> {
        let position = match target {
            SeekFrom::Start(position) => Some(position),
            SeekFrom::Current(offset) => self.position.checked_add_signed(offset),
            SeekFrom::End(offset) => (self.file.borrow().len() as u64).checked_add_signed(offset),
        };
        self.position = position.ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.position)
    }
}

fn usize_of(value: u64) -> usize {
    usize::try_from(value).expect("small file")
}

#[test]
fn a_file_can_be_read_while_it_grows() {
    let mut random = Random(9);
    for index in 0..20 {
        let file = generate(&mut random, Cues::None, index % 2 == 0);
        let shared = Shared::default();
        let mut reader = None;
        let mut packets = Vec::new();
        for byte in &file.bytes {
            shared.file.borrow_mut().push(*byte);
            let Some(reader) = &mut reader else {
                reader = Reader::new(shared.clone()).ok();
                continue;
            };
            reader.refresh().expect("refresh");
            packets.extend(read_all(reader).expect("read"));
            assert_eq!(packets, file.packets[..packets.len()]);
            if random.below(50) == 0 && !packets.is_empty() {
                check_seek(reader, &file, packets.len(), random.next() % 2000);
            }
        }
        assert_eq!(packets, file.packets);
    }
}

/// The muxer comes back to the start of the file at the end, to write the sizes, the duration and the cues.
#[test]
fn a_file_can_be_read_while_it_is_muxed() {
    for room in [None, Some(500)] {
        let shared = Shared::default();
        let mut header = SegmentHeader::new("tests");
        header.cues_room = room;
        let video = Track::video(CodecId::Vp8, Dimensions::new(2, 2));
        let track = header.add_track(video).expect("add track");
        let mut muxer = Muxer::new_seekable(shared.clone(), header).expect("create muxer");
        let mut reader: Option<Reader<Shared>> = None;
        let mut times = Vec::new();
        for index in 0..100 {
            let frame = Frame {
                track,
                timestamp_ns: index * 100 * MS,
                is_keyframe: index % 10 == 0,
                discard_padding_ns: None,
                data: b"frame",
            };
            muxer.write_frame(frame).expect("write frame");
            if reader.is_none() {
                reader = Reader::new(shared.clone()).ok();
            }
            if let Some(reader) = &mut reader {
                reader.refresh().expect("refresh");
                assert_eq!(reader.duration_ns(), None);
                times.extend(read_all(reader).expect("read").into_iter().map(|packet| packet.1));
            }
        }
        // The muxer may keep some of the last frames.
        assert!(times.len() > 50, "{} frames", times.len());
        muxer.finalize().expect("finalize");

        let mut reader = reader.expect("reader");
        reader.refresh().expect("refresh");
        times.extend(read_all(&mut reader).expect("read").into_iter().map(|packet| packet.1));
        assert_eq!(times, (0..100).map(|index| index * 100).collect::<Vec<_>>());
        assert_eq!(reader.duration_ns(), Some(9900 * MS));
        assert_eq!(reader.seek(4550 * MS).expect("seek"), Some(4000 * MS));
        assert_eq!(read_all(&mut reader).expect("read").len(), 60);
    }
}

/// Input that counts the bytes that are read.
struct Counter<R> {
    input: R,
    count: Rc<RefCell<usize>>,
}

impl<R: Read> Read for Counter<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.input.read(buffer)?;
        *self.count.borrow_mut() += count;
        Ok(count)
    }
}

impl<R: Seek> Seek for Counter<R> {
    fn seek(&mut self, target: SeekFrom) -> io::Result<u64> {
        self.input.seek(target)
    }
}

#[test]
fn seeking_does_not_read_everything() {
    let data = vec![0x55; 200_000];
    let clusters = (0..200).map(|index| {
        let blocks: Vec<_> = (0..4)
            .map(|frame| block(1, frame * 100, if frame == 0 { KEYFRAME } else { DELTA }, &data))
            .collect();
        cluster(index * 400, &blocks)
    });
    let recording = files::Recording::new(&[video_track(1, &[])], clusters.collect());
    let mut cues_first = RemuxOptions::default();
    cues_first.cues_first = true;
    let remux = |options| {
        let recording = Recording::parse_with(Cursor::new(recording.encode()), options).expect("parse");
        recording.remux(Cursor::new(Vec::new())).expect("remux").into_inner()
    };
    for (name, bytes, max_count) in [
        ("cues first", remux(cues_first), 1_000_000),
        ("cues last", remux(RemuxOptions::default()), 1_000_000),
        ("no cues", recording.encode(), 20_000_000),
        ("unknown sizes", recording.clone().live().encode(), 70_000_000),
    ] {
        let count = Rc::new(RefCell::new(0));
        let input = Counter {
            input: Cursor::new(&bytes),
            count: Rc::clone(&count),
        };
        let mut reader = Reader::new(input).expect("open the file");
        assert_eq!(reader.seek(60_300 * MS).expect("seek"), Some(60_000 * MS), "{name}");
        assert!(*count.borrow() < max_count, "{name}: {} bytes", count.borrow());
        // Everything until there is known.
        *count.borrow_mut() = 0;
        assert_eq!(reader.seek(40_100 * MS).expect("seek"), Some(40_000 * MS), "{name}");
        assert!(*count.borrow() < 1_000_000, "{name}: {} bytes", count.borrow());
    }
}

/// A cue that tells where its block is avoids reading the start of the cluster.
#[test]
fn blocks_are_found_from_the_cues() {
    let data = vec![0x55; 100_000];
    let blocks: Vec<_> = (0..300).map(|index| block(1, index * 100, KEYFRAME, &data)).collect();
    let position = cluster(0, &blocks[..200]).len() as u64;
    let mut recording = files::Recording::new(&[video_track(1, &[])], vec![cluster(0, &blocks)]);
    let mut seek = |block_position: Option<u64>| {
        let cues = |cluster: u64| {
            let mut position = [uint(CUE_TRACK, 1), uint(CUE_CLUSTER_POSITION, cluster)].concat();
            position.extend(
                block_position
                    .map(|block| uint(CUE_RELATIVE_POSITION, block))
                    .unwrap_or_default(),
            );
            let point = [uint(CUE_TIME, 20_000), element(CUE_TRACK_POSITIONS, &position)].concat();
            element(CUES, &element(CUE_POINT, &point))
        };
        recording.tags = cues(0);
        recording.tags = cues(File::read(recording.encode()).cluster_positions()[0]);
        let bytes = recording.encode();
        let count = Rc::new(RefCell::new(0));
        let input = Counter {
            input: Cursor::new(&bytes),
            count: Rc::clone(&count),
        };
        let mut reader = Reader::new(input).expect("open the file");
        assert_eq!(reader.seek(20_050 * MS).expect("seek"), Some(20_000 * MS));
        let count = *count.borrow();
        count
    };
    let without_position = seek(None);
    let with_position = seek(Some(position));
    assert!(
        with_position * 20 < without_position,
        "{with_position} bytes instead of {without_position}"
    );
    // A wrong position is ignored.
    assert!(seek(Some(position + 1)) >= without_position);
}

/// A cue can lead to a cluster that reading does not reach.
#[test]
fn seeking_again_in_a_damaged_file_gives_the_same_keyframe() {
    let [first, second] = [0, 100].map(|time| cluster(time, &[block(1, 0, KEYFRAME, b"key")]));
    let damage = [0; 8];
    let mut recording = files::Recording::new(&[video_track(1, &[])], vec![first.clone()]);
    // The position of what is before the second cluster.
    let distance = element(CLUSTER, &first).len() + damage.len();
    let mut start = 100;
    for _ in 0..2 {
        let position = [uint(CUE_TRACK, 1), uint(CUE_CLUSTER_POSITION, start + distance as u64)];
        let point = [uint(CUE_TIME, 100), element(CUE_TRACK_POSITIONS, &position.concat())];
        recording.tags = element(CUES, &element(CUE_POINT, &point.concat()));
        start = File::read(recording.encode()).cluster_positions()[0];
    }
    recording.trailer = [&damage[..], &element(VOID, b"empty"), &element(CLUSTER, &second)].concat();
    let mut reader = Reader::new(Cursor::new(recording.encode())).expect("open the file");
    for _ in 0..2 {
        assert_eq!(reader.seek(100 * MS).expect("seek"), Some(0));
    }
}

/// Cues of the clusters of a file, with their times and their distances from the first one.
fn cues_at(first: u64, places: &[(u64, u64)]) -> Vec<u8> {
    let to_point = |(time, distance): &(u64, u64)| {
        // The size of the cues must not depend on the positions.
        let position = element(CUE_CLUSTER_POSITION, &(first + distance).to_be_bytes());
        let positions = [uint(CUE_TRACK, 1), position].concat();
        element(
            CUE_POINT,
            &[uint(CUE_TIME, *time), element(CUE_TRACK_POSITIONS, &positions)].concat(),
        )
    };
    element(CUES, &places.iter().flat_map(to_point).collect::<Vec<_>>())
}

/// The other cues still lead to what is after damage.
#[test]
fn only_wrong_cues_are_dropped() {
    let clusters = [0, 100, 200, 300].map(|time| cluster(time, &[block(1, 0, KEYFRAME, b"key")]));
    let len = element(CLUSTER, &clusters[1]).len() as u64;
    let start = element(CLUSTER, &clusters[0]).len() as u64;
    let damage = [0; 8];
    let mut recording = files::Recording::new(&[video_track(1, &[])], clusters[..2].to_vec());
    let after = start + len + damage.len() as u64;
    // The third one leads to the damage.
    let places = [
        (0, 0),
        (100, start),
        (150, start + len),
        (200, after),
        (300, after + len),
    ];
    let encode = |recording: &mut files::Recording, places: &[(u64, u64)]| {
        recording.tags = cues_at(0, places);
        recording.tags = cues_at(File::read(recording.encode()).cluster_positions()[0], places);
        recording.trailer = [
            &damage[..],
            &element(CLUSTER, &clusters[2]),
            &element(CLUSTER, &clusters[3]),
        ]
        .concat();
        let bytes = recording.encode();
        recording.trailer.clear();
        bytes
    };
    let bytes = encode(&mut recording, &places);
    let expected = [(50, 0), (150, 100), (190, 100), (250, 200), (350, 300)];
    for first in 0..expected.len() {
        let mut reader = Reader::new(Cursor::new(&bytes)).expect("open the file");
        // The result does not depend on the seeks before.
        for (time, keyframe) in expected.iter().cycle().skip(first).take(2 * expected.len()) {
            assert_eq!(reader.seek(time * MS).expect("seek"), Some(keyframe * MS), "{time} ms");
        }
    }

    // With too many wrong ones, none is used. The clusters are then found from the first one.
    let mut places = vec![(0, 0), (200, after)];
    places.extend((0..200).map(|index| (201 + index, after + 1 + index)));
    let bytes = encode(&mut recording, &places);
    let mut reader = Reader::new(Cursor::new(&bytes)).expect("open the file");
    for _ in 0..2 {
        assert_eq!(reader.seek(1_000 * MS).expect("seek"), Some(100 * MS));
        assert_eq!(reader.seek(50 * MS).expect("seek"), Some(0));
    }
}

/// Neither the cues nor the clusters found before may be searched one by one from the end.
#[test]
fn seeking_back_through_many_clusters_is_fast() {
    let count = 20_000;
    let first = cluster(0, &[block(2, 0, KEYFRAME, b"key")]);
    let others =
        (1..count).map(|index| cluster(index, &[block(1, 0, KEYFRAME, b"audio"), block(2, 0, DELTA, b"delta")]));
    let clusters = [first].into_iter().chain(others).collect();
    let mut recording = files::Recording::new(&[audio_track(1), video_track(2, &[])], clusters);
    let positions = File::read(recording.encode()).cluster_positions();
    for has_cues in [false, true] {
        if has_cues {
            let encode = |offset: u64| {
                let points = positions.iter().zip(0..).map(|(position, time)| {
                    let position = uint(CUE_CLUSTER_POSITION, position + offset);
                    element(
                        CUE_POINT,
                        &[uint(CUE_TIME, time), element(CUE_TRACK_POSITIONS, &position)].concat(),
                    )
                });
                element(CUES, &points.collect::<Vec<_>>().concat())
            };
            recording.tags = encode(encode(0).len() as u64);
        }
        let bytes = recording.encode();
        let read = Rc::new(RefCell::new(0));
        let input = Counter {
            input: Cursor::new(&bytes),
            count: Rc::clone(&read),
        };
        let mut reader = Reader::new(input).expect("open the file");
        for _ in 0..2 {
            *read.borrow_mut() = 0;
            assert_eq!(reader.seek(u64::MAX).expect("seek"), Some(0));
            assert!(
                *read.borrow() < 10 * bytes.len(),
                "{} bytes from {}",
                read.borrow(),
                bytes.len()
            );
        }
    }
}

/// The two ways to read files of this crate agree, except where the reader is more tolerant.
#[test]
fn the_reader_agrees_with_the_remuxer() {
    let mut keep_all = RemuxOptions::default();
    keep_all.keep_all = true;
    for (name, input) in comparable_recordings() {
        let Ok(recording) = Recording::parse_with(Cursor::new(&input), keep_all.clone()) else {
            continue;
        };
        let mut reader = open(&input);
        let mut header = recording.header().clone();
        header.has_only_keyframe_cues = false;
        header.has_sorted_blocks = false;
        header.has_detailed_cues = false;
        header.has_previous_sizes = false;
        header.has_event_list = false;
        if reader.header().tags.is_empty() {
            // Nothing tells that there are some after the clusters.
            header.tags.clear();
            header.chapters.clear();
        }
        assert_eq!(*reader.header(), header, "{name}");
        // The remuxer goes to the next cluster without an error.
        let mut packets = Vec::new();
        loop {
            match reader.next_frame() {
                Ok(Some(packet)) => packets.push((packet.frame.timestamp_ns, packet.frame.data.to_vec())),
                Ok(None) => break,
                Err(_) => {}
            }
        }
        let mut packets = packets.into_iter();
        let mut frames = recording.into_frames();
        while let Ok(Some(frame)) = frames.next_frame() {
            assert_eq!(
                packets.next(),
                Some((frame.timestamp_ns, frame.data.to_vec())),
                "{name}"
            );
        }
    }
}

#[test]
fn tracks_and_durations_are_read() {
    let video = element(VIDEO, &[uint(PIXEL_WIDTH, 64), uint(PIXEL_HEIGHT, 48)].concat());
    let mut recording = files::Recording::new(
        &[
            track(4, 17, b"S_TEXT/UTF8", &[]),
            video_track(7, &[]),
            track(9, 1, b"V_VP9", &[uint(DEFAULT_DURATION, 40 * MS), video].concat()),
        ],
        vec![cluster(
            10,
            &[
                block(4, 0, KEYFRAME, b"text"),
                block_group(7, 0, b"group", &[uint(BLOCK_DURATION, 25)]),
                block(7, 1, KEYFRAME, b"simple"),
                // Two frames of the same size.
                block(9, 2, KEYFRAME | 0x04, b"\x01onetwo"),
                block(30, 2, KEYFRAME, b"unknown track"),
                block(7, -20, KEYFRAME, b"negative"),
            ],
        )],
    );
    recording.info = element(
        INFO,
        &[uint(TIMECODE_SCALE, MS), element(DURATION, &1234.5f64.to_be_bytes())].concat(),
    );
    let bytes = recording.encode();
    let mut reader = open(&bytes);
    assert_eq!(reader.duration_ns(), Some(1_234_500_000));
    let codecs: Vec<_> = reader
        .header()
        .tracks
        .iter()
        .map(|track| track.codec_id.clone())
        .collect();
    assert_eq!(codecs, [CodecId::Vp8, CodecId::Vp9]);

    let mut packets = Vec::new();
    while let Some(packet) = reader.next_frame().expect("read") {
        let (frame, duration) = (packet.frame, packet.duration_ns.map(|duration| duration / MS));
        packets.push((
            frame.track.get(),
            frame.timestamp_ns / MS,
            duration,
            frame.data.to_vec(),
        ));
    }
    let expected: [(_, _, _, &[u8]); 5] = [
        (1, 10, Some(25), b"group"),
        (1, 11, None, b"simple"),
        (2, 12, Some(40), b"one"),
        (2, 52, Some(40), b"two"),
        (1, 0, None, b"negative"),
    ];
    assert_eq!(
        packets,
        expected.map(|(track, time, duration, data)| (track, time, duration, data.to_vec()))
    );
}

#[test]
fn reading_continues_after_a_damaged_cluster() {
    let mut recording = video_recording();
    // A frame size that is larger than the block.
    let damaged = block(1, 40, KEYFRAME | 0x02, b"\x01\xFFdata");
    recording
        .clusters
        .insert(1, cluster(50, &[block(1, 0, KEYFRAME, b"before"), damaged]));

    let bytes = recording.encode();
    let mut reader = open(&bytes);
    let error = read_all(&mut reader).expect_err("damaged block");
    assert!(matches!(error, ParseError::Invalid { .. }));
    assert_eq!(read_all(&mut reader).expect("read").len(), 3);
    assert_eq!(reader.seek(95 * MS).expect("seek"), Some(50 * MS));

    // Without sizes, nothing tells where the next cluster is.
    let bytes = recording.live().encode();
    let mut reader = open(&bytes);
    read_all(&mut reader).expect_err("damaged block");
    assert_eq!(read_all(&mut reader).expect("no error"), []);
    reader.refresh().expect("refresh");
    read_all(&mut reader).expect_err("the same damaged block");
    assert_eq!(reader.seek(200 * MS).expect("seek"), Some(50 * MS));
}

#[test]
fn files_without_frames_or_keyframes_can_be_sought() {
    let empty = files::Recording::new(&[video_track(1, &[])], Vec::new());
    let delta = files::Recording::new(
        &[video_track(1, &[])],
        vec![cluster(0, &[block(1, 0, DELTA, b"delta")])],
    );
    let no_block = files::Recording::new(
        &[video_track(1, &[])],
        vec![
            Vec::new(),
            uint(TIMECODE, 3),
            cluster(5, &[block(1, 0, KEYFRAME, b"key")]),
        ],
    );
    let mut text = audio_video_recording();
    text.tracks = element(TRACKS, &track(1, 17, b"S_TEXT/UTF8", &[]));
    for (recording, count, keyframe) in [
        (empty, 0, None),
        (delta, 1, None),
        (no_block, 1, Some(5)),
        (text, 0, None),
    ] {
        for recording in [recording.clone(), recording.live()] {
            let bytes = recording.encode();
            let mut reader = open(&bytes);
            for time in [0, 3, 5, 1000] {
                assert_eq!(reader.seek(time * MS).expect("seek"), keyframe.map(|time| time * MS));
                assert_eq!(read_all(&mut reader).expect("read").len(), count);
            }
        }
    }
}
