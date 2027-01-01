//! What reads WebM files.

use std::io::{Cursor, Read, Seek};

use xmf_mp4::DecoderConfig;
use xmf_webm::{
    check_checksums, check_event_list, convert_to_webm, cut, extract_track, join, shorten, split, Attachment,
    Av1Config, ChangeError, Changes, Chapter, ChapterList, CodecId, Edition, Encryption, EventListCheck, ExtractError,
    LiveStream, ParseError, ProblemKind, RawFormat, Reader, Recording, Recovery, RemuxError, RemuxOptions, SplitLimits,
    Tag, TextCue, TrackEncoding, UnsupportedTracks, Vp9Config, ZlibDecoder,
};

use super::rewrite::without_useless_units;
use crate::input::{GrowingFile, Input, StoppingFile};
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

/// Reads the list of the events, and returns whether there is one.
fn read_events<R: Read + Seek>(reader: &mut Reader<R>, len: usize) -> bool {
    let Some(mut list) = reader.event_list().expect("only the file can fail") else {
        return false;
    };
    let mut steps = 0;
    while !matches!(reader.next_event(&mut list), Ok(None)) {
        steps += 1;
        assert!(steps <= len, "more events than bytes");
    }
    true
}

/// Checks that a copy has the right list of its events, or none.
fn check_events(copy: &[u8]) {
    let mut reader = open(copy).expect("the copy is valid");
    let check = check_event_list(Cursor::new(copy)).expect("the copy is valid");
    assert_ne!(check, EventListCheck::Wrong);
    assert_eq!(read_events(&mut reader, copy.len()), check == EventListCheck::Right);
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
    read_events(&mut reader, file.len());
    read(&mut reader, usize::MAX, file.len());
    let _ = check_event_list(Cursor::new(file));
}

/// Copies a file with all the options.
pub(crate) fn copy(data: &[u8]) {
    let (options_byte, file) = data.split_first().unwrap_or((&0, &[]));
    let mut options = RemuxOptions::default();
    options.cues_first = options_byte & 1 != 0;
    options.keep_all = options_byte & 2 != 0;
    options.keep_matroska = options_byte & 4 != 0;
    let first_options = options.clone();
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
    // By default, the videos all go to one track, which cannot have the late pictures of another codec.
    // A copy with only what Matroska allows has no track without the option.
    let videos = |reader: Reader<_>| reader.header().tracks.iter().filter(|track| track.is_video()).count();
    let options = if first_options.keep_matroska || open_with(&output, true).map_or(0, videos) > 1 {
        first_options
    } else {
        RemuxOptions::default()
    };
    if let Ok(copy) = Recording::parse_with(Cursor::new(&output), options) {
        copy.remux(Cursor::new(Vec::new())).expect("the copy is valid");
        check_events(&output);
    }
}

fn open(file: &[u8]) -> Option<Reader<Cursor<&[u8]>>> {
    Reader::new(Cursor::new(file)).ok()
}

/// Opens a file with all that Matroska allows, if `is_complete` is set.
fn open_with(file: &[u8], is_complete: bool) -> Option<Reader<Cursor<&[u8]>>> {
    if is_complete {
        Reader::new_complete(Cursor::new(file)).ok()
    } else {
        open(file)
    }
}

/// Reads all the frames of a complete copy, except those that are compressed.
fn read_complete(file: &[u8]) {
    let mut reader = open_with(file, true).expect("the copy is valid");
    let mut steps = 0;
    while !matches!(reader.next_frame(), Ok(None)) {
        steps += 1;
        assert!(steps <= file.len(), "more frames than bytes");
    }
}

