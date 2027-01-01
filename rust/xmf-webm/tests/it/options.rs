//! Tests of what is off by default: cues at the start, and all the tracks and settings in a repair.

use std::io::Cursor;

use xmf_webm::{
    CodecId, Dimensions, Frame, MuxError, Muxer, Recording, RemuxError, RemuxOptions, SegmentHeader, Track,
};

use crate::ebml::{
    element, float, uint, File, AUDIO, CLUSTER, CODEC_DELAY, CODEC_ID, CODEC_PRIVATE, CUES, CUE_CLUSTER_POSITION,
    CUE_POINT, CUE_TIME, CUE_TRACK, CUE_TRACK_POSITIONS, DATE_UTC, DEFAULT_DURATION, DISPLAY_HEIGHT, DISPLAY_UNIT,
    DISPLAY_WIDTH, FLAG_DEFAULT, FLAG_FORCED, INFO, LANGUAGE, LANGUAGE_BCP47, NAME, OUTPUT_SAMPLING_FREQUENCY,
    PIXEL_CROP_BOTTOM, PIXEL_CROP_RIGHT, SAMPLING_FREQUENCY, SEEK, SEEK_HEAD, SEEK_ID, SEEK_POSITION, STEREO_MODE,
    TIMECODE_SCALE, TITLE, TRACKS, TRACK_ENTRY, TRACK_TYPE, TRACK_UID, VIDEO, VOID,
};
use crate::files::{
    self, audio_track, audio_video_recording, block, cluster, comparable_recordings, track, video_recording,
    video_track, DELTA, KEYFRAME,
};

const CUE_POSITIONS: [u32; 4] = [CUES, CUE_POINT, CUE_TRACK_POSITIONS, CUE_CLUSTER_POSITION];

fn cues_first() -> RemuxOptions {
    let mut options = RemuxOptions::default();
    options.cues_first = true;
    options
}

fn keep_all() -> RemuxOptions {
    let mut options = RemuxOptions::default();
    options.keep_all = true;
    options
}

fn remux_with(input: &[u8], options: RemuxOptions) -> Result<File, RemuxError> {
    let output = Recording::parse_with(Cursor::new(input), options)?.remux(Cursor::new(Vec::new()))?;
    Ok(File::read(output.into_inner()))
}

/// Writes a keyframe every 100 ms, with some room for the cues.
fn mux(count: u64, room: Option<usize>) -> File {
    let mut header = SegmentHeader::new("tests");
    header.cues_room = room;
    let mut video = Track::video(CodecId::Vp8, Dimensions::new(2, 2));
    // Random ones do not all have the same size.
    video.uid = Some(1);
    let track = header.add_track(video).expect("add track");
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).expect("create muxer");
    for index in 0..count {
        let frame = Frame {
            track,
            timestamp_ns: index * 100_000_000,
            is_keyframe: true,
            discard_padding_ns: None,
            data: b"frame",
        };
        muxer.write_frame(frame).expect("write frame");
    }
    File::read(muxer.finalize().expect("finalize").into_inner())
}

fn are_cues_first(file: &File) -> bool {
    let offset = |id| file.all(&[id])[0].offset;
    offset(CUES) < offset(CLUSTER)
}

/// Checks that the seek head leads to the elements, and the cues to clusters.
fn check_positions(file: &File) {
    let origin = file.segment().payload.start;
    let ids = file.uints(&[SEEK_HEAD, SEEK, SEEK_ID]);
    let positions = file.uints(&[SEEK_HEAD, SEEK, SEEK_POSITION]);
    assert!(ids.contains(&CUES.into()) && ids.contains(&CLUSTER.into()));
    for (id, position) in ids.into_iter().zip(positions) {
        let id = u32::try_from(id).expect("ID");
        assert_eq!((file.all(&[id])[0].offset - origin) as u64, position, "{id:#x}");
    }
    let clusters = file.cluster_positions();
    assert!(file
        .uints(&CUE_POSITIONS)
        .iter()
        .all(|position| clusters.contains(position)));
}

