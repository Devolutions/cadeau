//! Tests of the parameter sets: how they are read, and what happens when they change.

use std::io::Cursor;

use xmf_mp4::{Dimensions, Frame, Muxer, Recording};

use crate::boxes::{File, SampleEntry};
use crate::outputs::Bytes;
use crate::streams::{header, length_prefixed, mux, mux_live, pps, small_frame, SpsSettings, TestFrame, MS};

const SLICE: &[u8] = &[0x65, 0x81, 7];

fn keyframe(time_ms: u64, units: &[&[u8]]) -> TestFrame {
    TestFrame::new(time_ms, true, units)
}

/// Returns the types of the NAL units of each sample.
fn unit_types<B: Bytes>(file: &File<B>) -> Vec<Vec<u8>> {
    let samples = match file.indexed_samples() {
        samples if samples.is_empty() => file.fragments().concat(),
        samples => samples,
    };
    let types = |mut sample: &[u8]| {
        let mut types = Vec::new();
        while let [_, _, _, len, first, ..] = sample {
            types.push(first & 31);
            sample = &sample[4 + usize::from(*len)..];
        }
        types
    };
    samples.iter().map(|sample| types(&file.data(sample))).collect()
}

#[test]
fn the_size_is_read_from_the_sequence_parameter_set() {
    let baseline = SpsSettings::new(1920, 1080);
    let high = SpsSettings {
        profile: 100,
        ..baseline
    };
    for (settings, format) in [
        (SpsSettings::new(16, 16), None),
        (baseline, None),
        (SpsSettings { id: 31, ..baseline }, None),
        (
            SpsSettings {
                profile: 77,
                ..baseline
            },
            None,
        ),
        (
            SpsSettings {
                profile: 77,
                is_interlaced: true,
                ..baseline
            },
            None,
        ),
        (high, Some([0xFD, 0xF8, 0xF8, 0])),
        (
            SpsSettings {
                has_scaling_lists: true,
                ..high
            },
            Some([0xFD, 0xF8, 0xF8, 0]),
        ),
        (
            SpsSettings {
                profile: 122,
                chroma_format: 2,
                depth: 10,
                ..baseline
            },
            Some([0xFE, 0xFA, 0xFA, 0]),
        ),
        (
            SpsSettings {
                profile: 244,
                chroma_format: 3,
                width: 1919,
                height: 1079,
                has_scaling_lists: true,
                ..baseline
            },
            Some([0xFF, 0xF8, 0xF8, 0]),
        ),
    ] {
        let frame = keyframe(0, &[&settings.encode(), &pps(0, 9), SLICE]);
        let bytes = mux(header(), &[frame], None);
        let SampleEntry { boxes, .. } = File::read(bytes.clone()).sample_entry();
        let config = &boxes[0].1;
        let end = [
            [1, 0, 4].as_slice(),
            pps(0, 9).as_slice(),
            format.as_ref().map_or(&[], |bytes| bytes),
        ]
        .concat();
        assert!(config.ends_with(&end), "{settings:?}: {config:?}");

        let recording = Recording::parse(Cursor::new(bytes)).expect("parse");
        assert_eq!(
            recording.dimensions(),
            Dimensions::new(settings.width, settings.height),
            "{settings:?}"
        );
    }
}

#[test]
fn key_frames_have_each_parameter_set_once() {
    let (sps, first, second) = (SpsSettings::new(640, 360).encode(), pps(0, 9), pps(3, 5));
    let file = File::read(mux(
        header(),
        &[
            keyframe(0, &[&sps, &first, &second, SLICE]),
            // The same ones, only some of them, another order, twice, and none.
            keyframe(40, &[&sps, &first, &second, SLICE]),
            keyframe(80, &[&sps, &first, SLICE]),
            keyframe(120, &[&second, &sps, &first, &sps, SLICE]),
            keyframe(160, &[SLICE]),
            TestFrame::new(200, false, &[&first, &[0x41, 0x81, 7]]),
        ],
        None,
    ));
    let SampleEntry { format, boxes, .. } = file.sample_entry();
    assert_eq!(format, "avc1");
    assert!(boxes[0]
        .1
        .ends_with(&[&[2, 0, 4], first.as_slice(), &[0, 4], &second].concat()));
    assert_eq!(
        unit_types(&file),
        [&[7, 8, 8, 5][..]; 5].into_iter().chain([&[1][..]]).collect::<Vec<_>>()
    );
}

