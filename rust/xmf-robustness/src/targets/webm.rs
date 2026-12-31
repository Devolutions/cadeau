//! What reads WebM files.

use std::io::{Cursor, Read, Seek};

use xmf_webm::{
    cut, join, shorten, split, Av1Config, CodecId, Encryption, LiveStream, ParseError, ProblemKind, Reader, Recording,
    Recovery, RemuxError, RemuxOptions, SplitLimits, TextCue, Vp9Config,
};

use crate::input::{GrowingFile, Input};
use crate::seeds::{TestCipher, KEY_ID};

/// Reads up to `max_count` frames, and returns the size of their data. `len` is the size of the file.
fn read<R: Read + Seek>(reader: &mut Reader<R>, max_count: usize, len: usize) -> usize {
    let mut total = 0;
    let mut steps = 0;
    for _ in 0..max_count {
        match reader.next_frame() {
            Ok(Some(packet)) => {
                total += packet.frame.data.len();
                let _ = TextCue::parse(packet.frame.data);
                let _ = Av1Config::from_packet(packet.frame.data);
                let _ = Vp9Config::from_packet(packet.frame.data);
            }
            Ok(None) => break,
            Err(_) => {}
        }
        steps += 1;
        assert!(steps <= len, "more frames than bytes");
    }
    total
}

/// Reads, seeks, and reads again, while the file grows.
pub(crate) fn reader(data: &[u8]) {
    let mut input = Input(data);
    let count = usize::from(input.byte() % 24);
    let mut calls = Input(input.take(3 * count));
    let visible = usize::from(input.byte());
    let file = input.0;
    let visible = if visible < 128 {
        file.len()
    } else {
        file.len() * (visible - 127) / 128
    };
    let (growing, len) = GrowingFile::new(file, visible);
    let Ok(mut reader) = Reader::new(growing) else {
        return;
    };
    let _ = reader.duration_ns();
    for _ in 0..count {
        let kind = calls.byte();
        match kind % 8 {
            0 | 1 => {
                let total = read(&mut reader, calls.u16().into(), file.len());
                assert!(total <= file.len(), "{total} bytes from {}", file.len());
            }
            2..=4 => {
                let time = u64::from(calls.u16()) << (kind >> 3);
                let found = reader.seek(time).expect("only the file can fail");
                assert_eq!(
                    reader.seek(time).expect("only the file can fail"),
                    found,
                    "the same time again"
                );
            }
            5 => {
                let index = calls.below(4);
                if let Some(track) = reader.header().track_number(index) {
                    let _ = reader.track_encoding(track);
                    reader.set_track_enabled(track, kind & 8 == 0);
                }
            }
            _ => {
                len.set((len.get() + calls.below(file.len() + 1)).min(file.len()));
                let _ = reader.refresh();
            }
        }
    }
    for track in 0..reader.header().tracks.len() {
        if let Some(track) = reader.header().track_number(track) {
            reader.set_track_enabled(track, true);
        }
    }
    len.set(file.len());
    let _ = reader.refresh();
    let _ = reader.seek(0);
    read(&mut reader, usize::MAX, file.len());
}

/// Copies a file with all the options.
pub(crate) fn copy(data: &[u8]) {
    let (options_byte, file) = data.split_first().unwrap_or((&0, &[]));
    let mut options = RemuxOptions::default();
    options.cues_first = options_byte & 1 != 0;
    options.keep_all = options_byte & 2 != 0;
    let Ok(recording) = Recording::parse_with(Cursor::new(file), options) else {
        return;
    };
    let Ok(output) = recording.remux(Cursor::new(Vec::new())) else {
        return;
    };
    let output = output.into_inner();
    // Each frame can start a cluster and have a cue point.
    assert!(
        output.len() <= 1024 + 64 * file.len(),
        "{} bytes from {}",
        output.len(),
        file.len()
    );
    // The copy keeps a few values that the reader refuses.
    if let Ok(copy) = Recording::parse(Cursor::new(&output)) {
        copy.remux(Cursor::new(Vec::new())).expect("the copy is valid");
    }
}

fn open(file: &[u8]) -> Option<Reader<Cursor<&[u8]>>> {
    Reader::new(Cursor::new(file)).ok()
}

