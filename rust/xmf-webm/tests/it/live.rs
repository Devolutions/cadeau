//! Tests of players that join a live stream after its start.

#![allow(clippy::unwrap_used)] // A panic is how a test fails.

use std::io::Cursor;

use xmf_webm::{
    BlockAddition, CodecId, Dimensions, Frame, LiveStart, LiveStream, Muxer, Packet, ParseError, Reader, SegmentHeader,
    TextCue, TextKind, Track,
};

use crate::corrupted::Random;
use crate::ebml::{
    element, uint, BLOCK_DURATION, CONTENT_ENCODING, CONTENT_ENCODINGS, CONTENT_ENCODING_TYPE, PIXEL_HEIGHT,
    PIXEL_WIDTH, PREV_SIZE, REFERENCE_BLOCK, TRACKS, VIDEO, VOID,
};
use crate::files::{
    audio_track, audio_video_recording, block, block_group, cluster, simple_tag, track, video_recording, video_track,
    Recording, DELTA, KEYFRAME,
};

/// Track, time in milliseconds, whether it is a keyframe, and data.
type Content = (u8, u64, bool, Vec<u8>);

fn frames(stream: &[u8]) -> Vec<Content> {
    let mut reader = Reader::new(Cursor::new(stream)).unwrap();
    let mut frames = Vec::new();
    while let Some(Packet { frame, .. }) = reader.next_frame().unwrap() {
        let time = frame.timestamp_ns / 1_000_000;
        frames.push((frame.track.get(), time, frame.is_keyframe, frame.data.to_vec()));
    }
    frames
}

/// Five seconds of video, sound and events, with a keyframe each second. The size changes in the middle.
fn live_stream() -> Vec<u8> {
    let mut header = SegmentHeader::new("tests");
    header.has_sorted_blocks = true;
    let size = Dimensions::new(640, 480);
    let video = header.add_track(Track::video(CodecId::Vp8, size)).unwrap();
    let mut sound = Track::audio(CodecId::Opus, 48_000.0, 1);
    sound.codec_private = Some(b"OpusHead".to_vec());
    let sound = header.add_track(sound).unwrap();
    let events = header.add_track(Track::text(TextKind::Metadata)).unwrap();

    let mut muxer = Muxer::new_live(Vec::new(), header).unwrap();
    for index in 0..50 {
        let time = index * 100_000_000;
        let frame = |track, is_keyframe, timestamp_ns, data| Frame {
            track,
            timestamp_ns,
            is_keyframe,
            discard_padding_ns: None,
            data,
        };
        let text = format!("picture {index}");
        muxer
            .write_frame(frame(video, index % 10 == 0, time, text.as_bytes()))
            .unwrap();
        for part in 0..5 {
            muxer
                .write_frame(frame(sound, true, time + part * 20_000_000, b"sound"))
                .unwrap();
        }
        if index % 7 == 3 {
            muxer
                .write_text(events, time, Some(1_000_000_000), &TextCue::new("event"))
                .unwrap();
        }
    }
    muxer.finalize().unwrap()
}

/// Gives the stream in pieces, and checks what a player gets if it comes after each one. Returns the times of the starts.
fn check(stream: &[u8], main_track: u8, piece_len: usize) -> Vec<u64> {
    let expected = frames(stream);
    let mut live = LiveStream::new();
    let mut times = Vec::new();
    let mut received = 0;
    for piece in stream.chunks(piece_len) {
        live.write(piece).unwrap();
        received += piece.len();
        let Some(LiveStart { data, time_ns }) = live.start().unwrap() else {
            assert_eq!(times, [], "at {received}");
            continue;
        };
        let time = time_ns / 1_000_000;
        if times.last() != Some(&time) {
            times.push(time);
        }

        let actual = frames(&[data, &stream[received..]].concat());
        assert_eq!(actual, expected[expected.len() - actual.len()..], "at {received}");
        let (track, first_time, is_keyframe, _) = &actual[0];
        assert_eq!(
            (*track, *first_time, *is_keyframe),
            (main_track, time, true),
            "at {received}"
        );
        // It has at least the keyframe, and no other keyframe that is complete.
        let present = frames(data);
        let is_key = |(track, _, is_keyframe, _): &&Content| *track == main_track && *is_keyframe;
        assert_eq!(present.iter().filter(is_key).count(), 1, "at {received}");
    }
    times
}

