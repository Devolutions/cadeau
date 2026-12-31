//! Copies of files where the times of some pictures are wrong. Each picture needs the one before it.

#![allow(clippy::unwrap_used)] // A panic is how a test fails.

use std::io::Cursor;

use xmf_webm::{
    convert_to_webm, copy_header, cut, join, shorten, split, CopyWriter, Packet, Reader, SplitLimits, Track,
    UnsupportedTracks,
};

use crate::corrupted::Random;
use crate::ebml::{element, uint, PIXEL_HEIGHT, PIXEL_WIDTH, VIDEO};
use crate::files::{audio_track, block, cluster, track, Recording, DELTA, KEYFRAME};

const MS: u64 = 1_000_000;

/// Time between two pictures, in milliseconds.
const PICTURE: u64 = 100;
/// Number of pictures from a keyframe to the next one, which are a cluster.
const GROUP: usize = 10;

/// Makes a file whose pictures have these times, in milliseconds. The data of a picture is its number. There is a packet of
/// sound with each of them, at the right time.
fn encode(times: &[u64]) -> Vec<u8> {
    let size = [uint(PIXEL_WIDTH, 64), uint(PIXEL_HEIGHT, 48)].concat();
    let tracks = [track(1, 1, b"V_VP8", &element(VIDEO, &size)), audio_track(2)];
    let to_cluster = |(group, times): (usize, &[u64])| {
        let start = (group * GROUP) as u64 * PICTURE;
        let relative = |time: u64| i16::try_from(i64::try_from(time).unwrap() - i64::try_from(start).unwrap()).unwrap();
        let blocks = times.iter().enumerate().flat_map(|(index, time)| {
            let flags = if index == 0 { KEYFRAME } else { DELTA };
            let number = group * GROUP + index;
            [
                block(1, relative(*time), flags, number.to_string().as_bytes()),
                block(2, relative(number as u64 * PICTURE), KEYFRAME, b"\x08sound"),
            ]
        });
        cluster(start, &blocks.collect::<Vec<_>>())
    };
    Recording::new(&tracks, times.chunks(GROUP).enumerate().map(to_cluster).collect()).encode()
}

fn right_times(count: usize) -> Vec<u64> {
    (0..count as u64).map(|number| number * PICTURE).collect()
}

fn open(file: &[u8]) -> Reader<Cursor<&[u8]>> {
    Reader::new(Cursor::new(file)).unwrap()
}

/// Returns the number and the time in milliseconds of each picture. All of them must have the one that they need.
fn pictures(copy: &[u8]) -> Vec<(u64, u64)> {
    let mut reader = open(copy);
    let mut pictures: Vec<(u64, u64)> = Vec::new();
    while let Some(packet) = reader.next_frame().unwrap() {
        let frame = packet.frame;
        if frame.track.get() != 1 {
            continue;
        }
        let number: u64 = std::str::from_utf8(frame.data).unwrap().parse().unwrap();
        let last = pictures.last().copied();
        let has_last = last.is_some_and(|(last, _)| last + 1 == number);
        assert!(frame.is_keyframe || has_last, "{number} after {pictures:?}");
        assert!(last.map_or(true, |(_, time)| time <= frame.timestamp_ns / MS));
        pictures.push((number, frame.timestamp_ns / MS));
    }
    pictures
}

fn output() -> Cursor<Vec<u8>> {
    Cursor::new(Vec::new())
}