/// Cuts, splits and joins files.
pub(crate) fn edit(data: &[u8]) {
    let mut input = Input(data);
    let kind = input.byte();
    let (start, end) = (input.time_ns(), input.time_ns());
    let max_size = u64::from(input.u16());
    let second_len = usize::from(input.u16());
    let file = input.0;
    // Joining can add silence, and each frame can be alone in a cluster.
    let max_len = 4_096 + 64 * file.len();
    let check = |output: Cursor<Vec<u8>>| {
        let output = output.into_inner();
        if let Some(mut reader) = open(&output) {
            read(&mut reader, usize::MAX, output.len());
        }
        output.len()
    };
    match kind % 4 {
        0 => {
            let Some(mut reader) = open(file) else { return };
            let end = Some(end).filter(|end| *end > 0);
            for _ in 0..2 {
                // The reader can be used again.
                match cut(&mut reader, start, end, Cursor::new(Vec::new())) {
                    Ok((output, _)) => assert!(check(output) <= max_len),
                    Err(RemuxError::Parse(ParseError::Io(error))) => panic!("{error}"),
                    Err(_) => {}
                }
            }
        }
        1 => {
            let Some(mut reader) = open(file) else { return };
            let limits = SplitLimits {
                max_duration_ns: Some(start).filter(|limit| *limit > 0),
                max_size: Some(max_size).filter(|limit| *limit > 0),
            };
            let _ = split(&mut reader, limits, |number| {
                assert!(number <= file.len(), "more parts than bytes");
                Ok(Cursor::new(Vec::new()))
            });
        }
        2 => {
            // The same file, with another end.
            let second = &file[..file.len().saturating_sub(second_len % (file.len() + 1))];
            let (Some(first), Some(second), Some(third)) = (open(file), open(second), open(file)) else {
                return;
            };
            if let Ok((output, times)) = join(&mut [first, second, third], Cursor::new(Vec::new())) {
                assert_eq!(times.len(), 3);
                assert!(check(output) <= 40 << 20);
            }
        }
        _ => {
            let Some(mut reader) = open(file) else { return };
            // Any answer is possible.
            let is_active = |data: &[u8]| data.last().map_or(true, |byte| byte & 7 == 0);
            let result = shorten(&mut reader, Cursor::new(Vec::new()), start, |_, packet| {
                is_active(packet.frame.data)
            });
            if let Ok((output, parts)) = result {
                assert!(check(output) <= max_len);
                assert!(parts.iter().all(|part| part.start_ns < part.end_ns), "{parts:?}");
            }
        }
    }
}

/// Finds what is wrong, and copies the rest: the copy is always good.
pub(crate) fn repair(data: &[u8]) {
    const USE_OTHER_HEADER: u8 = 1;
    const CHECK_PICTURES: u8 = 2;
    const LEAVE_OUT_PICTURES: u8 = 4;

    let (options, file) = data.split_first().unwrap_or((&0, &[]));
    let input = Cursor::new(file);
    let recovery = if options & USE_OTHER_HEADER == 0 {
        Recovery::new(input)
    } else {
        Recovery::with_header_of(input, Cursor::new(file))
    };
    let Ok(mut recovery) = recovery else { return };
    // Any answer is possible.
    let is_right = |data: &[u8]| data.iter().fold(0, |sum: u8, byte| sum.wrapping_add(*byte)) & 3 != 0;
    if options & LEAVE_OUT_PICTURES != 0 {
        let result =
            recovery.repair_without_invalid_pictures(Cursor::new(Vec::new()), |_, packet| is_right(packet.frame.data));
        if let Ok((output, _)) = result {
            let output = output.into_inner();
            let mut reader = open(&output).expect("the copy is valid");
            assert!(read(&mut reader, usize::MAX, output.len()) <= file.len());
        }
        return;
    }
    let output = Cursor::new(Vec::new());
    let (expected, result) = if options & CHECK_PICTURES == 0 {
        (recovery.check(), recovery.repair(output))
    } else {
        (
            recovery.check_pictures(|_, packet| is_right(packet.frame.data)),
            recovery.repair_and_check_pictures(output, |_, packet| is_right(packet.frame.data)),
        )
    };
    let expected = expected.expect("only the file can fail");
    for problem in &expected {
        let len = file.len() as u64;
        let is_part = problem.offset <= len && problem.size <= len - problem.offset;
        assert!(is_part || problem.size == 0, "{problem:?}");
    }
    let Ok((output, problems)) = result else { return };
    assert_eq!(problems, expected, "the same problems");

    let output = output.into_inner();
    let mut reader = open(&output).expect("the copy is valid");
    assert!(read(&mut reader, usize::MAX, output.len()) <= file.len());
    let mut copy = Recovery::new(Cursor::new(&output)).expect("the copy is valid");
    for problem in copy.check().expect("the copy is valid") {
        // The index is about keyframes, and maybe none is left.
        let is_repaired = !matches!(
            problem.kind,
            ProblemKind::SoundGap | ProblemKind::MissingKeyframe | ProblemKind::NoIndex
        );
        assert!(!is_repaired, "the copy has {problem:?}, and the file {problems:?}");
    }
}