#[test]
fn cues_go_in_their_room() {
    let expected = mux(10, None);
    assert!(!are_cues_first(&expected));
    let cues_len = expected.bytes.len() - expected.all(&[CUES])[0].offset;

    for room in cues_len - 3..cues_len + 200 {
        let file = mux(10, Some(room));
        assert!(are_cues_first(&file));
        check_positions(&file);
        assert_eq!(file.frames(), expected.frames());
        let times = file.uints(&[CUES, CUE_POINT, CUE_TIME]);
        // The positions are larger after the room, by at most one byte each.
        if room >= cues_len + 10 {
            assert_eq!(times, expected.uints(&[CUES, CUE_POINT, CUE_TIME]));
        } else if room < cues_len {
            assert_eq!(times, [0, 200, 400, 600, 800]);
        }
        assert_eq!(file.bytes.len(), expected.bytes.len() - cues_len + room);
    }
}

#[test]
fn the_cues_are_reduced_to_fit() {
    let count = |room| mux(1000, Some(room)).uints(&[CUES, CUE_POINT, CUE_TIME]);
    assert_eq!(count(30_000).len(), 1000);
    assert_eq!(count(1000).len(), 63);
    assert_eq!(count(1000)[..3], [0, 1600, 3200]);
    assert_eq!(count(24), [0]);
}

#[test]
fn a_room_that_is_too_small_is_not_used() {
    for room in [0, 1, 2, 15] {
        let file = mux(3, Some(room));
        assert!(!are_cues_first(&file), "{room}");
        check_positions(&file);
        assert_eq!(file.uints(&CUE_POSITIONS).len(), 3);
    }

    let mut header = SegmentHeader::new("tests");
    header.cues_room = Some(usize::MAX);
    header
        .add_track(Track::video(CodecId::Vp8, Dimensions::new(2, 2)))
        .expect("add track");
    let error = Muxer::new_seekable(Cursor::new(Vec::new()), header.clone()).expect_err("too much room");
    assert!(matches!(error, MuxError::InvalidHeader(_)));
}

#[test]
fn live_files_have_no_room() {
    let mut header = SegmentHeader::new("tests");
    header.cues_room = Some(1000);
    let video = Track::video(CodecId::Vp8, Dimensions::new(2, 2));
    let track = header.add_track(video).expect("add track");
    let mut output = Vec::new();
    let mut muxer = Muxer::new_live(&mut output, header).expect("create muxer");
    muxer
        .write_frame(Frame {
            track,
            timestamp_ns: 0,
            is_keyframe: true,
            discard_padding_ns: None,
            data: b"frame",
        })
        .expect("write frame");
    muxer.finalize().expect("finalize");
    assert!(File::read(output).all(&[VOID]).is_empty());
}

/// Writes 80 seconds of videos, with a picture each 100 ms and keyframes until 3 s. Each video has them `shift` pictures after the one before.
/// Returns the times of the cues.
fn cue_times_of_videos(count: u64, shift: u64, has_only_keyframe_cues: bool) -> Vec<u64> {
    let mut header = SegmentHeader::new("tests");
    header.has_only_keyframe_cues = has_only_keyframe_cues;
    let mut add_video = |_| {
        let video = Track::video(CodecId::Vp8, Dimensions::new(2, 2));
        header.add_track(video).expect("add track")
    };
    let tracks: Vec<_> = (0..count).map(&mut add_video).collect();
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).expect("create muxer");
    for index in 0..800 {
        for (number, track) in (0..).zip(&tracks) {
            let first = number * shift;
            let frame = Frame {
                track: *track,
                timestamp_ns: index * 100_000_000,
                is_keyframe: index == 0 || (index >= first && index <= 30 + first && (index - first) % 10 == 0),
                discard_padding_ns: None,
                data: b"frame",
            };
            muxer.write_frame(frame).expect("write frame");
        }
    }
    let file = File::read(muxer.finalize().expect("finalize").into_inner());
    file.uints(&[CUES, CUE_POINT, CUE_TIME])
}