#[test]
fn player_can_join_at_any_byte() {
    let stream = live_stream();
    assert_eq!(check(&stream, 1, 1), [0, 1000, 2000, 3000, 4000]);
    for piece_len in [2, 7, 100] {
        assert_eq!(check(&stream, 1, piece_len), [0, 1000, 2000, 3000, 4000]);
    }
    // The first keyframes are not seen.
    assert_eq!(check(&stream, 1, stream.len()), [4000]);
}

#[test]
fn start_does_not_depend_on_the_pieces() {
    let stream = live_stream();
    let mut one_by_one = LiveStream::new();
    for (index, byte) in stream.iter().enumerate() {
        one_by_one.write(&[*byte]).unwrap();
        one_by_one.write(&[]).unwrap();
        let mut at_once = LiveStream::new();
        at_once.write(&stream[..=index]).unwrap();
        assert_eq!(one_by_one.start().unwrap(), at_once.start().unwrap());
    }
}

#[test]
fn streams_of_other_programs_can_be_joined() {
    // The clusters have a size, and the video is not the first track.
    let known_sizes = audio_video_recording().encode();
    assert_eq!(check(&known_sizes, 2, 1), [5, 85]);
    assert_eq!(check(&audio_video_recording().live().encode(), 2, 1), [5, 85]);
    let tags = [simple_tag(b"TITLE", b"Live")];
    assert_eq!(check(&video_recording().with_tags(&tags).encode(), 1, 3), [0, 100]);

    // Without video, any packet of sound is a start.
    let blocks = [0, 20, 40].map(|time| block(3, time, KEYFRAME, b"sound"));
    let sound = Recording::new(&[audio_track(3)], vec![cluster(1000, &blocks)]);
    // `Reader` numbers the tracks again.
    assert_eq!(check(&sound.live().encode(), 1, 1), [1000, 1020, 1040]);
}

#[test]
fn keyframes_can_be_in_groups() {
    let reference = uint(REFERENCE_BLOCK, 20);
    let duration = uint(BLOCK_DURATION, 20);
    let blocks = [
        block_group(1, 0, b"first", std::slice::from_ref(&duration)),
        block_group(1, 20, b"second", &[duration.clone(), reference.clone()]),
        block_group(1, 40, b"third", &[duration]),
        block_group(1, 60, b"fourth", &[reference]),
    ];
    let children = [uint(PREV_SIZE, 100), element(VOID, &[0; 10])];
    let recording = Recording::new(
        &[video_track(1, &[])],
        vec![cluster(500, &[&children[..], &blocks].concat())],
    );
    assert_eq!(check(&recording.encode(), 1, 1), [500, 540]);
}

#[test]
fn transparent_pictures_can_be_joined() {
    let mut track = Track::video(CodecId::Vp8, Dimensions::new(64, 48));
    track.video_settings_mut().unwrap().has_alpha = true;
    let mut header = SegmentHeader::new("tests");
    let video = header.add_track(track).unwrap();
    let mut muxer = Muxer::new_live(Vec::new(), header).unwrap();
    for index in 0..6 {
        let additions = [BlockAddition {
            id: 1,
            data: b"transparency".to_vec(),
        }];
        let frame = Frame {
            track: video,
            timestamp_ns: index * 1_000_000_000,
            is_keyframe: index % 3 == 0,
            discard_padding_ns: None,
            data: b"picture",
        };
        let mut packet = Packet::new(frame);
        packet.additions = &additions;
        muxer.write_packet(packet).unwrap();
    }
    assert_eq!(check(&muxer.finalize().unwrap(), 1, 1), [0, 3000]);
}

#[test]
fn frames_are_not_read() {
    // Encryption changes the frames, but not what is around them.
    let encoding = element(
        CONTENT_ENCODINGS,
        &element(CONTENT_ENCODING, &uint(CONTENT_ENCODING_TYPE, 1)),
    );
    let size = [uint(PIXEL_WIDTH, 640), uint(PIXEL_HEIGHT, 480)].concat();
    let settings = [element(VIDEO, &size), encoding].concat();
    let mut recording = video_recording();
    recording.tracks = element(TRACKS, &track(1, 1, b"V_VP8", &settings));
    let stream = recording.live().encode();
    let mut live = LiveStream::new();
    live.write(&stream).unwrap();
    let start = live.start().unwrap().unwrap();
    assert_eq!(start.time_ns, 100_000_000);
    assert!(start.data.ends_with(&block(1, 67, DELTA, b"sixth")));
    let position = start.data.windows(6).position(|bytes| bytes == b"fourth");
    assert!(position.is_some());
    assert!(!start.data.windows(5).any(|bytes| bytes == b"third"));
}

