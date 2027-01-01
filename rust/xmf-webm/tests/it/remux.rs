//! Tests of the remuxer on valid and truncated recordings.

use std::fs;
use std::io::{self, Cursor};
use std::path::Path;

use xmf_webm::{
    convert_to_webm, cut, join, remux_file, shorten, split_file, CodecId, Dimensions, Encryption, Frame, MuxError,
    Muxer, ParseError, Reader, Recording, RemuxError, RemuxOptions, SegmentHeader, SplitLimits, Track,
    UnsupportedTracks,
};

use crate::ebml::{
    element, float, uint, File, ReadFrame, AUDIO, CHANNELS, CLUSTER, CODEC_DELAY, CODEC_ID, CODEC_PRIVATE, COLOUR,
    CUES, CUE_POINT, CUE_TIME, CUE_TRACK, CUE_TRACK_POSITIONS, DISPLAY_WIDTH, DURATION, INFO, NAME, PROJECTION,
    PROJECTION_POSE_YAW, PROJECTION_PRIVATE, PROJECTION_TYPE, SAMPLING_FREQUENCY, SEEK_PRE_ROLL, SIMPLE_TAG, TAG, TAGS,
    TAG_NAME, TAG_STRING, TIMECODE_SCALE, TRACKS, TRACK_ENTRY, TRACK_TYPE, TRACK_UID, VIDEO, VOID, WRITING_APP,
};
use crate::files::{
    audio_video_recording, block, cluster, comparable_recordings, track, video_recording, video_track, TempDir, DELTA,
    KEYFRAME,
};

pub(crate) fn remux(input: &[u8]) -> Result<File, RemuxError> {
    let recording = Recording::parse(Cursor::new(input))?;
    let output = recording.remux(Cursor::new(Vec::new()))?;
    Ok(File::read(output.into_inner()))
}

/// Remuxes with the track UIDs of `reference`, since they are random.
pub(crate) fn remux_with_uids_of(input: &[u8], reference: &File) -> Vec<u8> {
    let mut recording = Recording::parse(Cursor::new(input)).expect("parse");
    let uids = reference.uints(&[TRACKS, TRACK_ENTRY, TRACK_UID]);
    assert_eq!(recording.header().tracks.len(), uids.len());
    for (track, uid) in recording.header_mut().tracks.iter_mut().zip(uids) {
        track.uid = Some(uid);
    }
    recording.remux(Cursor::new(Vec::new())).expect("remux").into_inner()
}

fn remux_named(name: &str) -> Result<File, RemuxError> {
    let (_, input) = comparable_recordings()
        .into_iter()
        .find(|(other, _)| *other == name)
        .expect("recording");
    remux(&input)
}

fn data(file: &File) -> Vec<String> {
    file.frames()
        .into_iter()
        .map(|frame| String::from_utf8_lossy(&frame.data).into_owned())
        .collect()
}

/// File of a recorder that was killed, with a picture each 20 ms and a keyframe each 200 ms. It has the duration that a muxer writes until
/// it knows the real one.
pub(crate) fn interrupted_recording(count: u64) -> Vec<u8> {
    let mut header = SegmentHeader::new("test");
    let track = Track::video(CodecId::Vp8, Dimensions::new(64, 48));
    let track = header.add_track(track).expect("track");
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).expect("muxer");
    for index in 0..count {
        let data = index.to_string().into_bytes();
        let frame = Frame {
            track,
            timestamp_ns: index * 20_000_000,
            is_keyframe: index % 10 == 0,
            discard_padding_ns: None,
            data: &data,
        };
        muxer.write_frame(frame).expect("frame");
    }
    muxer.get_mut().get_ref().clone()
}