/// The keyframe of a video starts a cluster, where the other videos do not start with one.
#[test]
fn cues_of_several_videos_lead_to_keyframes() {
    let keyframes = [0, 1000, 2000, 3000];
    // At the same time, or each at its own.
    for (count, shift) in [(2, 0), (3, 0), (2, 5), (3, 3)] {
        let times = cue_times_of_videos(count, shift, false);
        assert_eq!(times[..4], keyframes, "{count} {shift}");
        // The clusters that start after 30 seconds are there too, as with a single video.
        assert_eq!(times.len(), 6, "{count} {shift} {times:?}");
        assert!(times[4] >= 33_000 && times[5] >= 63_000, "{times:?}");
        assert_eq!(cue_times_of_videos(count, shift, true), keyframes);
    }
    assert_eq!(cue_times_of_videos(1, 0, false), [0, 1000, 2000, 3000, 33_000, 63_000]);
    assert_eq!(cue_times_of_videos(1, 0, true), keyframes);
}

/// The room is still empty when a recording is cut short, and a repair uses it for nothing.
#[test]
fn an_interrupted_file_with_room_is_repaired() {
    let mut file = mux(10, Some(1000));
    let expected = file.frames();
    let (offset, len) = (file.all(&[CUES])[0].offset, 1000);
    let room = element(VOID, &vec![0; len - 9]);
    assert_eq!(room.len(), len);
    file.bytes[offset..offset + len].copy_from_slice(&room);
    file.bytes.truncate(file.bytes.len() - 1);

    for (options, is_first) in [(RemuxOptions::default(), false), (cues_first(), true)] {
        let repaired = remux_with(&file.bytes, options).expect("remux");
        assert_eq!(repaired.frames(), expected[..9]);
        assert_eq!(are_cues_first(&repaired), is_first);
        check_positions(&repaired);
        assert!(repaired.bytes.len() < file.bytes.len());
    }
}

/// Apart from their positions, the cues and the rest are the same as with the cues at the end.
#[test]
fn remuxed_files_can_start_with_their_cues() {
    let mut recordings = comparable_recordings();
    let many = (0..3000).map(|index| cluster(index * 100, &[block(1, 0, KEYFRAME, b"key")]));
    recordings.push((
        "many",
        files::Recording::new(&[video_track(1, &[])], many.collect()).encode(),
    ));

    for (name, input) in recordings {
        let (Ok(expected), Ok(file)) = (
            remux_with(&input, RemuxOptions::default()),
            remux_with(&input, cues_first()),
        ) else {
            assert!(remux_with(&input, RemuxOptions::default()).is_err(), "{name}");
            assert!(remux_with(&input, cues_first()).is_err(), "{name}");
            continue;
        };
        assert!(are_cues_first(&file), "{name}");
        check_positions(&file);
        assert_eq!(file.frames(), expected.frames(), "{name}");
        for path in [
            [CUES, CUE_POINT, CUE_TIME].as_slice(),
            &[CUES, CUE_POINT, CUE_TRACK_POSITIONS, CUE_TRACK],
        ] {
            assert_eq!(file.uints(path), expected.uints(path), "{name}");
        }
        // Not much room is lost.
        let cues = file.all(&[CUES, CUE_POINT]).len();
        assert!(
            file.bytes.len() <= expected.bytes.len() + 40 + 9 * cues,
            "{name}: {} bytes instead of {}",
            file.bytes.len(),
            expected.bytes.len()
        );
    }
}