/// Changes what is not frames without a copy. All the rest must stay.
pub(crate) fn in_place(data: &[u8]) {
    let mut input = Input(data);
    let (kind, len) = (input.byte(), usize::from(input.byte()));
    let (count, index) = (u64::from(input.byte() % 8), usize::from(input.byte() % 8));
    let original = input.0;
    let text = "x".repeat(len);
    let Ok(mut before) = Reader::new_complete(Cursor::new(original)) else {
        return;
    };
    // Readers leave out the tags without a text.
    let value = format!("-{text}");
    let tags: Vec<_> = (0..count).map(|_| Tag::new("TEXT", &value)).collect();
    let chapters: Vec<_> = (0..count).map(|index| Chapter::new(index * 1_000_000, &text)).collect();
    let make = || {
        let mut changes = Changes::new();
        if kind & 1 != 0 {
            changes.set_title(&text);
        }
        if kind & 2 != 0 {
            changes.set_tags(tags.clone());
        }
        if kind & 4 != 0 {
            changes.set_chapters(vec![ChapterList::new(Edition::default(), chapters.clone())]);
        }
        if kind & 8 != 0 {
            changes.add_attachment(Attachment::new("a", "b", len as u64), text.as_bytes());
        }
        if kind & 16 != 0 {
            changes.remove_attachment(index);
        }
        changes
    };
    let mut file = Cursor::new(original.to_vec());
    let result = make().apply(&mut file);
    let file = file.into_inner();
    match result {
        Ok(()) => {}
        Err(ChangeError::Io(error)) => panic!("{error}"),
        Err(_) => {
            // What another change did not finish is undone first.
            let is_marked = original.get(4) == Some(&0);
            assert!(
                file == original || is_marked,
                "a file that cannot be changed is not the same"
            );
            return;
        }
    }
    assert!(
        file.len() <= original.len() * 2 + 4096 + 2 * usize::from(u8::MAX) * 10,
        "the file is too large"
    );
    let mut after = Reader::new_complete(Cursor::new(&file[..])).expect("the changed file is valid");
    if kind & 1 != 0 {
        assert_eq!(after.header().title.as_deref().unwrap_or_default(), text.as_bytes());
    }
    if kind & 2 != 0 {
        assert_eq!(after.header().tags, tags);
    }
    if kind & 4 != 0 {
        assert_eq!(after.header().chapters.len() as u64, count);
    }
    if kind & 24 != 0 {
        // The reader only tells those of the first list, but the changes keep all of them.
        let count = before.attachments().len() + usize::from(kind & 8 != 0);
        assert!(after.attachments().len() + usize::from(kind & 16 != 0) >= count);
    }
    assert_eq!(after.header().tracks, before.header().tracks);
    let old_len = len_before_change(original);
    same_frames(&mut before, &mut after, old_len);

    // Stops somewhere, where the input decides.
    let sum = data.iter().fold(0usize, |sum, byte| {
        sum.wrapping_mul(31).wrapping_add(usize::from(*byte))
    });
    let mut stopping = StoppingFile {
        file: Cursor::new(original.to_vec()),
        left: sum % (file.len() + 1),
    };
    let is_changed = make().apply(&mut stopping).is_ok();
    let stopped = stopping.file.into_inner();
    let mut now = Reader::new_complete(Cursor::new(&stopped[..])).expect("a change that stopped leaves a valid file");
    let mut before = Reader::new_complete(Cursor::new(original)).expect("this file was read before");
    let content = |reader: &Reader<Cursor<&[u8]>>| {
        let header = reader.header();
        let names: Vec<_> = reader
            .attachments()
            .iter()
            .map(|attachment| attachment.name.clone())
            .collect();
        format!(
            "{:?} {:?} {:?} {names:?}",
            header.title,
            header.tags,
            header.chapters.len()
        )
    };
    let now_content = content(&now);
    assert!(
        now_content == content(&after) || !is_changed && now_content == content(&before),
        "a change that stopped was made in part"
    );
    assert_eq!(now.header().tracks, before.header().tracks);
    same_frames(&mut before, &mut now, old_len);
}

/// Returns the length of a file without what a change that did not finish has added, as the end of its journal tells.
fn len_before_change(file: &[u8]) -> usize {
    const MAGIC: &[u8] = b"xmf-webm change\0";

    let is_marked = file.get(4) == Some(&0);
    let position = file.windows(MAGIC.len()).rposition(|bytes| is_marked && bytes == MAGIC);
    let bytes = position.and_then(|position| file.get(position + MAGIC.len() + 8..position + MAGIC.len() + 16));
    let old_len = bytes.and_then(|bytes| Some(u64::from_be_bytes(bytes.try_into().ok()?)));
    let old_len = old_len.and_then(|len| usize::try_from(len).ok());
    old_len.map_or(file.len(), |len| len.min(file.len()))
}

