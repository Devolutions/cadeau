use std::io::Cursor;

use xmf_aes::KEY_LEN;
use xmf_mp4::{Codec, MovieHeader, VideoTrack};
use xmf_webm::{Chapter, Encryption, Frame, Muxer, SegmentHeader, Tag, TextCue, Track};

use super::*;
use crate::BLOCK_LEN;

const MS: u64 = 1_000_000;
const KEY: [u8; KEY_LEN] = [7; KEY_LEN];
const KEY_ID: &[u8] = b"the key";

/// An event every 400 ms, some with several lines or with what looks like HTML.
fn events() -> Vec<Event> {
    let texts = [
        "C:\\Users",
        "two\nlines\n\nand an empty one",
        "<img src=x onerror=alert(1)>",
        "",
        "é 漢字 🎉",
    ];
    let events = (0..50).map(|number: usize| Event {
        time_ns: 400 * MS * number as u64,
        kind: ["window", "clip board", "<b>"][number % 3].to_owned(),
        text: format!("{}{number}", texts[number % texts.len()]),
    });
    events.collect()
}

/// Pictures of 20 seconds with their size in bytes, larger than a block for the first of each second.
fn pictures() -> impl Iterator<Item = (u64, bool, Vec<u8>)> {
    (0..200u64).map(|number| {
        let is_key = number % 10 == 0;
        let len = if is_key { 100_000 } else { 500 };
        let mut data = vec![number.to_le_bytes()[0]; len];
        if is_key {
            // The start of a key frame of VP8, which tells whether a key is right.
            data[..10].copy_from_slice(b"\x10\0\0\x9D\x01\x2A\x40\0\x40\0");
        }
        (number * 100 * MS, is_key, data)
    })
}

fn webm(is_encrypted: bool, is_live: bool) -> Vec<u8> {
    webm_with(is_encrypted, is_live, false)
}

/// Makes a file with a list of its events, or with another text next to them.
fn webm_with(is_encrypted: bool, is_live: bool, has_event_list: bool) -> Vec<u8> {
    let mut header = SegmentHeader::new("test");
    header.has_event_list = has_event_list;
    header.title = Some(b"My title".to_vec());
    header.tags = vec![Tag::new("USER", "José")];
    if !is_live {
        header.chapters = vec![Chapter::new(0, "Start"), Chapter::new(5000 * MS, "Second <i>")];
    }
    let encryption = is_encrypted.then(|| Encryption::new(KEY_ID));
    let mut video = Track::video(CodecId::Vp8, xmf_webm::Dimensions::new(64, 64));
    video.encryption.clone_from(&encryption);
    let mut text = Track::text(TextKind::Metadata);
    text.name = Some(b"Events".to_vec());
    text.encryption = encryption;
    // As in signed files.
    let mut other = Track::text(TextKind::Metadata);
    other.name = Some(b"Cadeau signatures".to_vec());
    let video = header.add_track(video).expect("add the video");
    let other = (!has_event_list).then(|| header.add_track(other).expect("add another text"));
    let text = header.add_track(text).expect("add the events");

    let output = Cursor::new(Vec::new());
    let mut muxer = if is_live {
        Muxer::new_live(output, header)
    } else {
        Muxer::new_seekable(output, header)
    }
    .expect("start the file");
    if is_encrypted {
        muxer.set_cipher(xmf_aes::Aes128::new(&KEY), 1).expect("set the key");
    }
    let mut events = events().into_iter().peekable();
    for (time_ns, is_keyframe, data) in pictures() {
        let frame = Frame {
            track: video,
            timestamp_ns: time_ns,
            is_keyframe,
            discard_padding_ns: None,
            data: &data,
        };
        muxer.write_frame(frame).expect("write a picture");
        while let Some(event) = events.next_if(|event| event.time_ns <= time_ns) {
            let mut cue = TextCue::new(&event.text);
            cue.identifier = &event.kind;
            muxer.write_text(text, time_ns, Some(0), &cue).expect("write an event");
            if let Some(other) = other {
                let cue = TextCue::new("signature");
                muxer
                    .write_text(other, time_ns, Some(0), &cue)
                    .expect("write another text");
            }
        }
    }
    muxer.finalize().expect("finish the file").into_inner()
}