#[test]
fn copies_of_interrupted_recordings_have_their_real_duration() {
    let input = interrupted_recording(20);
    let placeholder = [1.0];
    let duration = |file: Vec<u8>| File::read(file).floats(&[INFO, DURATION]);
    assert_eq!(duration(input.clone()), placeholder);

    for (keep_all, cues_first, is_encrypted) in [
        (false, false, false),
        (false, true, false),
        (true, false, false),
        (true, true, true),
    ] {
        let mut options = RemuxOptions::default();
        options.keep_all = keep_all;
        options.cues_first = cues_first;
        let mut recording = Recording::parse_with(Cursor::new(&input), options).expect("parse");
        if is_encrypted {
            recording.encrypt(Encryption::new(b"id"), crate::encryption::TestCipher(1), 0);
        }
        let output = recording.remux(Cursor::new(Vec::new())).expect("remux");
        assert_eq!(duration(output.into_inner()), [380.0], "{keep_all} {cues_first}");
    }

    let open = || Reader::new(Cursor::new(input.clone())).expect("read");
    let output = || Cursor::new(Vec::new());
    let (file, part) = cut(&mut open(), 0, None, output()).expect("cut");
    assert_eq!((duration(file.into_inner()), part.end_ns), (vec![380.0], 380_000_000));
    let (file, part) = cut(&mut open(), 210_000_000, None, output()).expect("cut");
    assert_eq!((duration(file.into_inner()), part.start_ns), (vec![180.0], 200_000_000));
    // The last picture of each recording lasts as long as the others.
    let (file, starts) = join(&mut [open(), open()], output()).expect("join");
    assert_eq!((duration(file.into_inner()), starts[1]), (vec![800.0], 400_000_000));
    let (file, _) = shorten(&mut open(), output(), 1_000_000_000, |_, _| true).expect("shorten");
    assert_eq!(duration(file.into_inner()), [380.0]);
    let limits = SplitLimits {
        max_duration_ns: Some(200_000_000),
        max_size: None,
    };
    let directory = TempDir::new("interrupted_parts");
    let path = directory.join("input.webm");
    fs::write(&path, &input).expect("write");
    let parts = split_file(&path, limits, |index| directory.join(&format!("{index}.webm"))).expect("split");
    assert_eq!(parts.len(), 2);
    let part = |index| duration(fs::read(directory.join(&format!("{index}.webm"))).expect("part"));
    assert_eq!([part(1), part(2)], [[200.0], [180.0]]);

    // A recording that has ended keeps its duration, even if it is the same.
    let mut finished = video_recording();
    finished.info = element(INFO, &[uint(TIMECODE_SCALE, 1_000_000), float(DURATION, 1.0)].concat());
    assert_eq!(duration(remux(&finished.encode()).expect("remux").bytes), placeholder);
}

#[test]
fn frames_are_copied_from_live_and_seekable_recordings() {
    for recording in [video_recording(), audio_video_recording()] {
        let seekable = recording.encode();
        let live = recording.live().encode();
        let expected: Vec<ReadFrame> = File::read(seekable.clone()).frames();
        for input in [seekable, live] {
            let file = remux(&input).expect("remux");
            assert_eq!(file.frames(), expected);
            assert!(!file.segment().has_unknown_size);
            assert!(file.all(&[CLUSTER]).iter().all(|cluster| !cluster.has_unknown_size));
            assert_eq!(file.payloads(&[INFO, WRITING_APP]), [b"Devolutions Cadeau"]);
        }
    }
}

#[test]
fn a_remuxed_file_does_not_change_when_remuxed_again() {
    for (name, input) in comparable_recordings() {
        let Ok(file) = remux(&input) else {
            continue;
        };
        let mut recording = Recording::parse(Cursor::new(&file.bytes)).expect("parse");
        for (track, uid) in recording
            .header_mut()
            .tracks
            .iter_mut()
            .zip(file.uints(&[TRACKS, TRACK_ENTRY, TRACK_UID]))
        {
            track.uid = Some(uid);
        }
        let again = recording
            .remux(Cursor::new(Vec::new()))
            .expect("remux again")
            .into_inner();
        if name == "tag without content" {
            // The empty tag is written, then ignored.
            assert!(File::read(again).all(&[TAGS]).is_empty());
        } else {
            assert!(again == file.bytes, "{name}");
        }
    }
}