/// Copies a file in all the ways, and returns the pictures of the copies that have all of them.
fn copy_all_ways(file: &[u8]) -> Vec<Vec<(u64, u64)>> {
    let mut reader = open(file);
    let mut whole = Vec::new();
    whole.push(cut(&mut reader, 0, None, output()).unwrap().0);
    whole.push(
        convert_to_webm(&mut reader, output(), UnsupportedTracks::Refuse)
            .unwrap()
            .0,
    );
    whole.push(shorten(&mut reader, output(), 60_000 * MS, |_, _| true).unwrap().0);

    let header = copy_header(&mut reader).unwrap();
    let mut writer = CopyWriter::new(output(), header).unwrap();
    reader.rewind();
    while let Some(packet) = reader.next_frame().unwrap() {
        writer.write(packet).unwrap();
    }
    whole.push(writer.finish(0).unwrap());

    for (start, end) in [
        (1_000, Some(2_050)),
        (1_500, Some(1_700)),
        (2_000, None),
        (0, Some(950)),
    ] {
        if let Ok((copy, _)) = cut(&mut reader, start * MS, end.map(|end| end * MS), output()) {
            pictures(copy.get_ref());
        }
    }
    // Nothing can be heard, and few pictures change.
    let is_active = |track: &Track, packet: Packet<'_>| track.is_video() && packet.frame.data.ends_with(b"7");
    let (copy, _) = shorten(&mut reader, output(), 100 * MS, is_active).unwrap();
    pictures(copy.get_ref());
    let limits = SplitLimits {
        max_duration_ns: Some(1_000 * MS),
        max_size: None,
    };
    let _ = split(&mut reader, limits, |_| Ok(output()));

    let mut inputs = [file, file].map(open);
    let (copy, _) = join(&mut inputs, output()).unwrap();
    let joined = pictures(copy.get_ref());
    assert_eq!(joined.len() % 2, 0);
    whole.iter().map(|copy| pictures(copy.get_ref())).collect()
}

#[test]
fn a_time_that_goes_back_becomes_the_one_before() {
    let mut times = right_times(30);
    times[14] = 1_150;
    let mut expected: Vec<_> = (0..).zip(right_times(30)).collect();
    expected[14].1 = 1_300;
    for copy in copy_all_ways(&encode(&times)) {
        assert_eq!(copy, expected);
    }

    // A time that is too late is the one before for the next pictures.
    times[14] = 1_700;
    expected[14..18].iter_mut().for_each(|picture| picture.1 = 1_700);
    for copy in copy_all_ways(&encode(&times)) {
        assert_eq!(copy, expected);
    }
}

/// The picture that a cut starts with, or ends before, can come before one whose time is on the other side.
#[test]
fn wrong_times_do_not_break_a_cut() {
    let copy = |times: &[u64], start: u64, end: Option<u64>| {
        let (copy, _) = cut(&mut open(&encode(times)), start * MS, end.map(|end| end * MS), output()).unwrap();
        let pictures = pictures(copy.get_ref());
        pictures.iter().map(|(number, _)| *number).collect::<Vec<_>>()
    };
    let mut times = right_times(40);
    times[13] = 950;
    assert_eq!(copy(&times, 1_000, None), (10..40).collect::<Vec<_>>());

    // The pictures after the one that is left out come back at the next keyframe.
    let mut times = right_times(40);
    times[13] = 2_600;
    let expected: Vec<_> = (10..13).chain(20..25).collect();
    assert_eq!(copy(&times, 1_000, Some(2_500)), expected);
}

/// After a long still part, the first pictures of a cut are put closer to each other.
#[test]
fn wrong_times_before_a_still_part_are_handled() {
    let to_block = |(number, time): (usize, i16)| {
        let flags = if number == 0 { KEYFRAME } else { DELTA };
        block(1, time, flags, number.to_string().as_bytes())
    };
    let size = [uint(PIXEL_WIDTH, 64), uint(PIXEL_HEIGHT, 48)].concat();
    let video = track(1, 1, b"V_VP8", &element(VIDEO, &size));
    for times in [
        [0, 100, 200, 25_000],
        [0, 200, 100, 25_000],
        [0, 21_000, 100, 25_000],
        [100, 0, 200, 25_000],
    ] {
        let blocks: Vec<_> = times.into_iter().enumerate().map(to_block).collect();
        let file = Recording::new(std::slice::from_ref(&video), vec![cluster(0, &blocks)]).encode();
        let (copy, _) = cut(&mut open(&file), 20_000 * MS, None, output()).unwrap();
        assert_eq!(pictures(copy.get_ref()).len(), 4, "{times:?}");
    }
}

#[test]
fn random_times_do_not_change_the_order() {
    let mut random = Random(11);
    for _ in 0..300 {
        let mut times = right_times(40);
        for _ in 0..=random.below(4) {
            let index = random.below(times.len());
            // The copies refuse sound that is more than one second late.
            times[index] = (times[index] + random.next() % 900).saturating_sub(random.next() % 1_500);
        }
        for copy in copy_all_ways(&encode(&times)) {
            assert_eq!(copy.len(), times.len());
        }
    }
}