fn mp4(is_live: bool) -> Vec<u8> {
    let mut video = VideoTrack::new(Codec::H264);
    video.size = xmf_mp4::Dimensions::new(64, 64).into();
    let mut header = MovieHeader::new(video);
    header.events = true;
    header.tags = vec![
        ("TITLE".to_owned(), "My title".to_owned()),
        ("USER".to_owned(), "José".to_owned()),
    ];
    let output = Cursor::new(Vec::new());
    let mut muxer = if is_live {
        xmf_mp4::Muxer::new_live(output, header)
    } else {
        xmf_mp4::Muxer::new_seekable(output, header)
    }
    .expect("start the file");
    let stream = include_bytes!("../../../../xmf-mp4/tests/data/Static.264");
    let starts = units(stream);
    let end_of_first = starts.iter().find(|(_, kind)| *kind == 1).expect("a second picture").0;
    let key_frame = &stream[..end_of_first];
    let mut events = events().into_iter().peekable();
    for (time_ns, is_keyframe, mut data) in pictures() {
        if is_keyframe {
            data = key_frame.to_vec();
        } else {
            data = vec![1; data.len()];
            data.splice(..0, [0, 0, 0, 1, 0x41]);
        }
        let frame = xmf_mp4::Frame::video(time_ns, is_keyframe, &data);
        muxer.write_frame(frame).expect("write a picture");
        while let Some(event) = events.next_if(|event| event.time_ns <= time_ns) {
            muxer
                .write_event(event.time_ns, &event.kind, &event.text)
                .expect("write an event");
        }
    }
    muxer.finalize().expect("finish the file").into_inner()
}

/// Returns the position and the type of each unit of a stream of H.264.
fn units(stream: &[u8]) -> Vec<(usize, u8)> {
    let starts = stream
        .windows(5)
        .enumerate()
        .filter(|(_, bytes)| bytes[..4] == [0, 0, 0, 1]);
    starts.map(|(position, bytes)| (position, bytes[4] & 0x1F)).collect()
}

/// Does a call until it needs nothing more, and gives it `block_count` blocks each time.
fn call(
    file: &[u8],
    reader: &mut EventReader,
    request_count: &mut usize,
    block_count: usize,
    mut function: impl FnMut(&mut EventReader) -> Result<Progress, Error>,
) -> Result<Progress, Error> {
    loop {
        match function(reader)? {
            Progress::Missing(offset) => {
                *request_count += 1;
                let start = usize::try_from(offset).expect("small file");
                let end = file
                    .len()
                    .min(start + block_count * usize::try_from(BLOCK_LEN).expect("small block"));
                assert!(reader.push(offset, &file[start..end]), "useless block at {offset}");
            }
            progress => return Ok(progress),
        }
    }
}

fn read(file: &[u8], key: Option<&[u8; 16]>, block_count: usize) -> Result<(EventReader, Vec<Event>, usize), Error> {
    let mut reader = EventReader::new(file.len() as u64);
    let mut request_count = 0;
    call(file, &mut reader, &mut request_count, block_count, EventReader::open)?;
    if let Some(key) = key {
        reader.set_key(key);
    }
    let mut events = Vec::new();
    loop {
        let progress = call(file, &mut reader, &mut request_count, block_count, |reader| {
            reader.read_events(7)
        })?;
        events.append(&mut reader.take_events());
        if progress == Progress::Done {
            return Ok((reader, events, request_count));
        }
    }
}

fn check_details(details: &Details, is_webm: bool, is_live: bool) {
    let tags = [("TITLE", "My title"), ("USER", "José")];
    let found = details.tags.iter().map(|(name, value)| (name.as_str(), value.as_str()));
    for tag in tags {
        assert!(found.clone().any(|found| found == tag), "{details:?}");
    }
    assert!(details.has_events);
    if is_webm && !is_live {
        let chapters: Vec<_> = details
            .chapters
            .iter()
            .map(|chapter| (chapter.time_ns, &*chapter.title))
            .collect();
        assert_eq!(chapters, [(0, "Start"), (5000 * MS, "Second <i>")]);
    }
    if !is_live {
        let duration_ns = details.duration_ns.expect("a duration");
        assert!((19_900 * MS..=20_000 * MS).contains(&duration_ns), "{duration_ns}");
    }
}

#[test]
fn it_reads_the_events_of_webm_files_piece_by_piece() {
    for (is_encrypted, is_live) in [(false, false), (false, true), (true, false), (true, true)] {
        let file = webm(is_encrypted, is_live);
        for block_count in [1, 3, 1000] {
            let (reader, found, request_count) = read(&file, is_encrypted.then_some(&KEY), block_count).expect("read");
            assert_eq!(found, events());
            assert_eq!(reader.unreadable_count(), 0);
            check_details(reader.details(), true, is_live);
            assert_eq!(reader.details().key_id.as_deref(), is_encrypted.then_some(KEY_ID));
            let whole = file.len().div_ceil(block_count * 65536);
            assert!(
                request_count <= whole + 3,
                "{request_count} requests instead of {whole}"
            );
        }
    }
}