fn detailed_recording() -> files::Recording {
    let video_settings = [
        uint(DISPLAY_WIDTH, 16),
        uint(DISPLAY_HEIGHT, 9),
        uint(DISPLAY_UNIT, 3),
        uint(STEREO_MODE, 1),
        uint(PIXEL_CROP_BOTTOM, 8),
        uint(PIXEL_CROP_RIGHT, 2),
    ]
    .concat();
    let video = element(VIDEO, &[uint(0xB0, 640), uint(0xBA, 488), video_settings].concat());
    let video = [
        uint(TRACK_UID, u64::MAX - 1),
        element(LANGUAGE, b"fre"),
        element(LANGUAGE_BCP47, b"fr-CA"),
        uint(FLAG_DEFAULT, 0),
        uint(FLAG_FORCED, 1),
        uint(DEFAULT_DURATION, 33_333_333),
        uint(CODEC_DELAY, 5),
        video,
    ];
    let audio = [
        float(SAMPLING_FREQUENCY, 22_050.5),
        float(OUTPUT_SAMPLING_FREQUENCY, 44_100.0),
    ];
    let mut recording = files::Recording::new(
        &[
            track(1, 1, b"V_VP8", &video.concat()),
            track(3, 2, b"A_VORBIS", &element(AUDIO, &audio.concat())),
            video_track(5, &[]),
            audio_track(9),
            track(20, 17, b"S_TEXT/UTF8", &[]),
        ],
        vec![
            cluster(
                0,
                &[
                    block(1, 0, KEYFRAME, b"screen 0"),
                    block(3, 0, KEYFRAME, b"voice 0"),
                    block(5, 1, KEYFRAME, b"camera 1"),
                    block(9, 1, KEYFRAME, b"sound 1"),
                    block(20, 1, KEYFRAME, b"text"),
                    block(1, 30, DELTA, b"screen 30"),
                    block(5, 40, KEYFRAME, b"camera 40"),
                ],
            ),
            cluster(
                100,
                &[
                    block(1, 0, KEYFRAME, b"screen 100"),
                    block(3, 0, KEYFRAME, b"voice 100"),
                ],
            ),
        ],
    );
    recording.info = element(
        INFO,
        &[
            uint(TIMECODE_SCALE, 1_000_000),
            element(TITLE, "\u{e9}t\u{e9}".as_bytes()),
            element(DATE_UTC, &(-5i64).to_be_bytes()),
        ]
        .concat(),
    );
    recording
}

#[test]
fn all_settings_can_be_kept() {
    let track = |ids: &[u32]| [&[TRACKS, TRACK_ENTRY], ids].concat();
    let file = remux_with(&detailed_recording().encode(), keep_all()).expect("remux");

    assert_eq!(file.payloads(&[INFO, TITLE]), ["\u{e9}t\u{e9}".as_bytes()]);
    assert_eq!(file.payloads(&[INFO, DATE_UTC]), [(-5i64).to_be_bytes()]);
    assert_eq!(file.uints(&track(&[TRACK_TYPE])), [1, 2, 1, 2]);
    assert_eq!(file.uints(&track(&[TRACK_UID]))[0], u64::MAX - 1);
    assert_eq!(file.payloads(&track(&[LANGUAGE])), [b"fre"]);
    assert_eq!(file.payloads(&track(&[LANGUAGE_BCP47])), [b"fr-CA"]);
    assert_eq!(file.uints(&track(&[FLAG_DEFAULT])), [0]);
    assert_eq!(file.uints(&track(&[FLAG_FORCED])), [1]);
    assert_eq!(file.uints(&track(&[DEFAULT_DURATION])), [33_333_333]);
    assert_eq!(file.uints(&track(&[CODEC_DELAY])), [5, 6_500_000]);
    assert_eq!(file.payloads(&track(&[CODEC_ID]))[3], b"A_OPUS");
    assert_eq!(file.payloads(&track(&[NAME])), [b"microphone"]);
    assert_eq!(file.payloads(&track(&[CODEC_PRIVATE])), [b"OpusHead"]);
    for (id, expected) in [
        (DISPLAY_WIDTH, 16),
        (DISPLAY_HEIGHT, 9),
        (DISPLAY_UNIT, 3),
        (STEREO_MODE, 1),
        (PIXEL_CROP_BOTTOM, 8),
        (PIXEL_CROP_RIGHT, 2),
    ] {
        assert_eq!(file.uints(&track(&[VIDEO, id])), [expected], "{id:#x}");
    }
    assert_eq!(file.floats(&track(&[AUDIO, SAMPLING_FREQUENCY])), [22_050.5, 44_100.5]);
    assert_eq!(file.floats(&track(&[AUDIO, OUTPUT_SAMPLING_FREQUENCY])), [44_100.0]);
}