#[test]
fn cues_index_the_audio_track_when_there_is_one() {
    let file = remux(&audio_video_recording().encode()).expect("remux");
    assert_eq!(file.uints(&[TRACKS, TRACK_ENTRY, TRACK_TYPE]), [2, 1]);
    let tracks = file.uints(&[CUES, CUE_POINT, CUE_TRACK_POSITIONS, CUE_TRACK]);
    assert!(!tracks.is_empty() && tracks.iter().all(|track| *track == 1));

    let file = remux(&video_recording().encode()).expect("remux");
    assert_eq!(file.uints(&[CUES, CUE_POINT, CUE_TIME]), [0, 100]);
}

/// Without options, all the pictures go in the last video, as with libxmf. The files in `tests/data` are its copies.
#[test]
fn copies_of_two_videos_are_those_of_libxmf() {
    let copies: [(&str, &[u8]); 2] = [
        ("two videos", include_bytes!("../data/two-videos-webm.mkv")),
        (
            "two videos and audio",
            include_bytes!("../data/two-videos-and-audio-webm.mkv"),
        ),
    ];
    for (name, expected) in copies {
        let expected = File::read(expected.to_vec());
        let (_, input) = comparable_recordings()
            .into_iter()
            .find(|(other, _)| *other == name)
            .expect("recording");
        let actual = File::read(remux_with_uids_of(&input, &expected));
        assert_eq!(actual.root, expected.root, "{name}: structure");
        assert!(actual.bytes == expected.bytes, "{name}: bytes");
        // The clusters that start after 30 seconds have no keyframe, and are in the cues.
        let times = actual.uints(&[CUES, CUE_POINT, CUE_TIME]);
        assert_eq!(
            times.iter().filter(|time| **time > 30_000).count(),
            2,
            "{name}: {times:?}"
        );
    }
}

#[test]
fn the_duration_is_copied_or_computed() {
    let duration = |name| remux_named(name).expect("remux").floats(&[INFO, DURATION]);
    assert_eq!(duration("video"), [167.0]);
    assert_eq!(duration("duration"), [1_234.567_9]);
}

#[test]
fn audio_settings_are_copied() {
    let file = remux(&audio_video_recording().encode()).expect("remux");
    let track = |ids: &[u32]| [&[TRACKS, TRACK_ENTRY], ids].concat();
    assert_eq!(file.payloads(&track(&[CODEC_ID]))[0], b"A_OPUS");
    assert_eq!(file.payloads(&track(&[NAME])), [b"microphone"]);
    assert_eq!(file.payloads(&track(&[CODEC_PRIVATE])), [b"OpusHead"]);
    assert_eq!(file.uints(&track(&[CODEC_DELAY])), [6_500_000]);
    assert_eq!(file.uints(&track(&[SEEK_PRE_ROLL])), [80_000_000]);
    assert_eq!(file.floats(&track(&[AUDIO, SAMPLING_FREQUENCY])), [44_100.0]);
    assert_eq!(file.uints(&track(&[AUDIO, CHANNELS])), [2]);
}

#[test]
fn projection_and_colour_are_copied() {
    let video = |ids: &[u32]| [&[TRACKS, TRACK_ENTRY, VIDEO], ids].concat();
    let file = remux_named("projection").expect("remux");
    assert_eq!(file.uints(&video(&[PROJECTION, PROJECTION_TYPE])), [1]);
    assert_eq!(
        file.payloads(&video(&[PROJECTION, PROJECTION_PRIVATE])),
        [[0, 0, 0, 0, 1, 2, 3, 4]]
    );
    assert_eq!(file.floats(&video(&[PROJECTION, PROJECTION_POSE_YAW])), [12.5]);

    let (_, input) = comparable_recordings()
        .into_iter()
        .find(|(name, _)| *name == "colour")
        .expect("recording");
    let mut recording = Recording::parse(Cursor::new(input)).expect("parse");
    let settings = recording.header_mut().tracks[0].video_settings_mut().expect("video");
    assert_eq!(settings.colour, Some(xmf_webm::Colour::full_range_bt709()));

    // Not copied by libxmf either.
    let file = remux_named("display size and stereo mode").expect("remux");
    assert!(file.all(&video(&[DISPLAY_WIDTH])).is_empty());
}

