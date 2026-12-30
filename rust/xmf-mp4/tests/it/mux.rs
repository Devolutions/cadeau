//! Tests of the muxer.

use std::io::{Cursor, Seek, SeekFrom, Write};

use xmf_mp4::{Dimensions, Frame, MuxError, Muxer};

use crate::boxes::{File, ReadSample, SampleEntry};
use crate::outputs::{Failing, Pipe};
use crate::streams::{
    check_samples, header, mux, mux_live, pps, real_frames, small_frame, small_frames, write_all, SpsSettings,
    TestFrame, MS, UNITS,
};

#[test]
fn a_finished_file_is_plain() {
    let frames = real_frames(3);
    let end_ms = frames.last().expect("a frame").time_ms + 40;
    let file = File::read(mux(header(), &frames, Some(end_ms)));

    assert_eq!(file.kinds(), ["ftyp", "mdat", "moov"]);
    let data = file.one("mdat");
    assert_eq!(data.payload.start - data.offset, 16, "64-bit size");
    assert!(file.all("moov/mvex").is_empty());
    assert_eq!(file.timescale_and_duration(), (90_000, end_ms * UNITS));

    let samples = file.indexed_samples();
    check_samples(&file, &samples, &frames, end_ms);
    assert!(samples
        .iter()
        .all(|sample| data.payload.contains(&sample.offset) && sample.offset + sample.len <= data.payload.end));
}

#[test]
fn a_live_stream_is_only_made_of_fragments() {
    let frames = real_frames(3);
    let end_ms = frames.last().expect("a frame").time_ms + 40;
    let file = File::read(mux_live(header(), &frames, end_ms));

    let kinds = file.kinds();
    assert_eq!(kinds[..2], ["ftyp", "moov"]);
    assert!(kinds[2..].chunks(2).all(|pair| pair == ["moof", "mdat"]));
    assert_eq!(file.all("moov/mvex/trex").len(), 1);
    assert_eq!(file.timescale_and_duration(), (90_000, 0));
    assert!(file.indexed_samples().is_empty());

    let fragments = file.fragments();
    check_samples(&file, &fragments.concat(), &frames, end_ms);
    // A key frame always starts a fragment.
    assert!(fragments
        .iter()
        .all(|samples| samples[1..].iter().all(|sample| !sample.is_keyframe)));
    let keyframe_count = fragments.iter().filter(|samples| samples[0].is_keyframe).count();
    assert_eq!(keyframe_count, 3);
}

#[test]
fn an_unfinished_file_is_like_a_live_stream() {
    let frames = small_frames(100, 30);
    let mut output = Cursor::new(Vec::new());
    let mut muxer = Muxer::new_seekable(&mut output, header()).expect("create muxer");
    write_all(&mut muxer, &frames);
    drop(muxer);

    let file = File::read(output.into_inner());
    assert_eq!(file.kinds()[..4], ["ftyp", "free", "moov", "moof"]);
    let samples = file.fragments().concat();
    let next = &frames[samples.len()];
    check_samples(&file, &samples, &frames[..samples.len()], next.time_ms);
    // Less than a second is lost.
    assert!(frames.last().expect("a frame").time_ms - next.time_ms < 1000);
}

#[test]
fn fragments_are_limited_in_duration_and_size() {
    let count_frames = |header| -> Vec<usize> {
        let file = File::read(mux_live(header, &small_frames(100, 1000), 4000));
        file.fragments().iter().map(Vec::len).collect()
    };
    assert_eq!(count_frames(header()), [25, 25, 25, 25], "one second");

    let mut short = header();
    short.max_fragment_duration_ns = 100 * MS;
    assert_eq!(count_frames(short), [vec![3; 33], vec![1]].concat());

    let mut small = header();
    // Each frame has 8 bytes. The first one also has the parameter sets, which need the place of three frames.
    small.max_fragment_bytes = 80;
    assert_eq!(count_frames(small), [&[7][..], &[10; 9], &[3]].concat());

    let mut smallest = header();
    smallest.max_fragment_bytes = 0;
    assert_eq!(count_frames(smallest), [1; 100]);
}

#[test]
fn fragments_are_written_and_flushed_when_the_next_one_starts() {
    let mut muxer = Muxer::new_live(Pipe::default(), header()).expect("create muxer");
    write_all(&mut muxer, &small_frames(25, 1000));
    // Only what does not depend on the frames is written so far.
    let start_len = muxer.get_mut().bytes.len();
    assert_eq!(File::read(muxer.get_mut().bytes.clone()).kinds(), ["ftyp", "moov"]);
    assert!(muxer.get_mut().flushes.is_empty());

    write_all(&mut muxer, &[small_frame(1000, None)]);
    let output = muxer.get_mut();
    assert!(output.bytes.len() > start_len);
    assert_eq!(output.flushes, [output.bytes.len()]);
    assert_eq!(File::read(output.bytes.clone()).fragments()[0].len(), 25);
}