#[test]
fn all_tracks_can_be_kept() {
    let file = remux_with(&detailed_recording().encode(), keep_all()).expect("remux");
    let mut frames: Vec<_> = file
        .frames()
        .into_iter()
        .map(|frame| {
            (
                frame.timecode,
                frame.track,
                String::from_utf8(frame.data).expect("text"),
            )
        })
        .collect();
    frames.sort();
    let expected = [
        (0, 1, "screen 0"),
        (0, 2, "voice 0"),
        (1, 3, "camera 1"),
        (1, 4, "sound 1"),
        (30, 1, "screen 30"),
        (40, 3, "camera 40"),
        (100, 1, "screen 100"),
        (100, 2, "voice 100"),
    ];
    assert_eq!(
        frames,
        expected.map(|(time, track, text)| (time, track, text.to_owned()))
    );

    // The clusters of the second video have no cues, since the first one cannot start there.
    assert_eq!(file.uints(&[CUES, CUE_POINT, CUE_TIME]), [0, 100]);
    let tracks = file.uints(&[CUES, CUE_POINT, CUE_TRACK_POSITIONS, CUE_TRACK]);
    assert_eq!(tracks, [1, 1]);

    let file = remux_with(&audio_video_recording().encode(), keep_all()).expect("remux");
    assert_eq!(file.uints(&[CUES, CUE_POINT, CUE_TIME]), [5, 85]);
}

#[test]
fn settings_are_only_kept_on_request() {
    let file = remux_with(&detailed_recording().encode(), RemuxOptions::default()).expect("remux");
    let track = |ids: &[u32]| [&[TRACKS, TRACK_ENTRY], ids].concat();
    for path in [
        vec![INFO, TITLE],
        vec![INFO, DATE_UTC],
        track(&[LANGUAGE]),
        track(&[DEFAULT_DURATION]),
        track(&[FLAG_FORCED]),
        track(&[VIDEO, DISPLAY_WIDTH]),
        track(&[AUDIO, OUTPUT_SAMPLING_FREQUENCY]),
    ] {
        assert!(file.all(&path).is_empty(), "{path:#x?}");
    }
    assert_eq!(file.floats(&track(&[AUDIO, SAMPLING_FREQUENCY])), [22_050.0, 44_100.0]);
}

#[test]
fn invalid_settings_are_ignored() {
    let settings = [
        uint(DISPLAY_WIDTH, 0),
        uint(DISPLAY_HEIGHT, 100),
        uint(DISPLAY_UNIT, 77),
        uint(STEREO_MODE, u64::MAX),
        element(PIXEL_CROP_RIGHT, &[]),
        uint(PIXEL_CROP_BOTTOM, 1 << 40),
    ];
    let mut recording = video_recording();
    recording.tracks = element(TRACKS, &video_track(1, &settings.concat()));
    let file = remux_with(&recording.encode(), keep_all()).expect("remux");
    let video = |id| file.uints(&[TRACKS, TRACK_ENTRY, VIDEO, id]);
    assert_eq!((video(DISPLAY_WIDTH), video(DISPLAY_HEIGHT)), (vec![640], vec![100]));
    for id in [DISPLAY_UNIT, STEREO_MODE, PIXEL_CROP_RIGHT, PIXEL_CROP_BOTTOM] {
        assert!(video(id).is_empty(), "{id:#x}");
    }
}

/// An AV1 packet with only a delimiter has nothing to store.
#[test]
fn frames_with_nothing_to_store_are_skipped() {
    let video = element(VIDEO, &[uint(0xB0, 64), uint(0xBA, 48)].concat());
    let settings = [element(CODEC_PRIVATE, &[0x81, 0, 0x0C, 0]), video].concat();
    let recording = files::Recording::new(
        &[track(1, 1, b"V_AV1", &settings)],
        vec![cluster(
            0,
            &[
                block(1, 0, DELTA, &[0x12, 0, 0x32, 1, 0x30]),
                block(1, 10, DELTA, &[0x12, 0]),
                block(1, 20, DELTA, &[0x12, 0, 0x32, 1, 0x31]),
            ],
        )],
    );
    for options in [RemuxOptions::default(), cues_first(), keep_all()] {
        let file = remux_with(&recording.encode(), options).expect("remux");
        let frames: Vec<_> = file
            .frames()
            .into_iter()
            .map(|frame| (frame.timecode, frame.data))
            .collect();
        assert_eq!(frames, [(0, vec![0x32, 1, 0x30]), (20, vec![0x32, 1, 0x31])]);
    }
}