#[test]
fn each_key_frame_has_its_parameter_sets_when_they_change() {
    let large = SpsSettings::new(1920, 1080).encode();
    let small = SpsSettings::new(640, 360).encode();
    let pps = pps(0, 9);
    let frames = [
        keyframe(0, &[&large, &pps, SLICE]),
        small_frame(40, None),
        keyframe(80, &[&small, &pps, SLICE]),
        small_frame(120, None),
        keyframe(160, &[SLICE]),
        // Back to the first ones.
        keyframe(200, &[&large, &pps, SLICE]),
    ];
    let types = [
        vec![7, 8, 5],
        vec![1],
        vec![7, 8, 5],
        vec![1],
        vec![7, 8, 5],
        vec![7, 8, 5],
    ];

    let bytes = mux(header(), &frames, Some(240));
    let file = File::read(bytes.clone());
    let SampleEntry {
        format,
        fixed_part: entry,
        ..
    } = file.sample_entry();
    assert_eq!(format, "avc3");
    assert_eq!(entry[24..28], [7, 128, 4, 56], "size of the first frame");
    assert_eq!(unit_types(&file), types);
    let samples = file.indexed_samples();
    assert_eq!(file.data(&samples[4]), length_prefixed([small.as_slice(), &pps, SLICE]));

    // A live stream is described again each time, for Media Source Extensions.
    let live = mux_live(header(), &frames, 240);
    let file = File::read(live.clone());
    assert_eq!(file.sample_entry().format, "avc1");
    assert_eq!(unit_types(&file), types);
    let kinds = file.kinds();
    let fragment = ["moof", "mdat"];
    let description = ["moov", "moof", "mdat"];
    assert_eq!(
        kinds,
        [&["ftyp"], &description[..], &description, &fragment, &description].concat()
    );

    // An unfinished file has no other description, which is found when it is repaired.
    let mut unfinished = bytes;
    let media_data = File::read(unfinished.clone()).one("mdat").clone();
    unfinished.truncate(usize::try_from(media_data.payload.end).expect("small file"));
    for input in [unfinished, live] {
        let recording = Recording::parse(Cursor::new(input)).expect("parse");
        let repaired = File::read(recording.remux(Vec::new()).expect("remux"));
        assert_eq!(repaired.sample_entry().format, "avc3");
        assert_eq!(unit_types(&repaired), types);
    }
}

#[test]
fn frames_get_their_parameter_sets_back() {
    let large = SpsSettings::new(1920, 1080).encode();
    let small = SpsSettings::new(640, 360).encode();
    let pps = pps(0, 9);
    let frames = [
        keyframe(0, &[&large, &pps, SLICE]),
        small_frame(40, None),
        keyframe(80, &[&large, &pps, SLICE]),
        keyframe(120, &[&small, &pps, SLICE]),
        small_frame(160, None),
        keyframe(200, &[&large, &pps, SLICE]),
    ];
    for bytes in [mux(header(), &frames, None), mux_live(header(), &frames, 240)] {
        let mut read = Recording::parse(Cursor::new(bytes)).expect("parse").into_frames();
        for expected in &frames {
            let frame = read.next_frame().expect("read frame").expect("a frame");
            assert_eq!(
                (frame.timestamp_ns, frame.is_keyframe),
                (expected.time_ms * MS, expected.is_keyframe)
            );
            assert_eq!(frame.data, expected.encode());
        }
        assert!(read.next_frame().expect("end").is_none());
    }
}

#[test]
fn a_picture_parameter_set_can_come_with_any_frame() {
    let sps = SpsSettings::new(640, 360).encode();
    let (first, second) = (pps(0, 9), pps(1, 5));
    let slice = [0x41, 0x81, 7].as_slice();
    let file = File::read(mux(
        header(),
        &[
            keyframe(0, &[&sps, &first, SLICE]),
            TestFrame::new(40, false, &[&second, slice]),
            TestFrame::new(80, false, &[&second, slice]),
            keyframe(120, &[&sps, &first, SLICE]),
        ],
        None,
    ));
    assert_eq!(file.sample_entry().format, "avc3");
    assert_eq!(
        unit_types(&file),
        [vec![7, 8, 5], vec![8, 1], vec![1], vec![7, 8, 8, 5]]
    );
}

#[test]
fn sets_that_are_not_used_anymore_do_not_accumulate() {
    // Some encoders never use the same ID twice in a row.
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header()).expect("create muxer");
    for number in 0..100u32 {
        let settings = SpsSettings {
            id: number % 32,
            ..SpsSettings::new(640, 360)
        };
        let frame = keyframe(0, &[&settings.encode(), &pps(0, 9), SLICE]).encode();
        let time_ns = u64::from(number) * 40 * MS;
        muxer
            .write_frame(Frame::video(time_ns, true, &frame))
            .expect("write frame");
    }
    let file = File::read(muxer.finalize().expect("finalize").into_inner());
    assert!(unit_types(&file).iter().all(|types| *types == [7, 8, 5]));
}