#[test]
fn waiting_frames_can_be_flushed() {
    let frames = [
        small_frame(0, Some((640, 360))),
        small_frame(40, None),
        // Starts after the end that was announced, then before.
        small_frame(5000, None),
        small_frame(5990, None),
    ];
    let write = |muxer: &mut Muxer<Pipe>| {
        write_all(muxer, &frames[..2]);
        muxer.flush_until(2000 * MS).expect("flush");
        let len = muxer.get_mut().bytes.len();
        muxer.flush_until(3000 * MS).expect("nothing to flush");
        assert_eq!(muxer.get_mut().bytes.len(), len);
        write_all(muxer, &frames[2..3]);
        muxer.flush_until(6000 * MS).expect("flush");
        write_all(muxer, &frames[3..]);
    };
    let times = |samples: &[ReadSample]| -> Vec<(u64, u64)> {
        samples
            .iter()
            .map(|sample| (sample.time / UNITS, sample.duration / UNITS))
            .collect()
    };

    let mut muxer = Muxer::new_live(Pipe::default(), header()).expect("create muxer");
    muxer.flush_until(0).expect("no frames yet");
    write(&mut muxer);
    let file = File::read(muxer.finalize_at(6100 * MS).expect("finalize").bytes);
    assert_eq!(
        times(&file.fragments().concat()),
        [(0, 40), (40, 1960), (5000, 1000), (6000, 100)]
    );

    // The index has no gap.
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header()).expect("create muxer");
    write_all(&mut muxer, &frames[..2]);
    muxer.flush_until(2000 * MS).expect("flush");
    write_all(&mut muxer, &frames[2..3]);
    muxer.flush_until(6000 * MS).expect("flush");
    let file = File::read(muxer.finalize_at(7000 * MS).expect("finalize").into_inner());
    assert_eq!(times(&file.indexed_samples()), [(0, 40), (40, 4960), (5000, 2000)]);
    let last = file.indexed_samples()[2].clone();
    assert_eq!(file.data(&last), frames[2].sample());

    // A last frame that was already written does not become shorter.
    for end_ms in [None, Some(100)] {
        let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header()).expect("create muxer");
        write_all(&mut muxer, &frames[..2]);
        muxer.flush_until(2000 * MS).expect("flush");
        let output = match end_ms {
            Some(end_ms) => muxer.finalize_at(end_ms * MS),
            None => muxer.finalize(),
        };
        let file = File::read(output.expect("finalize").into_inner());
        assert_eq!(times(&file.indexed_samples()), [(0, 40), (40, 1960)]);
    }
}

fn write_times(timestamps_ns: &[u64], end_ns: Option<u64>) -> Vec<(u64, u64)> {
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header()).expect("create muxer");
    for (position, timestamp_ns) in timestamps_ns.iter().enumerate() {
        let frame = small_frame(0, (position == 0).then_some((640, 360)));
        muxer
            .write_frame(Frame::video(*timestamp_ns, frame.is_keyframe, &frame.encode()))
            .expect("write frame");
    }
    let output = match end_ns {
        Some(end_ns) => muxer.finalize_at(end_ns),
        None => muxer.finalize(),
    };
    let file = File::read(output.expect("finalize").into_inner());
    let samples = file.indexed_samples();
    samples.iter().map(|sample| (sample.time, sample.duration)).collect()
}

#[test]
fn the_last_frame_has_a_duration() {
    // Same as the previous one, up to 100 ms.
    assert_eq!(write_times(&[0, 40 * MS], None), [(0, 3600), (3600, 3600)]);
    assert_eq!(write_times(&[0, 1000 * MS], None), [(0, 90_000), (90_000, 9000)]);
    assert_eq!(write_times(&[0], None), [(0, 9000)]);

    assert_eq!(write_times(&[0], Some(500 * MS)), [(0, 45_000)]);
    // An end that is too early.
    assert_eq!(write_times(&[7 * MS], Some(0)), [(0, 1)]);
    assert_eq!(write_times(&[0, 40 * MS], Some(40 * MS)), [(0, 3600), (3600, 1)]);
}

