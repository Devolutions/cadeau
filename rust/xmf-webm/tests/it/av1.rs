//! Tests of AV1 tracks: codec private data, stored units and keyframes.

use std::io::Cursor;

use xmf_webm::{Av1Config, CodecId, Dimensions, Frame, MuxError, Muxer, Recording, SegmentHeader, Track, TrackNumber};

use crate::ebml::{
    element, uint, File, CLUSTER, CODEC_ID, CODEC_PRIVATE, CUES, CUE_POINT, CUE_TIME, PIXEL_HEIGHT, PIXEL_WIDTH,
    TRACKS, TRACK_ENTRY, VIDEO,
};
use crate::files::{block, cluster, track, DELTA, KEYFRAME};
use crate::remux::remux;

const DELIMITER: [u8; 2] = [0x12, 0];
const PADDING: [u8; 4] = [0x7A, 2, 0xAA, 0x80];
/// Sequence header of a 64x48 stream with 8 bits and 4:2:0 subsampling.
const SEQUENCE: [u8; 13] = [0x0A, 0x0B, 0x02, 0, 0, 0x05, 0x15, 0x7F, 0xBC, 0x4A, 0xF9, 0, 0x40];
/// Its codec private data.
const PRIVATE: [u8; 17] = [
    0x81, 0, 0x0C, 0, 0x0A, 0x0B, 0x02, 0, 0, 0x05, 0x15, 0x7F, 0xBC, 0x4A, 0xF9, 0, 0x40,
];
/// Starts of frames. The rest is not valid, but it does not matter here.
const KEY_FRAME: [u8; 4] = [0x32, 2, 0x10, 1];
const HIDDEN_KEY_FRAME: [u8; 4] = [0x32, 2, 0x00, 1];
const INTER_FRAME: [u8; 4] = [0x32, 2, 0x30, 2];
const INTRA_ONLY_FRAME: [u8; 4] = [0x32, 2, 0x50, 2];
/// Header that shows a frame decoded before.
const EXISTING_FRAME: [u8; 3] = [0x1A, 1, 0x88];
const REPEATED_HEADER: [u8; 3] = [0x3A, 1, 0x10];

fn first_packet() -> Vec<u8> {
    [&DELIMITER[..], &SEQUENCE, &KEY_FRAME].concat()
}

fn av1_header() -> (SegmentHeader, TrackNumber) {
    let config = Av1Config::from_packet(&first_packet()).expect("config");
    let mut header = SegmentHeader::new("tests");
    let video = header.add_track(Track::av1(&config)).expect("add track");
    (header, video)
}

fn mux(packets: &[(bool, Vec<u8>)]) -> File {
    let (header, track) = av1_header();
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).expect("create muxer");
    for (index, (is_keyframe, data)) in (0..).zip(packets) {
        let frame = Frame {
            track,
            timestamp_ns: index * 100_000_000,
            is_keyframe: *is_keyframe,
            discard_padding_ns: None,
            data,
        };
        muxer.write_frame(frame).expect("write frame");
    }
    File::read(muxer.finalize().expect("finalize").into_inner())
}

/// Returns what the file has for a packet that the caller says is a keyframe.
fn stored(packet: &[u8]) -> (bool, Vec<u8>) {
    let file = mux(&[(true, packet.to_vec())]);
    let [frame] = file.frames().try_into().expect("one frame");
    (frame.is_keyframe, frame.data)
}

fn hex(digits: &str) -> Vec<u8> {
    let digits: Vec<_> = digits
        .chars()
        .filter_map(|digit| digit.to_digit(16))
        .map(|digit| u8::try_from(digit).expect("digit"))
        .collect();
    digits.chunks(2).map(|pair| pair[0] << 4 | pair[1]).collect()
}

/// The streams come from libaom, SVT-AV1 and rav1e, and the private data from FFmpeg.
#[test]
fn the_private_data_describes_the_stream() {
    for (name, width, height, expected) in [
        ("4:2:0", 64, 48, "81000c00 0a0b 020000 05157fbc4af90040"),
        ("monochrome", 64, 48, "81001c00 0a0a 00000002aff79b5f2540"),
        ("4:4:4", 64, 48, "813f0000 0a0d 200000f957fbc42152040404a0"),
        ("RGB", 64, 48, "81200000 0a0d 20000002aff79b5f2404340080"),
        ("4:4:4, 10 bits", 64, 48, "81204000 0a0a 20000002aff79b5f2840"),
        ("4:2:2, 12 bits", 64, 48, "81406800 0a0a 40000002aff79b5f2c44"),
        ("large", 4096, 2304, "81300000 0a0e 20000082efffe3fdcaf92021a004"),
        (
            "timing and decoder model",
            64,
            48,
            "81200000 0a20 2400000004000000297800 00000a53000003 5f915f90baaff79b5f2404340080",
        ),
    ] {
        let expected = hex(expected);
        let packet = [&DELIMITER[..], &expected[4..], &KEY_FRAME].concat();
        let config = Av1Config::from_packet(&packet).expect(name);
        assert_eq!(config.codec_private(), expected, "{name}");
        assert_eq!(config.size(), Dimensions::new(width, height), "{name}");
    }
}