#[test]
fn tags_are_copied() {
    let file = remux_named("tags").expect("remux");
    assert_eq!(file.all(&[TAGS, TAG]).len(), 2);
    assert_eq!(
        file.payloads(&[TAGS, TAG, SIMPLE_TAG, TAG_NAME]),
        [b"TITLE".as_slice(), b"ARTIST", b"COMMENT"]
    );
    assert_eq!(
        file.payloads(&[TAGS, TAG, SIMPLE_TAG, TAG_STRING]),
        [b"session".as_slice(), b"someone", "\u{e9}t\u{e9}".as_bytes()]
    );
}

#[test]
fn laced_frames_are_separated() {
    for (name, expected) in [
        ("Xiph lacing", ["a", "bb", "ccc"].as_slice()),
        ("fixed lacing", &["aa", "bb", "cc"]),
        ("EBML lacing", &["aa", "bbb", "ccc"]),
        ("EBML lacing of one frame", &["aa"]),
    ] {
        let file = remux_named(name).expect(name);
        let frames = data(&file);
        assert_eq!(frames[1..frames.len() - 1], *expected, "{name}");
    }
}

#[test]
fn a_damaged_cluster_does_not_affect_the_next_one() {
    let file = remux_named("damaged cluster").expect("remux");
    assert_eq!(data(&file), ["first", "second", "third", "fourth", "fifth", "sixth"]);
}

#[test]
fn only_the_end_of_a_truncated_live_recording_is_lost() {
    let input = video_recording().live().encode();
    let complete = File::read(input.clone());
    let frames = complete.frames();
    let frame_ends: Vec<usize> = complete
        .all(&[CLUSTER])
        .iter()
        .flat_map(|cluster| cluster.children.iter().skip(1))
        .map(|block| block.payload.end)
        .collect();

    for len in 0..=input.len() {
        let expected = frame_ends.iter().filter(|end| **end <= len).count();
        match remux(&input[..len]) {
            Ok(file) => assert_eq!(file.frames(), frames[..expected], "{len} bytes"),
            Err(RemuxError::Parse(_) | RemuxError::Mux(MuxError::NoFrames)) => assert_eq!(expected, 0, "{len} bytes"),
            Err(error) => panic!("{len} bytes: {error:?}"),
        }
    }
}

#[test]
fn whole_clusters_are_kept_from_a_truncated_seekable_recording() {
    let input = video_recording().encode();
    let complete = File::read(input.clone());
    let frames = complete.frames();
    let clusters = complete.all(&[CLUSTER]);

    for len in 0..=input.len() {
        let expected = 3 * clusters.iter().filter(|cluster| cluster.payload.end <= len).count();
        match remux(&input[..len]) {
            Ok(file) => assert_eq!(file.frames(), frames[..expected], "{len} bytes"),
            Err(RemuxError::Parse(_) | RemuxError::Mux(MuxError::NoFrames)) => assert_eq!(expected, 0, "{len} bytes"),
            Err(error) => panic!("{len} bytes: {error:?}"),
        }
    }
}

#[test]
fn truncated_headers_are_reported_as_such() {
    let input = video_recording().encode();
    let error = Recording::parse(Cursor::new(&input[..100])).expect_err("truncated headers");
    assert!(matches!(error, ParseError::Truncated { .. }), "{error:?}");
}