#[test]
fn rounding_errors_do_not_add_up() {
    // 60 frames per second, with timestamps rounded down to nanoseconds.
    let timestamps: Vec<u64> = (0..1000).map(|number| 123 + number * 1_000_000_000 / 60).collect();
    assert!((0..)
        .zip(write_times(&timestamps, None))
        .all(|(number, (time, _))| time == number * 1500));

    // Every tick of a 90 kHz clock.
    let timestamps: Vec<u64> = (0..1000).map(|number| number * 1_000_000_000 / 90_000).collect();
    assert!((0..)
        .zip(write_times(&timestamps, None))
        .all(|(number, (time, _))| time == number));

    // Closer than the time scale: times still increase, then they are exact again.
    assert_eq!(
        write_times(&[0, 1, 2, 3, 40 * MS], Some(80 * MS)),
        [(0, 1), (1, 1), (2, 1), (3, 3597), (3600, 3600)]
    );
}

#[test]
fn times_are_relative_to_the_first_frame() {
    let start = u64::MAX - 1000 * MS;
    assert_eq!(write_times(&[start, start + 40 * MS], None), [(0, 3600), (3600, 3600)]);
}

#[test]
fn the_sample_entry_describes_the_video() {
    let frames = real_frames(1);
    let file = File::read(mux(header(), &frames, None));
    let SampleEntry {
        format,
        fixed_part: entry,
        boxes,
    } = file.sample_entry();
    assert_eq!(format, "avc1");
    assert_eq!(entry[..8], [0, 0, 0, 0, 0, 0, 0, 1]);
    assert_eq!(entry[24..28], [0, 152, 0, 100], "size without its padding");

    let [(config_kind, config), (colour_kind, colour)] = boxes.as_slice() else {
        panic!("unexpected boxes");
    };
    assert_eq!((config_kind.as_str(), colour_kind.as_str()), ("avcC", "colr"));
    let (sps, pps) = (&frames[0].units[0], &frames[0].units[1]);
    let expected = [
        &[1, sps[1], sps[2], sps[3], 0xFF, 0xE1, 0, 11],
        sps.as_slice(),
        &[1, 0, 4],
        pps,
    ];
    assert_eq!(*config, expected.concat());
    assert_eq!(colour, b"nclx\0\x01\0\x0D\0\x01\x80");

    let mut other = header();
    other.video.colour = None;
    other.video.size = Some(Dimensions::new(320, 200));
    let SampleEntry {
        fixed_part: entry,
        boxes,
        ..
    } = File::read(mux(other, &frames, None)).sample_entry();
    assert_eq!(entry[24..28], [1, 64, 0, 200], "size from the caller");
    assert_eq!(boxes.len(), 1);
}

#[test]
fn delimiters_and_padding_are_dropped() {
    let (sps, pps) = (SpsSettings::new(640, 360).encode(), pps(0, 9));
    let sei = [6, 5, 1, 0x80].as_slice();
    let (first, second) = ([0x65, 0x80, 0, 0, 3, 1].as_slice(), [0x65, 0x20, 7].as_slice());
    // Start codes of 3 and 4 bytes, extra null bytes, a delimiter, and filler data.
    let start = [0, 0, 1].as_slice();
    let data = [
        &[0, 0, 0, 0, 1],
        &[9, 0xF0][..],
        start,
        &sps,
        &[0],
        start,
        &pps,
        start,
        sei,
        &[0, 0, 0],
        start,
        first,
        start,
        second,
        start,
        &[12, 0xFF, 0xFF, 0x80],
        &[0, 0],
    ]
    .concat();
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header()).expect("create muxer");
    muxer.write_frame(Frame::video(0, true, &data)).expect("write frame");
    let file = File::read(muxer.finalize().expect("finalize").into_inner());
    let expected = TestFrame::new(0, true, &[&sps, &pps, sei, first, second]);
    check_samples(&file, &file.indexed_samples(), &[expected], 100);
}

#[test]
fn invalid_frames_are_ignored() {
    let frames = small_frames(3, 2);
    let keyframe = frames[0].encode();
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header()).expect("create muxer");
    let is_rejected = |muxer: &mut Muxer<_>, is_keyframe, data: &[u8]| {
        let result = muxer.write_frame(Frame::video(1, is_keyframe, data));
        matches!(result, Err(MuxError::InvalidFrame(_)))
    };
    let without_sets = TestFrame::new(0, true, &[&frames[0].units[2]]).encode();
    let invalid_sps = TestFrame::new(0, true, &[&[0x67, 66], &frames[0].units[1], &frames[0].units[2]]).encode();
    assert!(is_rejected(&mut muxer, false, &frames[1].encode()), "not a key frame");
    assert!(is_rejected(&mut muxer, true, &without_sets));
    assert!(is_rejected(&mut muxer, true, &invalid_sps));
    assert!(muxer.get_mut().get_ref().is_empty());

    write_all(&mut muxer, &frames[..1]);
    assert!(is_rejected(&mut muxer, true, &[]));
    assert!(is_rejected(&mut muxer, true, &keyframe[4..]), "no start code");
    assert!(is_rejected(&mut muxer, true, &[&[1], keyframe.as_slice()].concat()));
    assert!(is_rejected(&mut muxer, false, &[0, 0, 0, 1]), "no NAL unit");
    assert!(
        is_rejected(&mut muxer, false, &[0, 0, 0, 1, 6, 5, 1, 0x80]),
        "no picture"
    );
    write_all(&mut muxer, &frames[1..]);

    let file = File::read(muxer.finalize_at(120 * MS).expect("finalize").into_inner());
    check_samples(&file, &file.indexed_samples(), &frames, 120);
}