/// Checks the frames of a changed file. `len` is the length of the file before.
fn same_frames(before: &mut Reader<Cursor<&[u8]>>, after: &mut Reader<Cursor<&[u8]>>, len: usize) {
    for _ in 0..=len {
        let (old, new) = (before.next_frame(), after.next_frame());
        match (old, new) {
            (Ok(Some(old)), Ok(Some(new))) => assert_eq!(old, new),
            (Ok(None), Ok(None)) => break,
            (Err(old), Err(new)) => assert_eq!(old.to_string(), new.to_string()),
            // An element that is broken at the end of the file looks like a file that was cut, until something follows it.
            (Ok(None), Err(ParseError::Invalid { offset, .. })) if offset + 8 >= len as u64 => break,
            (old, new) => panic!("{old:?} became {new:?}"),
        }
    }
}

/// Cuts, splits and joins files.
pub(crate) fn edit(data: &[u8]) {
    let mut input = Input(data);
    let kind = input.byte();
    let (start, end) = (input.time_ns(), input.time_ns());
    let max_size = u64::from(input.u16());
    let second_len = usize::from(input.u16());
    let file = input.0;
    let is_complete = kind & 64 != 0;
    let open_input = |file| open_with(file, is_complete);
    // Joining can add silence, and each frame can be alone in a cluster.
    let max_len = 4_096 + 64 * file.len();
    let check = |output: Cursor<Vec<u8>>| {
        let output = output.into_inner();
        if let Some(mut reader) = open(&output) {
            read(&mut reader, usize::MAX, output.len());
            check_events(&output);
            if is_complete {
                read_complete(&output);
            }
        }
        output.len()
    };
    match kind % 4 {
        0 => {
            let Some(mut reader) = open_input(file) else { return };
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
            let Some(mut reader) = open_input(file) else { return };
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
            let (Some(first), Some(second), Some(third)) = (open_input(file), open_input(second), open_input(file))
            else {
                return;
            };
            if let Ok((output, times)) = join(&mut [first, second, third], Cursor::new(Vec::new())) {
                assert_eq!(times.len(), 3);
                assert!(check(output) <= 40 << 20);
            }
        }
        _ => {
            let Some(mut reader) = open_input(file) else { return };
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
    const KEEP_MATROSKA: u8 = 8;

    let (options, file) = data.split_first().unwrap_or((&0, &[]));
    for problem in check_checksums(Cursor::new(file)).unwrap_or_default() {
        assert!(problem.offset + problem.size <= file.len() as u64, "{problem:?}");
    }
    let input = Cursor::new(file);
    let recovery = if options & KEEP_MATROSKA != 0 {
        Recovery::new_complete(input)
    } else if options & USE_OTHER_HEADER == 0 {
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
    if options & KEEP_MATROSKA != 0 {
        read_complete(&output);
    }
    let mut reader = open(&output).expect("the copy is valid");
    assert!(read(&mut reader, usize::MAX, output.len()) <= file.len());
    check_events(&output);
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

/// Returns the shortest packet with the same sound frames. The writer can make a packet longer before it encrypts it.
fn without_opus_padding(packet: &[u8]) -> Vec<u8> {
    const HAS_PADDING: u8 = 1 << 6;

    let [first, count, data @ ..] = packet else {
        return packet.to_vec();
    };
    if first & 3 != 3 {
        return packet.to_vec();
    }
    let mut data = data;
    if count & HAS_PADDING != 0 {
        let Some(more) = data.iter().position(|byte| *byte != 255) else {
            return packet.to_vec();
        };
        let len = 254 * more + usize::from(data[more]);
        data = &data[more + 1..];
        data = &data[..data.len().saturating_sub(len)];
    }
    // One frame, two of the same size, or two with the size of the first one do not need the number.
    let first = first & !3;
    match count & !HAS_PADDING {
        1 => [&[first], data].concat(),
        2 => [&[first | 1], data].concat(),
        0x82 => [&[first | 2], data].concat(),
        count => [&[first | 3, count], data].concat(),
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
            let is_opus = matches!(track.codec_id, CodecId::Opus);
            all.push(if is_opus {
                without_opus_padding(frame.data)
            } else {
                frame.data.to_vec()
            });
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

/// Replaces zlib: `xmf-webm` does not know what decompresses.
pub(super) struct Twice;

impl ZlibDecoder for Twice {
    fn decompress(&self, data: &[u8], max_len: usize) -> Option<Vec<u8>> {
        let is_valid = data.first() != Some(&0xFF) && data.len() <= max_len / 2;
        is_valid.then(|| data.repeat(2))
    }
}

/// Reads the attachments of a file, in small pieces.
fn read_attachments<R: Read + Seek>(reader: &mut Reader<R>, len: usize) {
    let sizes: Vec<_> = reader.attachments().iter().map(|file| file.size).collect();
    for (index, size) in sizes.into_iter().enumerate().take(8) {
        assert!(size <= len as u64, "an attachment is larger than the file");
        let (mut offset, mut buffer) = (0, [0; 999]);
        while let Ok(count @ 1..) = reader.read_attachment(index, offset, &mut buffer) {
            offset += count as u64;
        }
        assert_eq!(offset, size, "the attachment is in the file");
    }
}

/// Reads the pictures and sounds that a WebM file can have. Returns whether nothing is damaged too.
///
/// The time of a picture that goes back becomes the one before, as in a copy.
fn webm_frames<R: Read + Seek>(reader: &mut Reader<R>) -> (Vec<(Vec<u8>, u64)>, bool) {
    let tracks = reader.header().tracks.clone();
    for index in 0..tracks.len() {
        let number = reader.header().track_number(index).expect("the track is there");
        let is_readable = !matches!(reader.track_encoding(number), Some(TrackEncoding::Compressed));
        reader.set_track_enabled(number, is_readable);
    }
    reader.rewind();
    let (mut frames, mut is_whole) = (Vec::new(), true);
    let mut last_ns = vec![0; tracks.len()];
    loop {
        match reader.next_frame() {
            Ok(Some(packet)) => {
                let frame = packet.frame;
                let index = usize::from(frame.track.get()) - 1;
                let track = &tracks[index];
                let mut time_ns = frame.timestamp_ns;
                if track.is_video() {
                    time_ns = time_ns.max(last_ns[index]);
                    last_ns[index] = time_ns;
                }
                if track.is_text() || matches!(track.codec_id, CodecId::Other(_)) {
                    continue;
                }
                let is_av1 = track.codec_id == CodecId::Av1;
                // The writer removes some units, and frames that are empty.
                let data = Some(frame.data).filter(|_| is_av1).and_then(without_useless_units);
                let data = data.unwrap_or_else(|| frame.data.to_vec());
                if !data.is_empty() {
                    frames.push((data, time_ns));
                }
            }
            Ok(None) => return (frames, is_whole),
            Err(_) => is_whole = false,
        }
    }
}

/// Reads a Matroska file with what WebM does not have, and makes a WebM file from it.
pub(crate) fn matroska(data: &[u8]) {
    let (kind, file) = data.split_first().unwrap_or((&0, &[]));
    let new = || {
        let mut reader = Reader::new_matroska(Cursor::new(file)).ok()?;
        if kind & 1 == 0 {
            reader.set_zlib_decoder(Twice);
        }
        Some(reader)
    };
    let Some(mut reader) = new() else { return };
    read_attachments(&mut reader, file.len());
    let configs: Vec<_> = reader
        .header()
        .tracks
        .iter()
        .map(|track| DecoderConfig::parse(track.codec_private.as_deref()?))
        .collect();
    let (mut total, mut steps) = (0, 0);
    let mut picture = Vec::new();
    loop {
        match reader.next_frame() {
            Ok(Some(packet)) => {
                let frame = packet.frame;
                total += frame.data.len();
                if let Some(config) = &configs[usize::from(frame.track.get()) - 1] {
                    let _ = config.unpack(frame.data, frame.is_keyframe, &mut picture);
                    // Lengths of one byte can become start codes.
                    assert!(picture.len() <= 5 * frame.data.len() + 5 * file.len());
                }
            }
            Ok(None) => break,
            Err(_) => {}
        }
        steps += 1;
        assert!(steps <= file.len(), "more frames than bytes");
    }
    assert!(total <= 2 * file.len(), "{total} bytes from {}", file.len());

    let unsupported = if kind & 2 == 0 {
        UnsupportedTracks::LeaveOut
    } else {
        UnsupportedTracks::Refuse
    };
    let mut reader = new().expect("it was opened before");
    let track_count = reader.header().tracks.len();
    let result = convert_to_webm(&mut reader, Cursor::new(Vec::new()), unsupported);
    let Ok((output, _)) = result else { return };
    let mut copy = Reader::new(Cursor::new(output.into_inner())).expect("the copy is valid");
    let tracks = &copy.header().tracks;
    assert!(tracks.len() <= track_count);
    assert!(tracks
        .iter()
        .all(|track| !matches!(track.codec_id, CodecId::Srt | CodecId::Other(_))));
    assert!(copy.attachments().is_empty());
    let (mut expected, is_whole) = webm_frames(&mut new().expect("it was opened before"));
    let (mut copied, _) = webm_frames(&mut copy);
    if is_whole {
        // The copy is sorted by time, and each packet of a block now has its own time in the unit of the file.
        let unit = copy.header().timecode_scale_ns;
        expected.sort();
        copied.sort();
        assert_eq!(copied.len(), expected.len(), "other frames");
        let mut pairs = copied.iter().zip(&expected);
        assert!(
            pairs.all(|((data, time), (old_data, old_time))| data == old_data && time.abs_diff(*old_time) <= unit),
            "other frames"
        );
    }
}

/// Saves each track of a WebM or Matroska file.
pub(crate) fn matroska_extract(file: &[u8]) {
    let Ok(mut reader) = Reader::new_complete(Cursor::new(file)) else {
        return;
    };
    for index in 0..reader.header().tracks.len() {
        let Some(number) = reader.header().track_number(index) else {
            continue;
        };
        let format = RawFormat::of(&reader.header().tracks[index]);
        match extract_track(&mut reader, number, Cursor::new(Vec::new())) {
            Ok(output) => {
                assert!(format.is_some());
                let len = output.into_inner().len();
                // A subtitle has times, and a packet can be as small as a byte.
                assert!(len <= 256 * 1024 + 64 * file.len(), "{len} bytes");
            }
            Err(ExtractError::Write(error)) => panic!("{error}"),
            Err(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::seeds;

    #[test]
    fn valid_files_are_opened() {
        // Only the file is after the options.
        for seed in seeds::webm_copy() {
            let mut reader = open(&seed.data[1..]).expect("the file is valid");
            assert!(webm_frames(&mut reader).1);
        }
    }

    #[test]
    fn matroska_files_are_converted() {
        let mut without_webm_tracks = 0;
        for seed in seeds::webm_matroska() {
            let (kind, file) = seed.data.split_first().expect("there is a file");
            matroska(&seed.data);
            if *kind != 0 {
                continue;
            }
            let mut reader = Reader::new_matroska(Cursor::new(file)).expect("the file is valid");
            reader.set_zlib_decoder(Twice);
            let output = Cursor::new(Vec::new());
            let result = convert_to_webm(&mut reader, output, UnsupportedTracks::LeaveOut);
            if matches!(result, Err(RemuxError::NothingToCopy)) {
                without_webm_tracks += 1;
                continue;
            }
            let (output, _) = result.expect("a copy");
            let mut copy = Reader::new(output).expect("the copy is valid");
            let (frames, is_whole) = webm_frames(&mut copy);
            assert!(is_whole && !frames.is_empty());
        }
        assert_eq!(without_webm_tracks, 1);
    }
}