#[test]
fn it_reads_the_events_of_mp4_files_piece_by_piece() {
    for is_live in [false, true] {
        let file = mp4(is_live);
        for block_count in [1, 1000] {
            let (reader, found, _) = read(&file, None, block_count).expect("read");
            assert_eq!(found, events());
            check_details(reader.details(), false, is_live);
        }
    }
}

#[test]
fn a_wrong_key_gives_no_event() {
    let file = webm(true, false);
    let with_list = webm_with(true, false, true);
    for file in [&file, &with_list] {
        let (reader, found, _) = read(file, None, 1).expect("read");
        assert_eq!((found, reader.unreadable_count()), (Vec::new(), 50));
        // The events alone would not tell it: with some of these keys, one of them becomes another text.
        for value in 8..100 {
            let (reader, found, _) = read(file, Some(&[value; 16]), 1).expect("read");
            assert_eq!((found, reader.unreadable_count()), (Vec::new(), 1), "{value}");
        }
    }
}

#[test]
fn a_list_avoids_reading_the_whole_file() {
    for is_encrypted in [false, true] {
        let key = is_encrypted.then_some(&KEY);
        let file = webm_with(is_encrypted, false, true);
        let (reader, found, request_count) = read(&file, key, 1).expect("read");
        assert_eq!(found, events());
        assert_eq!(reader.unreadable_count(), 0);
        check_details(reader.details(), true, false);
        let range = reader.details().event_list.clone().expect("a list");
        assert!(
            range.end - range.start < 5000 && range.end <= file.len() as u64,
            "{range:?}"
        );
        // The start, where the video tells whether the key is right, and the end.
        assert!(request_count <= 5, "{request_count} of {} blocks", file.len() / 65536);

        // Without its end, the file has no list, but the events before it.
        let short = &file[..file.len() / 2];
        let (reader, found, _) = read(short, key, 1).expect("read");
        assert_eq!(reader.details().event_list, None);
        assert_eq!(found, events()[..found.len()]);
        assert!((20..30).contains(&found.len()), "{}", found.len());
    }
}

#[test]
fn a_damaged_list_is_not_used() {
    let mut file = webm_with(false, false, true);
    let (reader, ..) = read(&file, None, 1).expect("read");
    let range = reader.details().event_list.clone().expect("a list");
    let middle = usize::try_from(range.start.midpoint(range.end)).expect("small file");
    file[middle..middle + 40].fill(0xFF);

    let mut reader = EventReader::new(file.len() as u64);
    let mut request_count = 0;
    call(&file, &mut reader, &mut request_count, 1, EventReader::open).expect("open");
    assert_eq!(reader.details().event_list, Some(range));
    let read_some = |reader: &mut EventReader| reader.read_events(1000);
    let progress = call(&file, &mut reader, &mut request_count, 1, read_some);
    assert_eq!(progress, Ok(Progress::More));
    assert_eq!(
        (reader.take_events(), &reader.details().event_list),
        (Vec::new(), &None)
    );
    // Nothing else was read until now, so that the page can ask before.
    assert!(request_count <= 5);
    let progress = call(&file, &mut reader, &mut request_count, 1, read_some);
    assert_eq!(progress, Ok(Progress::Done));
    assert_eq!(reader.take_events(), events());
}

#[test]
fn other_files_are_refused() {
    for file in [&b""[..], b"abc", b"<!DOCTYPE html><p>Not found", &[0; 100_000]] {
        read(file, None, 1).expect_err("not a recording");
    }
    let mut reader = EventReader::new(100);
    reader.read_events(1).expect_err("not open");
}

#[test]
fn damaged_files_end() {
    let files = [
        webm(false, false),
        webm(true, false),
        webm_with(false, false, true),
        webm_with(true, false, true),
        mp4(false),
        mp4(true),
    ];
    let mut random = 1u32;
    for file in &files {
        for _ in 0..60 {
            let mut file = file.clone();
            for _ in 0..10 {
                random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let position = random as usize % file.len().min(if random & 1 == 0 { 2000 } else { usize::MAX });
                file[position] = random.to_be_bytes()[0];
            }
            // Fails, or gives some events.
            drop(read(&file, Some(&KEY), 4));
        }
    }
}