#[test]
fn invalid_recordings_are_rejected() {
    fn is_parse_error(input: &[u8]) -> bool {
        matches!(remux(input), Err(RemuxError::Parse(_)))
    }

    assert!(!is_parse_error(&video_recording().encode()));
    assert!(is_parse_error(b""));
    assert!(is_parse_error(&[0; 4096]));

    let mut recording = video_recording();
    recording.tracks.clear();
    assert!(is_parse_error(&recording.encode()), "no tracks");

    let mut recording = video_recording();
    recording.info.clear();
    assert!(is_parse_error(&recording.encode()), "no segment information");

    let mut recording = video_recording();
    recording.tracks = element(TRACKS, &[video_track(1, &[]), video_track(1, &[])].concat());
    assert!(is_parse_error(&recording.encode()), "duplicate track number");

    let mut recording = video_recording();
    recording.clusters[0] = block(1, 0, KEYFRAME, b"a");
    assert!(is_parse_error(&recording.encode()), "cluster without timecode");

    let mut recording = video_recording();
    recording.clusters[0] = cluster(0, &[block(1, 0, KEYFRAME, b"")]);
    assert!(is_parse_error(&recording.encode()), "empty first block");

    for tag in [element(TAG_NAME, b"TITLE"), element(TAG_STRING, b"session")] {
        let recording = video_recording().with_tags(&[element(TAG, &element(SIMPLE_TAG, &tag))]);
        assert!(is_parse_error(&recording.encode()), "incomplete tag");
    }

    for name in ["unknown track", "colour with an unknown element"] {
        assert!(matches!(remux_named(name), Err(RemuxError::Parse(_))), "{name}");
    }
    for name in [
        "no cluster",
        "timestamps that go backward",
        "colour with unsupported primaries",
    ] {
        assert!(matches!(remux_named(name), Err(RemuxError::Mux(_))), "{name}");
    }
}

#[test]
fn some_garbage_is_accepted_before_the_file() {
    let input = video_recording().encode();
    assert!(remux(&[&[0; 1000], input.as_slice()].concat()).is_ok());
    assert!(remux(&[&[0; 1024], input.as_slice()].concat()).is_err());
}

#[test]
fn metadata_is_limited() {
    // Each tag costs more in memory than in the file.
    let tag = element(TAG, &element(VOID, &[]));
    let recording = video_recording().with_tags(&[tag.repeat(1_100_000)]);
    assert!(matches!(
        remux(&recording.encode()),
        Err(RemuxError::Parse(ParseError::Invalid {
            reason: "the file has too much metadata",
            ..
        }))
    ));
}

#[test]
fn the_header_can_be_changed() {
    let mut recording = Recording::parse(Cursor::new(video_recording().encode())).expect("parse");
    recording.header_mut().writing_app = b"tests".to_vec();
    let output = recording.remux(Cursor::new(Vec::new())).expect("remux");
    let file = File::read(output.into_inner());
    assert_eq!(file.payloads(&[INFO, WRITING_APP]), [b"tests"]);
}

#[test]
fn files_are_remuxed() {
    let directory = TempDir::new("files_are_remuxed");
    let (input, output) = (directory.join("input.webm"), directory.join("output.webm"));

    assert!(matches!(remux_file(&input, &output), Err(RemuxError::Open(_))));
    assert!(!output.exists());

    fs::write(&input, b"invalid").expect("write input");
    fs::write(&output, b"previous").expect("write output");
    assert!(matches!(remux_file(&input, &output), Err(RemuxError::Parse(_))));
    assert_eq!(fs::read(&output).expect("read output"), b"previous");

    fs::write(&input, video_recording().live().encode()).expect("write input");
    remux_file(&input, &output).expect("remux");
    let file = File::read(fs::read(&output).expect("read output"));
    assert_eq!(file.frames().len(), 6);
}

#[test]
fn timestamps_out_of_range_are_rejected() {
    // libwebm wraps the timestamp around instead, and writes a file that cannot be played.
    let mut recording = video_recording();
    recording.clusters = vec![cluster(50, &[block(1, -51, KEYFRAME, b"a")])];
    assert!(matches!(
        remux(&recording.encode()),
        Err(RemuxError::Mux(MuxError::TimestampOutOfRange))
    ));

    recording.info = element(INFO, &uint(TIMECODE_SCALE, 1 << 40));
    recording.clusters = vec![cluster(1 << 40, &[block(1, 0, DELTA, b"a")])];
    assert!(matches!(
        remux(&recording.encode()),
        Err(RemuxError::Mux(MuxError::TimestampOutOfRange))
    ));

    recording.info = element(INFO, &[uint(TIMECODE_SCALE, 1 << 40), float(DURATION, 1e30)].concat());
    assert!(matches!(remux(&recording.encode()), Err(RemuxError::Parse(_))));
}