#[test]
fn the_private_data_has_a_size_even_when_the_packet_does_not() {
    let without_size = [&[0x08][..], &SEQUENCE[2..]].concat();
    let config = Av1Config::from_packet(&without_size).expect("config");
    assert_eq!(config.codec_private(), PRIVATE);
}

#[test]
fn packets_without_a_valid_sequence_header_have_no_config() {
    assert_eq!(Av1Config::from_packet(&[]), None);
    assert_eq!(Av1Config::from_packet(&KEY_FRAME), None);
    let forbidden_bit = [&[0x80, 0][..], &SEQUENCE].concat();
    assert_eq!(Av1Config::from_packet(&forbidden_bit), None);
    let endless_size = [&[0x0A][..], &[0xFF; 12]].concat();
    assert_eq!(Av1Config::from_packet(&endless_size), None);

    for len in 0..SEQUENCE.len() {
        assert_eq!(Av1Config::from_packet(&SEQUENCE[..len]), None, "{len} bytes");
    }
    // Headers that are cut, in a unit of the right size. The end of a header is not needed.
    for len in 0..8 {
        let unit = [&[0x0A, len][..], &SEQUENCE[2..][..len.into()]].concat();
        assert_eq!(Av1Config::from_packet(&unit), None, "header of {len} bytes");
    }
}

#[test]
fn a_track_has_the_settings_of_the_stream() {
    let file = mux(&[(true, first_packet())]);
    assert_eq!(file.payloads(&[TRACKS, TRACK_ENTRY, CODEC_ID]), [b"V_AV1"]);
    assert_eq!(file.payloads(&[TRACKS, TRACK_ENTRY, CODEC_PRIVATE]), [PRIVATE]);
    assert_eq!(file.uints(&[TRACKS, TRACK_ENTRY, VIDEO, PIXEL_WIDTH]), [64]);
    assert_eq!(file.uints(&[TRACKS, TRACK_ENTRY, VIDEO, PIXEL_HEIGHT]), [48]);
}

#[test]
fn blocks_do_not_have_delimiters_padding_and_repeated_headers() {
    let expected = [&SEQUENCE[..], &KEY_FRAME].concat();
    assert_eq!(stored(&first_packet()), (true, expected.clone()));
    assert_eq!(stored(&expected), (true, expected.clone()));

    let packet = [
        &DELIMITER[..],
        &PADDING,
        &SEQUENCE,
        &PADDING,
        &KEY_FRAME,
        &REPEATED_HEADER,
        &PADDING,
    ]
    .concat();
    assert_eq!(stored(&packet), (true, expected));
}

#[test]
fn a_last_unit_without_a_size_is_kept_as_it_is() {
    let units = [&SEQUENCE[..], &[0x30, 0x10, 1, 2, 3]].concat();
    let packet = [&DELIMITER[..], &units].concat();
    assert_eq!(stored(&packet), (true, units));
}

#[test]
fn only_real_keyframes_are_marked() {
    let is_marked = |units: &[&[u8]]| stored(&units.concat()).0;
    assert!(is_marked(&[&SEQUENCE, &KEY_FRAME]));
    assert!(is_marked(&[&SEQUENCE, &KEY_FRAME, &INTER_FRAME]));
    assert!(!is_marked(&[&KEY_FRAME]));
    assert!(!is_marked(&[&KEY_FRAME, &SEQUENCE]));
    assert!(!is_marked(&[&SEQUENCE]));
    for frame in [&HIDDEN_KEY_FRAME[..], &INTER_FRAME, &INTRA_ONLY_FRAME, &EXISTING_FRAME] {
        assert!(!is_marked(&[&SEQUENCE, frame]), "{frame:x?}");
    }

    // The caller can still decide that a keyframe is not marked.
    assert!(!mux(&[(false, first_packet())]).frames()[0].is_keyframe);
}

#[test]
fn damaged_packets_are_stored_unchanged() {
    let packet = [&DELIMITER[..], &SEQUENCE, &[0x32, 100, 0x10]].concat();
    assert_eq!(stored(&packet), (true, packet));
}

