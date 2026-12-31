//! Tests of the muxer.

use std::io::{self, Cursor, Seek, SeekFrom, Write};

use xmf_webm::{
    CodecId, Colour, Dimensions, Frame, MuxError, Muxer, Packet, Projection, Reader, SegmentHeader, StereoMode, Tag,
    TextCue, TextKind, Track, TrackNumber,
};

use crate::ebml::{
    File, ReadFrame, AUDIO, BLOCK_GROUP, CHANNELS, CLUSTER, CODEC_DELAY, CODEC_ID, CODEC_PRIVATE, COLOUR, CUES,
    CUE_BLOCK_NUMBER, CUE_CLUSTER_POSITION, CUE_POINT, CUE_TIME, CUE_TRACK, CUE_TRACK_POSITIONS, DATE_UTC,
    DISCARD_PADDING, DISPLAY_HEIGHT, DISPLAY_WIDTH, DOC_TYPE, DURATION, INFO, MATRIX_COEFFICIENTS, MUXING_APP, NAME,
    PIXEL_HEIGHT, PIXEL_WIDTH, PRIMARIES, PROJECTION, PROJECTION_POSE_YAW, PROJECTION_PRIVATE, PROJECTION_TYPE, RANGE,
    REFERENCE_BLOCK, SAMPLING_FREQUENCY, SEEK, SEEK_HEAD, SEEK_ID, SEEK_POSITION, SEEK_PRE_ROLL, SIMPLE_TAG,
    STEREO_MODE, TAG, TAGS, TAG_NAME, TAG_STRING, TIMECODE, TIMECODE_SCALE, TRACKS, TRACK_ENTRY, TRACK_NUMBER,
    TRACK_TYPE, TRACK_UID, TRANSFER_CHARACTERISTICS, VIDEO, VOID, WRITING_APP,
};

const MS: u64 = 1_000_000;
const CUE_POSITIONS: [u32; 3] = [CUES, CUE_POINT, CUE_TRACK_POSITIONS];

/// Output that can only be written forward, like a socket.
#[derive(Debug, Default)]
struct Pipe(Vec<u8>);

impl Write for Pipe {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn video_track() -> Track {
    Track::video(CodecId::Vp8, Dimensions::new(1920, 1080))
}

fn video_header() -> (SegmentHeader, TrackNumber) {
    let mut header = SegmentHeader::new("tests");
    let video = header.add_track(video_track()).expect("add track");
    (header, video)
}

fn audio_video_header() -> (SegmentHeader, TrackNumber, TrackNumber) {
    let (mut header, video) = video_header();
    let audio = header
        .add_track(Track::audio(CodecId::Opus, 48_000.0, 2))
        .expect("add track");
    (header, video, audio)
}

fn frame(track: TrackNumber, timestamp_ms: u64, is_keyframe: bool, data: &[u8]) -> Frame<'_> {
    Frame {
        track,
        timestamp_ns: timestamp_ms * MS,
        is_keyframe,
        discard_padding_ns: None,
        data,
    }
}

fn mux(header: SegmentHeader, frames: &[Frame<'_>]) -> File {
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).expect("create muxer");
    for frame in frames {
        muxer.write_frame(*frame).expect("write frame");
    }
    File::read(muxer.finalize().expect("finalize").into_inner())
}