#[test]
fn memory_has_a_limit() {
    let blocks = |sizes: &[(bool, usize)]| -> Vec<Vec<u8>> {
        let encode = |(index, (is_keyframe, size)): (usize, &(bool, usize))| {
            let flags = if *is_keyframe { KEYFRAME } else { DELTA };
            block(1, i16::try_from(index).unwrap(), flags, &vec![7; *size])
        };
        sizes.iter().enumerate().map(encode).collect()
    };
    let sizes = [
        (true, 400),
        (false, 400),
        (false, 400),
        (true, 300),
        (false, 100),
        (true, 5000),
        (false, 100),
        (true, 200),
    ];
    let recording = Recording::new(&[video_track(1, &[])], vec![cluster(0, &blocks(&sizes))]);
    let stream = recording.live().encode();
    for piece_len in [1, 50, 100] {
        let mut live = LiveStream::with_max_size(1000);
        let mut times = Vec::new();
        for piece in stream.chunks(piece_len) {
            live.write(piece).unwrap();
            let start = live.start().unwrap();
            assert!(start.map_or(0, |start| start.data.len()) <= 1000);
            let time = start.map(|start| start.time_ns / 1_000_000);
            if times.last() != Some(&time) {
                times.push(time);
            }
        }
        // The size of the third frame, then the one of the large keyframe, are above the limit.
        assert_eq!(times, [None, Some(0), None, Some(3), None, Some(7)], "{piece_len}");
    }

    let error = LiveStream::with_max_size(20).write(&stream).unwrap_err();
    assert!(error.to_string().contains("the header is too large"), "{error}");
}

fn error_of(pieces: &[&[u8]]) -> String {
    let mut live = LiveStream::new();
    let result = pieces.iter().try_for_each(|piece| live.write(piece));
    let error = result.unwrap_err();
    assert!(matches!(error, ParseError::Invalid { .. }), "{error:?}");
    // It stays.
    assert_eq!(live.write(&[]).unwrap_err().to_string(), error.to_string());
    assert_eq!(live.start().unwrap_err().to_string(), error.to_string());
    error.to_string()
}

#[test]
fn damaged_streams_are_refused() {
    let stream = live_stream();
    let expect = |pieces: &[&[u8]], reason: &str| {
        let error = error_of(pieces);
        assert!(error.contains(reason), "{error}");
    };
    expect(&[b"<html><body>"], "the EBML header is missing");
    expect(&[b"\0\0\0\x20ftypisom"], "an integer is longer than 8 bytes");
    // It must be given from the start.
    expect(&[&stream[600..]], "");
    expect(&[&stream, &stream], "another recording starts");

    let mut without_tracks = video_recording();
    without_tracks.tracks = Vec::new();
    expect(&[&without_tracks.encode()], "the header is incomplete");
    without_tracks.tracks = element(TRACKS, &[]);
    expect(&[&without_tracks.encode()], "there are no tracks");

    let mut without_timecode = video_recording();
    without_timecode.clusters = vec![block(1, 0, KEYFRAME, b"first")];
    expect(&[&without_timecode.encode()], "a cluster has no timecode");
}

#[test]
fn lost_pieces_are_found_or_harmless() {
    let stream = live_stream();
    let mut errors = 0;
    for position in (400..stream.len() - 100).step_by(37) {
        let mut live = LiveStream::new();
        let result = [&stream[..position], &stream[position + 50..]]
            .iter()
            .try_for_each(|piece| live.write(piece));
        errors += usize::from(result.is_err());
    }
    assert!(errors > 0);
}

#[test]
fn damage_causes_no_panic() {
    let mut random = Random(14);
    let streams = [live_stream(), audio_video_recording().encode()];
    for _ in 0..3000 {
        let mut stream = streams[random.below(streams.len())].clone();
        for _ in 0..=random.below(4) {
            let position = random.below(stream.len());
            stream[position] = random.byte();
        }
        let mut live = LiveStream::with_max_size(2000);
        let mut rest = &stream[..];
        while !rest.is_empty() {
            let (piece, next) = rest.split_at(1 + random.below(rest.len().min(500)));
            rest = next;
            if live.write(piece).is_err() {
                break;
            }
            if let Some(start) = live.start().unwrap() {
                assert!(start.data.len() <= 2000);
            }
        }
    }
}