#[test]
fn a_packet_with_nothing_to_store_is_rejected() {
    let (header, track) = av1_header();
    let mut muxer = Muxer::new_live(Vec::new(), header).expect("create muxer");
    let result = muxer.write_frame(Frame {
        track,
        timestamp_ns: 0,
        is_keyframe: false,
        discard_padding_ns: None,
        data: &DELIMITER,
    });
    assert!(matches!(result, Err(MuxError::InvalidFrame(_))), "{result:?}");
}

#[test]
fn clusters_and_cues_start_at_keyframes() {
    let delta = [&DELIMITER[..], &INTER_FRAME].concat();
    let file = mux(&[
        (true, first_packet()),
        (false, delta.clone()),
        (true, first_packet()),
        (true, delta),
    ]);
    let keyframes: Vec<_> = file.frames().iter().map(|frame| frame.is_keyframe).collect();
    assert_eq!(keyframes, [true, false, true, false]);
    assert_eq!(file.all(&[CLUSTER]).len(), 2);
    assert_eq!(file.uints(&[CUES, CUE_POINT, CUE_TIME]), [0, 200]);
}

#[test]
fn other_codecs_are_stored_unchanged() {
    for codec in [CodecId::Vp8, CodecId::Vp9] {
        let mut header = SegmentHeader::new("tests");
        let track = header
            .add_track(Track::video(codec, Dimensions::new(64, 48)))
            .expect("add track");
        let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).expect("create muxer");
        let data = [&DELIMITER[..], &INTER_FRAME].concat();
        muxer
            .write_frame(Frame {
                track,
                timestamp_ns: 0,
                is_keyframe: true,
                discard_padding_ns: None,
                data: &data,
            })
            .expect("write frame");
        let file = File::read(muxer.finalize().expect("finalize").into_inner());
        let [frame] = file.frames().try_into().expect("one frame");
        assert!(frame.is_keyframe);
        assert_eq!(frame.data, data);
    }
}

/// Recording by a program that stores the packets of the encoder as they are.
fn recording_with_delimiters() -> crate::files::Recording {
    let settings = [
        element(CODEC_PRIVATE, &PRIVATE),
        element(VIDEO, &[uint(PIXEL_WIDTH, 64), uint(PIXEL_HEIGHT, 48)].concat()),
    ]
    .concat();
    let delta = [&DELIMITER[..], &INTER_FRAME].concat();
    let blocks = [block(1, 0, KEYFRAME, &first_packet()), block(1, 100, DELTA, &delta)];
    crate::files::Recording::new(
        &[track(1, 1, b"V_AV1", &settings)],
        vec![cluster(0, &blocks), cluster(200, &blocks)],
    )
}

#[test]
fn remuxing_keeps_the_settings_and_cleans_the_blocks() {
    let key = [&SEQUENCE[..], &KEY_FRAME].concat();
    for input in [recording_with_delimiters(), recording_with_delimiters().live()] {
        let file = remux(&input.encode()).expect("remux");
        assert_eq!(file.payloads(&[TRACKS, TRACK_ENTRY, CODEC_PRIVATE]), [PRIVATE]);
        assert_eq!(file.uints(&[CUES, CUE_POINT, CUE_TIME]), [0, 200]);
        let frames: Vec<_> = file
            .frames()
            .into_iter()
            .map(|frame| (frame.timecode, frame.is_keyframe, frame.data))
            .collect();
        let delta = INTER_FRAME.to_vec();
        let expected = [
            (0, true, key.clone()),
            (100, false, delta.clone()),
            (200, true, key.clone()),
            (300, false, delta),
        ];
        assert_eq!(frames, expected);

        // A clean file stays the same.
        assert_eq!(remux(&file.bytes).expect("remux again").frames(), file.frames());
    }
}

#[test]
fn a_live_recording_is_repaired_wherever_it_ends() {
    let input = recording_with_delimiters().live().encode();
    let complete = remux(&input).expect("remux").frames();
    let mut most_frames = 0;
    for len in 0..=input.len() {
        // The start of the file is needed.
        let Ok(recording) = Recording::parse(Cursor::new(&input[..len])) else {
            assert_eq!(most_frames, 0, "{len} bytes");
            continue;
        };
        let Ok(output) = recording.remux(Cursor::new(Vec::new())) else {
            continue;
        };
        let frames = File::read(output.into_inner()).frames();
        assert_eq!(frames, complete[..frames.len()], "{len} bytes");
        assert!(frames.len() >= most_frames, "{len} bytes");
        most_frames = frames.len();
    }
    assert_eq!(most_frames, complete.len());
}