fn mux_live(header: SegmentHeader, frames: &[Frame<'_>]) -> File {
    let mut muxer = Muxer::new_live(Pipe::default(), header).expect("create muxer");
    for frame in frames {
        muxer.write_frame(*frame).expect("write frame");
    }
    File::read(muxer.finalize().expect("finalize").0)
}

/// Timecodes of the frames of each cluster.
fn timecodes(file: &File) -> Vec<Vec<u64>> {
    file.clusters()
        .into_iter()
        .map(|frames| frames.into_iter().map(|frame| frame.timecode).collect())
        .collect()
}

#[test]
fn a_seekable_file_has_sizes_a_duration_a_seek_head_and_cues() {
    let (header, video) = video_header();
    let file = mux(
        header,
        &[
            frame(video, 1, true, b"a"),
            frame(video, 34, false, b"b"),
            frame(video, 100, true, b"c"),
            frame(video, 133, false, b"d"),
        ],
    );

    let segment = file.segment();
    assert!(!segment.has_unknown_size);
    assert_eq!(segment.payload.end, file.bytes.len());
    assert_eq!(file.floats(&[INFO, DURATION]), [133.0]);

    let clusters = file.all(&[CLUSTER]);
    assert!(clusters.iter().all(|cluster| !cluster.has_unknown_size));
    assert_eq!(file.uints(&[CLUSTER, TIMECODE]), [1, 100]);
    assert_eq!(timecodes(&file), [[1, 34], [100, 133]]);

    assert_eq!(file.uints(&[CUES, CUE_POINT, CUE_TIME]), [1, 100]);
    let positions = [CUE_POSITIONS.as_slice(), &[CUE_CLUSTER_POSITION]].concat();
    assert_eq!(file.uints(&positions), file.cluster_positions());

    let origin = segment.payload.start as u64;
    let targets: Vec<(u64, u64)> = [INFO, TRACKS, CLUSTER, CUES]
        .into_iter()
        .map(|id| (u64::from(id), file.all(&[id])[0].offset as u64 - origin))
        .collect();
    let entries: Vec<(u64, u64)> = file
        .uints(&[SEEK_HEAD, SEEK, SEEK_ID])
        .into_iter()
        .zip(file.uints(&[SEEK_HEAD, SEEK, SEEK_POSITION]))
        .collect();
    assert_eq!(entries, targets);
}

#[test]
fn a_live_stream_is_only_written_forward() {
    let (header, video) = video_header();
    let file = mux_live(
        header,
        &[
            frame(video, 0, true, b"a"),
            frame(video, 33, false, b"b"),
            frame(video, 100, true, b"c"),
        ],
    );

    assert!(file.segment().has_unknown_size);
    assert!(file.all(&[CLUSTER]).iter().all(|cluster| cluster.has_unknown_size));
    assert_eq!(timecodes(&file), [vec![0, 33], vec![100]]);
    assert!(file.all(&[INFO, DURATION]).is_empty());
    assert!(file.all(&[SEEK_HEAD]).is_empty());
    assert!(file.all(&[VOID]).is_empty());
    assert_eq!(file.uints(&[CUES, CUE_POINT, CUE_TIME]), [0, 100]);
}

#[test]
fn a_live_stream_is_written_frame_by_frame() {
    let (header, video) = video_header();
    let mut muxer = Muxer::new_live(Pipe::default(), header).expect("create muxer");
    assert!(muxer.get_mut().0.is_empty());

    for data in [b"first".as_slice(), b"second"] {
        muxer.write_frame(frame(video, 0, true, data)).expect("write frame");
        assert!(muxer.get_mut().0.ends_with(data));
    }
}

#[test]
fn the_header_describes_the_segment_and_its_tracks() {
    let (mut header, _, _) = audio_video_header();
    header.timecode_scale_ns = 500_000;
    header.date_utc_ns = Some(-5);
    header.tracks[0].uid = Some(7);
    header.tracks[0].name = Some(b"screen".to_vec());
    header.tracks[1].codec_private = Some(b"private".to_vec());
    header.tracks[1].codec_delay_ns = 6_500_000;
    header.tracks[1].seek_pre_roll_ns = 80_000_000;
    let settings = header.tracks[0].video_settings_mut().expect("video settings");
    settings.display_size = Some(Dimensions::new(3840, 1080));
    settings.stereo_mode = StereoMode::SideBySideLeftFirst;
    settings.colour = Some(Colour::full_range_bt709());
    settings.projection = Some(Projection {
        kind: 1,
        private_data: vec![1, 2, 3],
        pose_yaw: 90.0,
        ..Projection::default()
    });
    header.tags = vec![Tag::new("TITLE", "session")];

    let video = header.add_track(video_track()).expect("add track");
    let file = mux(header, &[frame(video, 0, true, b"a")]);

    assert_eq!(file.payload(&file.root[0].children[4]), b"webm");
    assert_eq!(file.root[0].children[4].id, DOC_TYPE);
    assert_eq!(file.uints(&[INFO, TIMECODE_SCALE]), [500_000]);
    assert_eq!(file.payloads(&[INFO, MUXING_APP]), [b"xmf"]);
    assert_eq!(file.payloads(&[INFO, WRITING_APP]), [b"tests"]);
    assert_eq!(file.payloads(&[INFO, DATE_UTC]), [(-5i64).to_be_bytes()]);

    let track = |ids: &[u32]| [&[TRACKS, TRACK_ENTRY], ids].concat();
    assert_eq!(file.uints(&track(&[TRACK_NUMBER])), [1, 2, 3]);
    assert_eq!(file.uints(&track(&[TRACK_TYPE])), [1, 2, 1]);
    assert_eq!(file.uints(&track(&[TRACK_UID]))[0], 7);
    assert_eq!(
        file.payloads(&track(&[CODEC_ID])),
        [b"V_VP8".as_slice(), b"A_OPUS", b"V_VP8"]
    );
    assert_eq!(file.payloads(&track(&[NAME])), [b"screen"]);
    assert_eq!(file.payloads(&track(&[CODEC_PRIVATE])), [b"private"]);
    assert_eq!(file.uints(&track(&[CODEC_DELAY])), [6_500_000]);
    assert_eq!(file.uints(&track(&[SEEK_PRE_ROLL])), [80_000_000]);
    assert_eq!(file.uints(&track(&[VIDEO, PIXEL_WIDTH])), [1920, 1920]);
    assert_eq!(file.uints(&track(&[VIDEO, PIXEL_HEIGHT])), [1080, 1080]);
    assert_eq!(file.uints(&track(&[VIDEO, DISPLAY_WIDTH])), [3840]);
    assert_eq!(file.uints(&track(&[VIDEO, DISPLAY_HEIGHT])), [1080]);
    assert_eq!(file.uints(&track(&[VIDEO, STEREO_MODE])), [1]);
    assert_eq!(file.uints(&track(&[VIDEO, COLOUR, MATRIX_COEFFICIENTS])), [1]);
    assert_eq!(file.uints(&track(&[VIDEO, COLOUR, RANGE])), [2]);
    assert_eq!(file.uints(&track(&[VIDEO, COLOUR, TRANSFER_CHARACTERISTICS])), [13]);
    assert_eq!(file.uints(&track(&[VIDEO, COLOUR, PRIMARIES])), [1]);
    assert_eq!(file.uints(&track(&[VIDEO, PROJECTION, PROJECTION_TYPE])), [1]);
    assert_eq!(
        file.payloads(&track(&[VIDEO, PROJECTION, PROJECTION_PRIVATE])),
        [[1, 2, 3]]
    );
    assert_eq!(file.floats(&track(&[VIDEO, PROJECTION, PROJECTION_POSE_YAW])), [90.0]);
    assert_eq!(file.floats(&track(&[AUDIO, SAMPLING_FREQUENCY])), [48_000.0]);
    assert_eq!(file.uints(&track(&[AUDIO, CHANNELS])), [2]);
    assert_eq!(file.payloads(&[TAGS, TAG, SIMPLE_TAG, TAG_NAME]), [b"TITLE"]);
    assert_eq!(file.payloads(&[TAGS, TAG, SIMPLE_TAG, TAG_STRING]), [b"session"]);
}

#[test]
fn a_codec_that_webm_does_not_allow_makes_a_matroska_file() {
    let mut header = SegmentHeader::new("tests");
    let track = Track::video(CodecId::Other(b"V_MPEG4/ISO/AVC".to_vec()), Dimensions::new(16, 16));
    let video = header.add_track(track).expect("add track");
    let file = mux(header, &[frame(video, 0, true, b"a")]);
    assert_eq!(file.payload(&file.root[0].children[4]), b"matroska");
}

#[test]
fn timestamps_are_rounded_down_to_the_timecode_scale() {
    let (header, video) = video_header();
    let at = |timestamp_ns, is_keyframe| Frame {
        track: video,
        timestamp_ns,
        is_keyframe,
        discard_padding_ns: None,
        data: b"a",
    };
    let file = mux(
        header,
        &[at(1_999_999, true), at(33_333_333, false), at(66_999_999, false)],
    );
    assert_eq!(timecodes(&file), [[1, 33, 66]]);
    // The duration keeps the fraction.
    assert_eq!(file.floats(&[INFO, DURATION]), [66.999_999]);
}

#[test]
fn a_new_cluster_starts_at_keyframes_and_after_30_seconds() {
    let (header, video) = video_header();
    let file = mux(
        header,
        &[
            frame(video, 0, true, b"a"),
            frame(video, 29_999, false, b"b"),
            frame(video, 30_000, false, b"c"),
            // Further than what a block can express.
            frame(video, 63_000, false, b"d"),
            frame(video, 63_000, true, b"e"),
        ],
    );
    assert_eq!(
        timecodes(&file),
        [vec![0, 29_999], vec![30_000], vec![63_000], vec![63_000]]
    );
    assert_eq!(file.uints(&[CUES, CUE_POINT, CUE_TIME]), [0, 30_000, 63_000, 63_000]);
}

#[test]
fn audio_waits_for_the_next_video_frame() {
    let (header, video, audio) = audio_video_header();
    let file = mux(
        header,
        &[
            frame(audio, 0, true, b"a"),
            frame(video, 5, true, b"v"),
            frame(audio, 20, true, b"b"),
            frame(audio, 40, true, b"c"),
            frame(video, 45, true, b"w"),
            frame(audio, 60, true, b"d"),
        ],
    );
    // The end of a frame is the start of the next one, thus the frame at 40 ms overlaps the keyframe at 45 ms.
    assert_eq!(timecodes(&file), [vec![0, 5, 20], vec![40, 45, 60]]);
    assert_eq!(file.uints(&[CLUSTER, TIMECODE]), [0, 40]);

    // The cues point to the video frame.
    assert_eq!(file.uints(&[CUES, CUE_POINT, CUE_TIME]), [5, 45]);
    let cue = |id| file.uints(&[CUE_POSITIONS.as_slice(), &[id]].concat());
    assert_eq!(cue(CUE_TRACK), [1, 1]);
    assert_eq!(cue(CUE_BLOCK_NUMBER), [2, 2]);
    assert_eq!(cue(CUE_CLUSTER_POSITION), file.cluster_positions());
}

#[test]
fn frames_with_padding_use_block_groups() {
    let mut header = SegmentHeader::new("tests");
    let audio = header
        .add_track(Track::audio(CodecId::Opus, 48_000.0, 2))
        .expect("add track");
    let padded = |timestamp_ms, is_keyframe, padding| Frame {
        discard_padding_ns: Some(padding),
        ..frame(audio, timestamp_ms, is_keyframe, b"a")
    };
    let file = mux(
        header,
        &[padded(0, true, 0), padded(20, true, 300), padded(40, false, -2)],
    );

    assert_eq!(timecodes(&file), [[0, 20, 40]]);
    assert_eq!(file.all(&[CLUSTER, BLOCK_GROUP]).len(), 2);
    assert_eq!(
        file.payloads(&[CLUSTER, BLOCK_GROUP, DISCARD_PADDING]),
        [[0x01, 0x2C].as_slice(), &[0xFE]]
    );
    assert_eq!(file.uints(&[CLUSTER, BLOCK_GROUP, REFERENCE_BLOCK]), [20]);
}

#[test]
fn invalid_frames_are_rejected_without_consequences() {
    let (mut other_header, _, _) = audio_video_header();
    let unknown_track = other_header.add_track(video_track()).expect("add track");
    let (header, video) = video_header();

    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).expect("create muxer");
    muxer.write_frame(frame(video, 10, true, b"a")).expect("write frame");
    assert!(matches!(
        muxer.write_frame(frame(video, 9, false, b"b")),
        Err(MuxError::NonMonotonicTimestamp {
            previous_ns: 10_000_000,
            timestamp_ns: 9_000_000
        })
    ));
    assert!(matches!(
        muxer.write_frame(frame(video, 11, false, b"")),
        Err(MuxError::InvalidFrame(_))
    ));
    assert!(matches!(
        muxer.write_frame(frame(unknown_track, 11, false, b"b")),
        Err(MuxError::UnknownTrack(number)) if number == unknown_track
    ));
    muxer.write_frame(frame(video, 10, false, b"c")).expect("write frame");

    let file = File::read(muxer.finalize().expect("finalize").into_inner());
    let expected = |is_keyframe, data: &[u8]| ReadFrame {
        track: 1,
        timecode: 10,
        is_keyframe,
        data: data.to_vec(),
    };
    assert_eq!(file.frames(), [expected(true, b"a"), expected(false, b"c")]);
}