#[test]
fn timestamps_must_increase() {
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header()).expect("create muxer");
    let frames = [small_frame(40, Some((640, 360))), small_frame(41, None)];
    write_all(&mut muxer, &frames[..1]);
    let data = small_frame(0, None).encode();
    for timestamp_ns in [0, 40 * MS] {
        let result = muxer.write_frame(Frame::video(timestamp_ns, false, &data));
        assert!(
            matches!(result, Err(MuxError::NonMonotonicTimestamp { previous_ns, .. }) if previous_ns == 40 * MS),
            "{result:?}"
        );
    }
    // More than 6 hours without a frame.
    let result = muxer.write_frame(Frame::video(24_000_000 * MS, false, &data));
    assert!(matches!(result, Err(MuxError::TimestampOutOfRange)), "{result:?}");

    write_all(&mut muxer, &frames[1..]);
    let file = File::read(muxer.finalize().expect("finalize").into_inner());
    let durations: Vec<u64> = file.indexed_samples().iter().map(|sample| sample.duration).collect();
    assert_eq!(durations, [90, 90]);
}

#[test]
fn invalid_headers_are_rejected() {
    let mut too_wide = header();
    too_wide.video.size = Some(Dimensions::new(65_536, 1));
    let mut empty = header();
    empty.video.size = Some(Dimensions::new(0, 1));
    let mut too_large = header();
    too_large.max_fragment_bytes = usize::MAX;
    for header in [too_wide, empty, too_large] {
        let result = Muxer::new_live(Vec::new(), header);
        assert!(matches!(result, Err(MuxError::InvalidHeader(_))), "{result:?}");
    }
}

#[test]
fn a_recording_without_frames_is_an_error() {
    let mut output = Cursor::new(Vec::new());
    let muxer = Muxer::new_seekable(&mut output, header()).expect("create muxer");
    assert!(matches!(muxer.finalize(), Err(MuxError::NoFrames)));
    assert!(output.into_inner().is_empty());
}

#[test]
fn nothing_is_written_after_a_failure() {
    let frames = small_frames(10, 2);
    let complete_len = mux_live(header(), &frames, 400).len();
    for bytes_left in 0..complete_len {
        let mut muxer = Muxer::new_live(Failing { bytes_left }, header()).expect("create muxer");
        let failure = frames.iter().position(|frame| {
            let result = muxer.write_frame(Frame::video(frame.time_ms * MS, frame.is_keyframe, &frame.encode()));
            assert!(matches!(result, Ok(()) | Err(MuxError::Io(_))), "{result:?}");
            result.is_err()
        });
        if failure.is_some() {
            let result = muxer.write_frame(Frame::video(500 * MS, false, &frames[1].encode()));
            assert!(matches!(result, Err(MuxError::AlreadyFailed)), "{result:?}");
            assert!(matches!(muxer.flush_until(500 * MS), Err(MuxError::AlreadyFailed)));
            assert!(matches!(muxer.finalize(), Err(MuxError::AlreadyFailed)));
        } else {
            assert!(matches!(muxer.finalize(), Err(MuxError::Io(_))));
        }
    }
}

#[test]
fn a_file_can_start_anywhere_in_the_output() {
    let frames = small_frames(10, 5);
    let expected = mux(header(), &frames, None);

    let mut output = Cursor::new(Vec::new());
    output.write_all(b"prefix").expect("write");
    output.seek(SeekFrom::Start(6)).expect("seek");
    let mut muxer = Muxer::new_seekable(output, header()).expect("create muxer");
    write_all(&mut muxer, &frames);
    let mut output = muxer.finalize().expect("finalize");
    assert_eq!(output.position(), output.get_ref().len() as u64);
    output.write_all(b"suffix").expect("write");
    assert!(output.into_inner() == [b"prefix", expected.as_slice(), b"suffix"].concat());
}