/// Follows a live stream that comes in pieces. The result does not depend on them.
pub(crate) fn live(data: &[u8]) {
    let mut input = Input(data);
    let max_size = match input.byte() {
        0..=9 => usize::from(input.byte()) * 8,
        _ => LiveStream::DEFAULT_MAX_SIZE,
    };
    let count = usize::from(input.byte() % 32);
    let mut sizes = Input(input.take(2 * count));
    let stream = input.0;

    let mut pieces = LiveStream::with_max_size(max_size);
    let mut rest = Input(stream);
    let mut has_failed = false;
    for index in 0..=count {
        let piece = if index == count {
            rest.0
        } else {
            rest.take(sizes.below(stream.len() / 4 + 2))
        };
        has_failed |= pieces.write(piece).is_err();
        match pieces.start() {
            Ok(start) => {
                assert!(!has_failed);
                if let Some(start) = start {
                    assert!(start.data.len() <= max_size);
                    if let Some(mut reader) = open(start.data) {
                        read(&mut reader, usize::MAX, start.data.len());
                    }
                }
            }
            Err(_) => assert!(has_failed),
        }
    }

    let mut whole = LiveStream::with_max_size(max_size);
    assert_eq!(whole.write(stream).is_err(), has_failed);
    if let (Ok(whole), Ok(pieces)) = (whole.start(), pieces.start()) {
        assert_eq!(whole, pieces);
    }
}

/// Returns the data of all the frames that are not empty, except those of AV1, whose delimiters are not copied. Also returns
/// whether all the key frames of a VP9 video are whole.
fn decrypted(file: &[u8], options: &RemuxOptions, key: TestCipher) -> Result<(Vec<Vec<u8>>, bool), RemuxError> {
    let mut recording = Recording::parse_with(Cursor::new(file), options.clone())?;
    recording.add_cipher(KEY_ID, key);
    let header = recording.header().clone();
    let mut frames = recording.into_frames();
    let mut all = Vec::new();
    let mut are_whole = true;
    while let Some(frame) = frames.next_frame()? {
        let track = header.track(frame.track).expect("frames have a track");
        if frame.is_keyframe && track.is_video() {
            // Damage can also change the codec.
            are_whole &= track.codec_id == CodecId::Vp9 && Vp9Config::from_packet(frame.data).is_some();
        }
        if !frame.data.is_empty() && track.codec_id != CodecId::Av1 {
            all.push(frame.data.to_vec());
        }
    }
    // A copy puts the frames of a damaged file in the order of their times.
    all.sort_unstable();
    Ok((all, are_whole))
}

/// Reads files with encrypted frames, and copies them with, without and with another encryption.
pub(crate) fn encryption(data: &[u8]) {
    const HAS_KEY: u8 = 1;
    const ENCRYPTS: u8 = 2;
    const KEEPS_ALL: u8 = 4;
    const KEY: TestCipher = TestCipher(1);
    const NEW_KEY: TestCipher = TestCipher(2);

    let (choice, file) = data.split_first().unwrap_or((&0, &[]));
    if let Some(mut reader) = open(file) {
        reader.add_cipher(KEY_ID, KEY);
        for _ in 0..2 {
            assert!(read(&mut reader, usize::MAX, file.len()) <= file.len());
            let _ = reader.seek(0);
        }
    }

    let mut options = RemuxOptions::default();
    options.keep_all = choice & KEEPS_ALL != 0;
    let Ok(mut recording) = Recording::parse_with(Cursor::new(file), options.clone()) else {
        return;
    };
    if choice & HAS_KEY != 0 {
        recording.add_cipher(KEY_ID, KEY);
    }
    if choice & ENCRYPTS != 0 {
        recording.encrypt(Encryption::new(KEY_ID), NEW_KEY, 7);
    }
    let Ok(output) = recording.remux(Cursor::new(Vec::new())) else {
        return;
    };
    let output = output.into_inner();
    let new_key = if choice & ENCRYPTS != 0 { NEW_KEY } else { KEY };
    let Ok((frames, are_whole)) = decrypted(file, &options, KEY) else {
        return;
    };
    match decrypted(&output, &options, new_key) {
        Ok((copied, _)) => assert_eq!(copied, frames, "other frames"),
        // The copy keeps a few values that the reader refuses. The right key seems wrong when a key frame is damaged.
        Err(RemuxError::Parse(ParseError::WrongKey { .. })) => assert!(!are_whole, "the key is right"),
        Err(_) => {}
    }
}