#[test]
fn times_that_no_reader_accepts_are_rejected() {
    const MAX: u64 = i64::MAX as u64;

    // Without this scale, the times would be rounded.
    let header = || {
        let mut header = SegmentHeader::new("test");
        header.timecode_scale_ns = 1;
        let mut track = Track::video(CodecId::Vp8, Dimensions::new(64, 48));
        track.codec_delay_ns = MAX;
        track.seek_pre_roll_ns = MAX;
        track.default_duration_ns = Some(MAX);
        let video = header.add_track(track).expect("video");
        let text = header.add_track(Track::text(TextKind::Subtitles)).expect("text");
        (header, video, text)
    };
    for change in [
        |track: &mut Track| track.codec_delay_ns += 1,
        |track: &mut Track| track.seek_pre_roll_ns += 1,
        |track: &mut Track| track.default_duration_ns = Some(MAX + 1),
    ] {
        let (mut header, ..) = header();
        change(&mut header.tracks[0]);
        let result = Muxer::new_live(Pipe::default(), header);
        assert!(matches!(result, Err(MuxError::InvalidHeader(_))));
    }

    let (header, video, text) = header();
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).expect("header");
    let frame = |timestamp_ns| Frame {
        track: video,
        timestamp_ns,
        is_keyframe: true,
        discard_padding_ns: None,
        data: b"frame",
    };
    let cue = TextCue::new("text");
    let is_refused = |result| matches!(result, Err(MuxError::InvalidFrame("the time is too large")));
    assert!(is_refused(muxer.write_frame(frame(MAX + 1))));
    assert!(is_refused(muxer.write_frame(frame(u64::MAX))));
    assert!(is_refused(muxer.write_text(text, MAX - 5, Some(6), &cue)));
    assert!(is_refused(muxer.write_text(text, MAX, Some(u64::MAX), &cue)));
    let mut packet = Packet::new(frame(MAX - 5));
    packet.duration_ns = Some(6);
    assert!(is_refused(muxer.write_packet(packet)));

    // The muxer can still be used, up to the largest time.
    muxer.write_text(text, MAX - 5, Some(5), &cue).expect("text");
    muxer.write_frame(frame(MAX)).expect("frame");
    muxer.set_end(u64::MAX);
    let file = muxer.finalize().expect("finalize");
    let mut reader = Reader::new(file).expect("read");
    assert!(reader.duration_ns().is_some_and(|duration| duration >= MAX));
    let mut times = Vec::new();
    while let Some(packet) = reader.next_frame().expect("frame") {
        times.push(packet.frame.timestamp_ns);
    }
    assert_eq!(times, [MAX - 5, MAX]);
}