#[test]
fn the_input_is_never_overwritten() {
    let directory = TempDir::new("the_input_is_never_overwritten");
    let input = directory.join("input.webm");
    // Larger than any buffer, so that the frames are read while the output is written.
    let mut recording = video_recording();
    recording.clusters = (0..50)
        .map(|index| cluster(index * 100, &[block(1, 0, KEYFRAME, &[1; 8000])]))
        .collect();
    let content = recording.encode();
    fs::write(&input, &content).expect("write input");

    let hard_link = directory.join("hard-link.webm");
    fs::hard_link(&input, &hard_link).expect("create hard link");
    let mut outputs = vec![input.clone(), directory.join("./input.webm"), hard_link];
    if cfg!(windows) {
        outputs.push(directory.join("INPUT.WEBM"));
    }
    let symbolic_link = directory.join("symbolic-link.webm");
    if symlink_file(&input, &symbolic_link).is_ok() {
        outputs.push(symbolic_link);
    }

    for output in outputs {
        let result = remux_file(&input, &output);
        assert!(fs::read(&input).expect("read input") == content, "{output:?}");
        assert!(matches!(result, Err(RemuxError::Open(_))), "{output:?}: {result:?}");
    }
}

/// Fails on Windows when the user has no right to create symbolic links.
fn symlink_file(original: &Path, link: &Path) -> io::Result<()> {
    #[cfg(unix)]
    return std::os::unix::fs::symlink(original, link);
    #[cfg(windows)]
    return std::os::windows::fs::symlink_file(original, link);
}

#[test]
fn a_new_timecode_scale_does_not_move_the_frames() {
    let mut recording = Recording::parse(Cursor::new(video_recording().encode())).expect("parse");
    recording.header_mut().timecode_scale_ns = 500_000;
    let output = recording.remux(Cursor::new(Vec::new())).expect("remux");
    let file = File::read(output.into_inner());
    let timecodes: Vec<u64> = file.frames().iter().map(|frame| frame.timecode).collect();
    assert_eq!(timecodes, [0, 66, 134, 200, 266, 334]);
    assert_eq!(file.floats(&[INFO, DURATION]), [334.0]);

    let (_, input) = comparable_recordings()
        .into_iter()
        .find(|(name, _)| *name == "duration")
        .expect("recording");
    let mut recording = Recording::parse(Cursor::new(input)).expect("parse");
    recording.header_mut().timecode_scale_ns = 500_000;
    let output = recording.remux(Cursor::new(Vec::new())).expect("remux");
    let file = File::read(output.into_inner());
    assert_eq!(file.floats(&[INFO, DURATION]), [2_469.135_7]);
}

#[test]
fn sampling_frequencies_that_become_zero_are_errors() {
    let file = |frequency: f64| {
        let settings = [element(SAMPLING_FREQUENCY, &frequency.to_be_bytes()), uint(CHANNELS, 2)];
        let track = track(1, 2, b"A_OPUS", &element(AUDIO, &settings.concat()));
        let clusters = vec![cluster(0, &[block(1, 0, KEYFRAME, b"sound")])];
        crate::files::Recording::new(&[track], clusters).encode()
    };
    for frequency in [1e-300, 0.5, 0.0, -1.0, f64::NAN, 1e10] {
        let file = file(frequency);
        let is_invalid = |error: &ParseError| matches!(error, ParseError::Invalid { .. });
        assert!(
            Recording::parse(Cursor::new(&file)).is_err_and(|error| is_invalid(&error)),
            "{frequency}"
        );
        assert!(
            Reader::new(Cursor::new(&file)).is_err_and(|error| is_invalid(&error)),
            "{frequency}"
        );
    }
    for frequency in [1.0, 1.5, 44_100.0] {
        let file = file(frequency);
        let recording = Recording::parse(Cursor::new(&file)).expect("the file is valid");
        let copy = recording.remux(Cursor::new(Vec::new())).expect("a copy");
        assert!(Reader::new(copy).is_ok(), "{frequency}");
    }
}

