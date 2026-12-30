//! Tests of the repair tool on complete, truncated and foreign files.

use std::fs;
use std::io::{self, Cursor};
use std::path::Path;

use xmf_mp4::{remux_file, Codec, Colour, Dimensions, MuxError, ParseError, Recording, RemuxError};

use crate::boxes::{File, ReadSample, SampleEntry};
use crate::outputs::TempDir;
use crate::streams::{check_samples, header, mux, mux_live, real_frames, small_frames, TestFrame, MS};

fn remux(input: &[u8]) -> Result<File<Vec<u8>>, RemuxError> {
    let recording = Recording::parse(Cursor::new(input))?;
    Ok(File::read(recording.remux(Vec::new())?))
}

/// Returns a finished file, the same one without its index, and a live stream.
fn recordings(frames: &[TestFrame], end_ms: u64) -> [Vec<u8>; 3] {
    let finished = mux(header(), frames, Some(end_ms));
    let end = File::read(finished.clone()).one("mdat").payload.end;
    let unfinished = finished[..usize::try_from(end).expect("small file")].to_vec();
    [finished, unfinished, mux_live(header(), frames, end_ms)]
}

#[test]
fn a_copy_has_its_index_at_the_start() {
    let frames = real_frames(4);
    let end_ms = frames.last().expect("a frame").time_ms + 50;
    let mut copies = Vec::new();
    for input in recordings(&frames, end_ms) {
        let recording = Recording::parse(Cursor::new(&input)).expect("parse");
        assert_eq!(recording.codec(), Codec::H264);
        assert_eq!(recording.dimensions(), Dimensions::new(152, 100));
        assert_eq!(recording.colour(), Some(Colour::full_range_bt709()));
        assert_eq!(recording.frame_count(), 40);
        assert_eq!(recording.duration_ns(), end_ms * MS);

        let copy = remux(&input).expect("remux");
        assert_eq!(copy.kinds(), ["ftyp", "moov", "mdat"]);
        let samples = copy.indexed_samples();
        check_samples(&copy, &samples, &frames, end_ms);
        let data = copy.one("mdat").payload.clone();
        assert_eq!(samples[0].offset, data.start);
        assert_eq!(samples[39].offset + samples[39].len, data.end);
        let SampleEntry { boxes, .. } = copy.sample_entry();
        assert_eq!(boxes.len(), 2, "the colours are kept");

        let again = remux(&copy.bytes).expect("remux again");
        assert!(again.bytes == copy.bytes);
        copies.push(copy.bytes);
    }
    assert!(copies.iter().all(|copy| *copy == copies[0]));
}

/// The three kinds of files, and one that was cut short.
#[test]
fn reading_can_start_at_any_key_frame() {
    let frames = small_frames(60, 20);
    let mut files: Vec<_> = recordings(&frames, 2400).into_iter().map(|file| (file, 60)).collect();
    let [_, unfinished, _] = recordings(&frames[..45], 1800);
    files.push((unfinished[..unfinished.len() - 1].to_vec(), 44));
    for (file, count) in files {
        let mut reader = Recording::parse(Cursor::new(file)).expect("parse").into_frames();
        assert_eq!(reader.recording().frame_count(), count);
        let frames = &frames[..count as usize];
        let is_start = |frame: &TestFrame, time: u64| frame.is_keyframe && frame.time_ms * MS <= time;
        let times = frames.iter().map(|frame| frame.time_ms * MS);
        let times: Vec<_> = times
            .flat_map(|time| [time.saturating_sub(1), time, time + 1])
            .collect();
        for time in times.into_iter().rev().chain([u64::MAX]) {
            let position = frames
                .iter()
                .rposition(|frame| is_start(frame, time))
                .expect("a key frame");
            assert_eq!(reader.seek(time), Some(frames[position].time_ms * MS), "{time}");
            for expected in &frames[position..] {
                let frame = reader.next_frame().expect("valid frame").expect("a frame");
                assert_eq!(
                    (frame.timestamp_ns, frame.is_keyframe),
                    (expected.time_ms * MS, expected.is_keyframe)
                );
            }
            assert!(reader.next_frame().expect("no error").is_none());
        }
    }
}

/// Checks the repair of the first bytes of a file, for every length.
fn check_truncations(input: &[u8], samples: &[ReadSample], frames: &[TestFrame], end_ms: u64) {
    for len in 0..input.len() {
        let expected = samples
            .iter()
            .take_while(|sample| sample.offset + sample.len <= len as u64)
            .count();
        match remux(&input[..len]) {
            Ok(copy) => {
                let copied = copy.indexed_samples();
                assert_eq!(copied.len(), expected, "{len} bytes");
                let last_end = frames.get(expected).map_or(end_ms, |frame| frame.time_ms);
                check_samples(&copy, &copied, &frames[..expected], last_end);
            }
            Err(RemuxError::Parse(ParseError::Truncated { .. }) | RemuxError::Mux(MuxError::NoFrames)) => {
                assert_eq!(expected, 0, "{len} bytes");
            }
            Err(error) => panic!("{len} bytes: {error:?}"),
        }
    }
}