#[test]
fn invalid_headers_are_rejected() {
    let rejects = |change: fn(&mut SegmentHeader)| {
        let (mut header, _) = video_header();
        change(&mut header);
        let result = Muxer::new_live(Pipe::default(), header);
        matches!(result, Err(MuxError::InvalidHeader(_) | MuxError::UnknownTrack(_)))
    };
    assert!(!rejects(|_| {}));
    assert!(rejects(|header| header.tracks.clear()));
    assert!(rejects(|header| header.timecode_scale_ns = 0));
    assert!(rejects(|header| header.timecode_scale_ns = u64::MAX));
    assert!(rejects(|header| header.tracks[0].codec_id = CodecId::Av1));
    assert!(rejects(|header| {
        header.cues_track = Some(header.clone().add_track(video_track()).expect("add track"));
    }));
    assert!(rejects(|header| {
        let settings = header.tracks[0].video_settings_mut().expect("video settings");
        settings.colour = Some(Colour {
            range: Some(4),
            ..Colour::default()
        });
    }));
}

#[test]
fn nothing_is_written_without_frames() {
    let (header, _) = video_header();
    let mut output = Cursor::new(Vec::new());
    let muxer = Muxer::new_seekable(&mut output, header).expect("create muxer");
    assert!(matches!(muxer.finalize(), Err(MuxError::NoFrames)));
    assert!(output.into_inner().is_empty());
}