#[test]
fn hdr_metadata_does_not_prevent_a_copy() {
    const MASTERING_METADATA: u32 = 0x55D0;
    const LUMINANCE_MAX: u32 = 0x55D9;
    const LUMINANCE_MIN: u32 = 0x55DA;
    const WHITE_POINT_X: u32 = 0x55D7;
    const WHITE_POINT_Y: u32 = 0x55D8;

    let float = |id: u32, value: f64| element(id, &value.to_be_bytes());
    for (max, min, white, expected, written) in [
        (1000.0, 0.005, 0.3127, Some((1000.0, 0.005)), vec![1000.0]),
        // FFmpeg writes this. libwebm refuses files with more than 9999.99.
        (10_000.0, 0.0, 0.3127, Some((10_000.0, 0.0)), vec![9999.989]),
        (10_000.0, 1000.0, 0.3127, Some((10_000.0, 1000.0)), vec![9999.989]),
        (10_000.5, 0.005, 0.3127, None, vec![]),
        (1000.0, 1001.0, 0.3127, None, vec![]),
        (-1.0, 0.0, 0.3127, None, vec![]),
        (f64::NAN, 0.0, 0.3127, None, vec![]),
        (f64::INFINITY, 0.0, 0.3127, None, vec![]),
        (1000.0, 1e-300, 1.5, None, vec![]),
        (1000.0, 0.005, -0.1, Some((1000.0, 0.005)), vec![1000.0]),
    ] {
        let name = format!("{max} {min} {white}");
        let screen = [
            float(LUMINANCE_MAX, max),
            float(LUMINANCE_MIN, min),
            float(WHITE_POINT_X, white),
            float(WHITE_POINT_Y, 0.329),
        ];
        let colour = element(COLOUR, &element(MASTERING_METADATA, &screen.concat()));
        let input = crate::files::Recording {
            tracks: element(TRACKS, &video_track(1, &colour)),
            ..video_recording()
        }
        .encode_as("matroska");

        let screen_of = |mut track: Track| {
            let colour = track.video_settings_mut().expect("video").colour.take();
            colour.and_then(|colour| colour.mastering_metadata).unwrap_or_default()
        };
        let mut recording = Recording::parse(Cursor::new(input.as_slice())).expect(&name);
        let complete = Reader::new_complete(Cursor::new(input.as_slice())).expect(&name);
        for track in [&recording.header_mut().tracks[0], &complete.header().tracks[0]] {
            let screen = screen_of(track.clone());
            assert_eq!(screen.luminance_max.zip(screen.luminance_min), expected, "{name}");
            assert_eq!(screen.white_point.is_some(), (0.0..=1.0).contains(&white), "{name}");
        }

        let path = [TRACKS, TRACK_ENTRY, VIDEO, COLOUR, MASTERING_METADATA, LUMINANCE_MAX];
        let file = remux(&input).expect(&name);
        assert_eq!(file.floats(&path), written, "{name}");
        let mut reader = Reader::new_complete(Cursor::new(input.as_slice())).expect(&name);
        let (copy, _) = convert_to_webm(&mut reader, Cursor::new(Vec::new()), UnsupportedTracks::Refuse).expect(&name);
        assert_eq!(File::read(copy.into_inner()).floats(&path), written, "{name}");
        if cfg!(not(feature = "matroska")) {
            continue;
        }
        // A Matroska file has the exact value.
        let (copy, _) = cut(&mut reader, 0, None, Cursor::new(Vec::new())).expect(&name);
        let copy = Reader::new_complete(Cursor::new(copy.into_inner())).expect(&name);
        let screen = screen_of(copy.header().tracks[0].clone());
        assert_eq!(screen.luminance_max.zip(screen.luminance_min), expected, "{name}");
    }
}