#[test]
fn only_the_end_of_a_truncated_recording_is_lost() {
    let frames = small_frames(60, 20);
    let [finished, _, live] = recordings(&frames, 2400);
    // Without its end, a finished file is the same as an unfinished one.
    let samples = File::read(finished.clone()).indexed_samples();
    check_truncations(&finished, &samples, &frames, 2400);
    let samples = File::read(live.clone()).fragments().concat();
    check_truncations(&live, &samples, &frames, 2400);
}

#[test]
fn a_truncated_copy_can_be_repaired_too() {
    let frames = small_frames(60, 20);
    let copy = remux(&mux(header(), &frames, Some(2400))).expect("remux");
    let samples = copy.indexed_samples();
    check_truncations(&copy.bytes, &samples, &frames, 2400);
}

#[test]
fn real_frames_are_recovered_from_a_truncated_file() {
    let frames = real_frames(4);
    let [finished, ..] = recordings(&frames, 10_000);
    let samples = File::read(finished.clone()).indexed_samples();
    for quarter in 1..4 {
        let len = finished.len() * quarter / 4;
        let expected = samples
            .iter()
            .take_while(|sample| sample.offset + sample.len <= len as u64)
            .count();
        assert!(expected > 0);
        let copy = remux(&finished[..len]).expect("remux");
        let end_ms = frames[expected].time_ms;
        check_samples(&copy, &copy.indexed_samples(), &frames[..expected], end_ms);
    }
}

#[test]
fn garbage_after_the_fragments_is_ignored() {
    let frames = small_frames(60, 20);
    let [_, _, live] = recordings(&frames, 2400);
    for garbage in [vec![0; 10_000], vec![0xFF; 10_000], b"\0\0\0\x07moof".to_vec()] {
        let copy = remux(&[live.as_slice(), &garbage].concat()).expect("remux");
        check_samples(&copy, &copy.indexed_samples(), &frames, 2400);
    }
}

#[test]
fn invalid_files_are_rejected() {
    for input in [b"".as_slice(), b"\0\0\0\x08ftyp"] {
        let error = Recording::parse(Cursor::new(input)).expect_err("no description");
        assert!(matches!(error, ParseError::Truncated { .. }), "{error:?}");
    }
    let live = mux_live(header(), &small_frames(10, 5), 400);
    let replace = |from: &[u8], to: &[u8]| {
        let mut bytes = live.clone();
        let start = bytes
            .windows(from.len())
            .position(|window| window == from)
            .expect("a box");
        bytes[start..start + to.len()].copy_from_slice(to);
        Recording::parse(Cursor::new(bytes)).expect_err("invalid file")
    };
    for (error, expected) in [
        (
            Recording::parse(Cursor::new(vec![0; 4096])).expect_err("invalid file"),
            "a box has an invalid size",
        ),
        (replace(b"avc1\0\0\0\0", b"abcd"), "the codec is not supported"),
        (replace(b"vide", b"soun"), "there is no video track"),
        (replace(b"tkhd", b"abcd"), "a required box is missing"),
    ] {
        assert!(
            matches!(error, ParseError::Invalid { reason, .. } if reason == expected),
            "{error:?}"
        );
    }
}

#[test]
fn files_are_remuxed() {
    let directory = TempDir::new("files_are_remuxed");
    let (input, output) = (directory.join("input.mp4"), directory.join("output.mp4"));

    assert!(matches!(remux_file(&input, &output), Err(RemuxError::Open(_))));
    assert!(!output.exists());

    let frames = small_frames(20, 5);
    let live = mux_live(header(), &frames, 800);
    let start_len = usize::try_from(File::read(live.clone()).all("moof")[0].offset).expect("small file");
    fs::write(&output, b"previous").expect("write output");
    for invalid in [b"invalid".as_slice(), &live[..start_len]] {
        fs::write(&input, invalid).expect("write input");
        assert!(matches!(
            remux_file(&input, &output),
            Err(RemuxError::Parse(_) | RemuxError::Mux(MuxError::NoFrames))
        ));
        assert_eq!(fs::read(&output).expect("read output"), b"previous");
    }

    fs::write(&input, &live).expect("write input");
    remux_file(&input, &output).expect("remux");
    let file = File::read(fs::read(&output).expect("read output"));
    check_samples(&file, &file.indexed_samples(), &frames, 800);
}

#[test]
fn the_input_is_never_overwritten() {
    let directory = TempDir::new("the_input_is_never_overwritten");
    let input = directory.join("input.mp4");
    let content = mux(header(), &real_frames(20), None);
    fs::write(&input, &content).expect("write input");

    let hard_link = directory.join("hard-link.mp4");
    fs::hard_link(&input, &hard_link).expect("create hard link");
    let mut outputs = vec![input.clone(), directory.join("./input.mp4"), hard_link];
    if cfg!(windows) {
        outputs.push(directory.join("INPUT.MP4"));
    }
    let symbolic_link = directory.join("symbolic-link.mp4");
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