#[test]
fn a_file_can_start_anywhere_in_the_output() {
    let (mut header, video) = video_header();
    header.tracks[0].uid = Some(1);
    let frames = [frame(video, 0, true, b"a"), frame(video, 100, true, b"b")];
    let expected = mux(header.clone(), &frames).bytes;

    let mut output = Cursor::new(b"prefix".to_vec());
    output.seek(SeekFrom::End(0)).expect("seek");
    let mut muxer = Muxer::new_seekable(output, header).expect("create muxer");
    for frame in frames {
        muxer.write_frame(frame).expect("write frame");
    }
    let output = muxer.finalize().expect("finalize");
    assert_eq!(output.position(), output.get_ref().len() as u64);
    assert_eq!(output.into_inner(), [b"prefix".as_slice(), &expected].concat());
}

#[test]
fn a_single_frame_at_zero_has_the_placeholder_duration() {
    let (header, video) = video_header();
    let file = mux(header, &[frame(video, 0, true, b"a")]);
    assert_eq!(file.floats(&[INFO, DURATION]), [1.0]);
}

#[test]
fn output_errors_are_returned() {
    let (header, video) = video_header();
    let mut buffer = [0; 400];
    let mut muxer = Muxer::new_seekable(Cursor::new(buffer.as_mut_slice()), header).expect("create muxer");
    muxer.write_frame(frame(video, 0, true, b"a")).expect("write frame");
    assert!(matches!(
        muxer.write_frame(frame(video, 0, true, &[0; 400])),
        Err(MuxError::Io(_))
    ));
}

/// Output that fails once, at a given call.
#[derive(Debug)]
struct FailingOutput {
    output: Cursor<Vec<u8>>,
    calls_left: usize,
    calls: usize,
}

impl FailingOutput {
    /// Fails at the call number `failing_call`, starting at 0.
    fn new(failing_call: usize) -> Self {
        Self {
            output: Cursor::new(Vec::new()),
            calls_left: failing_call,
            calls: 0,
        }
    }

    fn call(&mut self) -> io::Result<()> {
        self.calls += 1;
        let fails = self.calls_left == 0;
        self.calls_left = self.calls_left.wrapping_sub(1);
        if fails {
            Err(io::Error::other("expected failure"))
        } else {
            Ok(())
        }
    }
}

impl Write for FailingOutput {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.call()?;
        self.output.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.call()
    }
}

impl Seek for FailingOutput {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.call()?;
        self.output.seek(position)
    }
}

/// Writes frames until the end whatever happens, and checks that nothing succeeds after an error.
fn write_despite_errors(muxer: Result<Muxer<FailingOutput>, MuxError>, frames: &[Frame<'_>]) -> Option<usize> {
    let mut muxer = muxer.ok()?;
    let mut has_failed = false;
    for frame in frames {
        let result = muxer.write_frame(*frame);
        if has_failed {
            assert!(matches!(result, Err(MuxError::AlreadyFailed)), "{result:?}");
        }
        has_failed |= result.is_err();
    }
    match muxer.finalize() {
        Ok(output) => {
            assert!(!has_failed, "finalized after an error");
            Some(output.calls)
        }
        Err(error) => {
            assert_eq!(has_failed, matches!(error, MuxError::AlreadyFailed), "{error:?}");
            None
        }
    }
}

#[test]
fn nothing_succeeds_after_an_output_error() {
    let (header, video, audio) = audio_video_header();
    let frames = [
        frame(video, 0, true, b"a"),
        frame(audio, 10, true, b"b"),
        frame(video, 20, false, b"c"),
        frame(audio, 30, true, b"d"),
        frame(video, 40, true, b"e"),
        frame(video, 60, false, b"f"),
    ];
    let seekable = |call| write_despite_errors(Muxer::new_seekable(FailingOutput::new(call), header.clone()), &frames);
    let live = |call| write_despite_errors(Muxer::new_live(FailingOutput::new(call), header.clone()), &frames);

    let calls = seekable(usize::MAX).expect("no failure");
    assert!((0..calls).all(|call| seekable(call).is_none()));
    let calls = live(usize::MAX).expect("no failure");
    assert!((0..calls).all(|call| live(call).is_none()));
}

#[test]
fn held_audio_does_not_prevent_a_long_gap() {
    let (header, video, audio) = audio_video_header();
    let file = mux(
        header.clone(),
        &[
            frame(video, 0, true, b"v"),
            frame(audio, 10, true, b"a"),
            frame(video, 40_000, true, b"w"),
            frame(video, 40_033, false, b"x"),
            frame(audio, 40_040, true, b"b"),
            // Audio that is itself out of reach is not held.
            frame(audio, 80_000, true, b"c"),
        ],
    );
    assert_eq!(
        timecodes(&file),
        [vec![0, 10], vec![40_000, 40_033, 40_040], vec![80_000]]
    );
    assert_eq!(file.uints(&[CUES, CUE_POINT, CUE_TIME]), [0, 40_000]);

    // There may be no cluster yet for the audio.
    let file = mux(
        header,
        &[
            frame(audio, 0, true, b"a"),
            frame(audio, 1_000, true, b"b"),
            frame(audio, 50_000, true, b"c"),
            frame(video, 100_000, true, b"v"),
        ],
    );
    assert_eq!(timecodes(&file), [vec![0, 1_000], vec![50_000], vec![100_000]]);
}

/// Tracks can be late compared with each other: a frame is then refused, or it is in the file.
#[test]
fn late_tracks_never_break_the_output() {
    let mut random = 1u64;
    let mut next = |limit: u64| {
        random = random.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        (random >> 33) % limit
    };
    for round in 0..600 {
        let mut header = SegmentHeader::new("test");
        header.has_sorted_blocks = round % 2 == 0;
        let has_sorted_blocks = header.has_sorted_blocks;
        let video = header
            .add_track(Track::video(CodecId::Vp8, Dimensions::new(2, 2)))
            .expect("there is room for the track");
        let sound = [(); 2].map(|()| {
            header
                .add_track(Track::audio(CodecId::Vorbis, 48_000.0, 2))
                .expect("there is room for the track")
        });
        let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).expect("the header is valid");
        // The largest steps are longer than a cluster.
        let max_step = [100, 5_000, 50_000][round % 3];
        let mut times = [0; 3];
        let mut expected = Vec::new();
        for _ in 0..200 {
            let index = usize::try_from(next(3)).expect("the index is small");
            times[index] += next(max_step);
            let track = [video, sound[0], sound[1]][index];
            let result = muxer.write_frame(Frame {
                track,
                timestamp_ns: times[index] * 1_000_000,
                is_keyframe: index != 0 || next(4) == 0,
                discard_padding_ns: None,
                data: b"frame",
            });
            match result {
                Ok(()) => expected.push((track.get(), times[index])),
                Err(MuxError::NonMonotonicTimestamp { .. }) => {}
                Err(error) => panic!("round {round}: {error}"),
            }
        }
        if !expected.iter().any(|(track, _)| *track == video.get()) {
            continue;
        }
        let file = muxer.finalize().expect("the output cannot fail").into_inner();
        let mut reader = Reader::new(Cursor::new(file)).expect("the file is valid");
        let mut found = Vec::new();
        while let Some(packet) = reader.next_frame().expect("the file is valid") {
            found.push((packet.frame.track.get(), packet.frame.timestamp_ns / 1_000_000));
        }
        if has_sorted_blocks {
            assert!(found.windows(2).all(|pair| pair[0].1 <= pair[1].1), "round {round}");
        }
        for track in 1..=3 {
            let of_track = |frames: &[(u8, u64)]| -> Vec<u64> {
                let frames = frames.iter().filter(|(number, _)| *number == track);
                frames.map(|(_, time)| *time).collect()
            };
            assert_eq!(of_track(&found), of_track(&expected), "round {round}, track {track}");
        }
    }
}
