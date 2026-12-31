//! Tests of the list of the events at the end of a file.

#![allow(clippy::unwrap_used)] // A panic is how a test fails.

use std::io::Cursor;

use xmf_webm::{
    check_event_list, convert_to_webm, cut, join, shorten, split, BlockAddition, Encryption, EventListCheck, Frame,
    Muxer, Packet, ParseError, Reader, Recording, Recovery, RemuxOptions, SegmentHeader, SplitLimits, TextKind, Track,
    UnsupportedTracks,
};

use crate::encryption::{change_key, header, write_all, TestCipher, KEY_ID, OTHER_ID};

const MS: u64 = 1_000_000;
const KEY: u64 = 7;
const MARK: &[u8] = b"CADEAU_EVENTS";

/// Time, duration and data of an event.
type Event = (u64, Option<u64>, Vec<u8>);

fn write(header: &SegmentHeader) -> Vec<u8> {
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header.clone()).unwrap();
    if header.tracks[0].encryption.is_some() {
        muxer.set_cipher(TestCipher(KEY), 1).unwrap();
    }
    write_all(&mut muxer, header).unwrap();
    muxer.finalize().unwrap().into_inner()
}

/// Recording with five events.
fn recording(is_encrypted: bool) -> Vec<u8> {
    let encryption = is_encrypted.then(|| Encryption::new(KEY_ID));
    let mut header = header(encryption.as_ref());
    header.has_event_list = true;
    write(&header)
}

fn open(file: &[u8]) -> Reader<Cursor<&[u8]>> {
    let mut reader = Reader::new(Cursor::new(file)).unwrap();
    for id in [KEY_ID, OTHER_ID] {
        reader.add_cipher(id, TestCipher(KEY));
    }
    reader
}

fn to_event(packet: Packet<'_>) -> Event {
    assert!(packet.frame.is_keyframe && packet.additions.is_empty());
    (
        packet.frame.timestamp_ns,
        packet.duration_ns,
        packet.frame.data.to_vec(),
    )
}

/// Returns the events that are between the pictures.
fn events(file: &[u8]) -> Vec<Event> {
    let mut reader = open(file);
    let is_events = |track: &Track| track.codec_id == xmf_webm::CodecId::WebVtt(TextKind::Metadata);
    let index = reader.header().tracks.iter().position(is_events).unwrap();
    let track = reader.header().track_number(index).unwrap();
    let mut events = Vec::new();
    while let Some(packet) = reader.next_frame().unwrap() {
        if packet.frame.track == track {
            events.push(to_event(packet));
        }
    }
    events
}

/// Returns the events of the list.
fn listed(file: &[u8]) -> Option<Vec<Event>> {
    let mut reader = open(file);
    let mut list = reader.event_list().unwrap()?;
    let mut events = Vec::new();
    while let Some(packet) = reader.next_event(&mut list).unwrap() {
        events.push(to_event(packet));
    }
    Some(events)
}

fn check(file: &[u8]) -> EventListCheck {
    check_event_list(Cursor::new(file)).unwrap()
}

/// Checks that a file has a list of `count` events, and that it is right.
fn assert_listed(file: &[u8], count: usize, name: &str) {
    let events = events(file);
    assert_eq!(events.len(), count, "{name}");
    assert_eq!(listed(file).as_ref(), Some(&events), "{name}");
    assert_eq!(check(file), EventListCheck::Right, "{name}");
}

fn assert_not_listed(file: &[u8], name: &str) {
    assert_eq!(listed(file), None, "{name}");
    assert_eq!(check(file), EventListCheck::Missing, "{name}");
    assert!(!file.windows(MARK.len()).any(|bytes| bytes == MARK), "{name}");
}

fn keep_all() -> RemuxOptions {
    let mut options = RemuxOptions::default();
    options.keep_all = true;
    options
}

#[test]
fn the_list_has_the_events() {
    for is_encrypted in [false, true] {
        let file = recording(is_encrypted);
        assert_listed(&file, 5, "a recording");
        let mut reader = open(&file);
        let range = reader.event_list_range().unwrap().unwrap();
        let range = usize::try_from(range.start).unwrap()..usize::try_from(range.end).unwrap();
        assert!(file[range.clone()].ends_with(MARK));
        assert_eq!(file[range.end..][..4], [0x1C, 0x53, 0xBB, 0x6B], "the index comes next");
        if is_encrypted {
            // What is the same in each encrypted text is not there.
            assert!(range.len() < 200, "{} bytes", range.len());
            assert!(!file.windows(6).any(|bytes| bytes == b"secret"));
        }
        // The events can be read again, and the frames go on where they were.
        let mut list = reader.event_list().unwrap().unwrap();
        let first = reader.next_frame().unwrap().unwrap().frame.data.to_vec();
        for _ in 0..2 {
            let mut count = 0;
            while reader.next_event(&mut list).unwrap().is_some() {
                count += 1;
            }
            assert_eq!(count, 5);
            list.rewind();
        }
        let second = reader.next_frame().unwrap().unwrap().frame.data.to_vec();
        reader.rewind();
        assert_eq!(reader.next_frame().unwrap().unwrap().frame.data, first);
        assert_eq!(reader.next_frame().unwrap().unwrap().frame.data, second);
    }
}

#[test]
fn the_index_can_be_at_the_start() {
    let mut header = header(None);
    header.has_event_list = true;
    header.has_only_keyframe_cues = true;
    header.cues_room = Some(1000);
    let file = write(&header);
    assert!(file.ends_with(MARK));
    assert_listed(&file, 5, "a recording with its index at the start");
}

#[test]
fn encrypted_events_need_the_key() {
    let file = recording(true);
    let mut reader = Reader::new(Cursor::new(&file)).unwrap();
    let mut list = reader.event_list().unwrap().unwrap();
    for _ in 0..5 {
        let error = reader.next_event(&mut list).unwrap_err();
        assert!(matches!(error, ParseError::Encoded { .. }), "{error:?}");
    }
    assert_eq!(reader.next_event(&mut list).unwrap(), None);
}

/// Even before a key frame shows that the key is wrong.
#[test]
fn a_wrong_key_does_not_give_noise() {
    let file = recording(true);
    let mut reader = Reader::new(Cursor::new(&file)).unwrap();
    let mut list = reader.event_list().unwrap().unwrap();
    for key in [KEY + 1, KEY] {
        reader.add_cipher(KEY_ID, TestCipher(key));
        list.rewind();
        for _ in 0..5 {
            match reader.next_event(&mut list) {
                Ok(Some(packet)) => assert!(key == KEY && packet.frame.data.starts_with(b"\n\nsecret event")),
                Err(ParseError::WrongKey { .. }) => assert_ne!(key, KEY),
                other => panic!("{other:?}"),
            }
        }
        assert_eq!(reader.next_event(&mut list).unwrap(), None);
    }
}

/// Adds a list before the index of a file, or after it, and corrects its position and the ones of the file.
fn insert_list(file: &[u8], list: &[u8], is_after_index: bool) -> Vec<u8> {
    const CUES: [u8; 4] = [0x1C, 0x53, 0xBB, 0x6B];
    const SEGMENT: [u8; 4] = [0x18, 0x53, 0x80, 0x67];

    let find = |bytes: [u8; 4]| file.windows(4).position(|window| window == bytes).unwrap();
    let start = find(SEGMENT) + 12;
    let cues = file.windows(4).rposition(|window| window == CUES).unwrap();
    let place = if is_after_index { file.len() } else { cues };
    let mut list = list.to_vec();
    list[23..31].copy_from_slice(&((place - start) as u64).to_be_bytes());
    let mut changed = [&file[..place], &list, &file[place..]].concat();
    let size = (changed.len() - start) as u64 | 1 << 56;
    changed[start - 8..start].copy_from_slice(&size.to_be_bytes());
    if !is_after_index {
        // The seek head has the ID of the index, then its position: an ID of two bytes, a size and the value.
        let entry = find(CUES) + 4;
        assert_eq!(file[entry..entry + 2], [0x53, 0xAC]);
        let len = usize::from(file[entry + 2] & 0x7F);
        let position = (cues + list.len() - start) as u64;
        changed[entry + 3..][..len].copy_from_slice(&position.to_be_bytes()[8 - len..]);
    }
    changed
}

#[test]
fn false_lists_are_found_where_the_reader_looks() {
    for is_encrypted in [false, true] {
        let file = recording(is_encrypted);
        let range = open(&file).event_list_range().unwrap().unwrap();
        let list = &file[usize::try_from(range.start).unwrap()..usize::try_from(range.end).unwrap()];
        let mut false_list = list.to_vec();
        // In the data of the last event.
        let index = false_list.len() - 25;
        false_list[index] ^= 1;

        let encryption = is_encrypted.then(|| Encryption::new(KEY_ID));
        let clear = header(encryption.as_ref());
        let mut signed = clear.clone();
        signed.add_track(Track::signatures()).unwrap();
        for (header, is_after_index) in [(&clear, false), (&clear, true), (&signed, false), (&signed, true)] {
            let right = insert_list(&write(header), list, is_after_index);
            assert_eq!(listed(&right), listed(&file));
            assert_eq!(check(&right), EventListCheck::Right);
            let wrong = insert_list(&write(header), &false_list, is_after_index);
            assert!(open(&wrong).event_list_range().unwrap().is_some());
            assert_eq!(check(&wrong), EventListCheck::Wrong);
        }
    }
}

#[test]
fn only_finished_files_with_events_have_a_list() {
    let mut header = header(None);
    let without = write(&header);
    assert_not_listed(&without, "a file without a list");
    header.has_event_list = true;

    let mut live = Muxer::new_live(Cursor::new(Vec::new()), header.clone()).unwrap();
    write_all(&mut live, &header).unwrap();
    assert_not_listed(&live.finalize().unwrap().into_inner(), "a live stream");

    let mut unfinished = Muxer::new_seekable(Cursor::new(Vec::new()), header.clone()).unwrap();
    write_all(&mut unfinished, &header).unwrap();
    assert_not_listed(unfinished.get_mut().get_ref(), "an unfinished file");

    // The end of the list is missing.
    let file = recording(false);
    let end = open(&file).event_list_range().unwrap().unwrap().end;
    assert_eq!(listed(&file[..usize::try_from(end).unwrap() - 1]), None);
}

/// Writes a picture and the texts of the given tracks.
fn with_texts(mut header: SegmentHeader, tracks: &[usize], additions: &[BlockAddition], data: &[u8]) -> Vec<u8> {
    header.has_event_list = true;
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header.clone()).unwrap();
    let mut write = |index, data: &[u8], additions| {
        let mut packet = Packet::new(Frame {
            track: header.track_number(index).unwrap(),
            timestamp_ns: 0,
            is_keyframe: true,
            discard_padding_ns: None,
            data,
        });
        packet.additions = additions;
        muxer.write_packet(packet).unwrap();
    };
    write(0, b"\x10\0\0\x9D\x01\x2A\x80\x02\xE0\x01", &[]);
    for index in tracks {
        write(*index, data, additions);
    }
    muxer.finalize().unwrap().into_inner()
}

#[test]
fn files_that_cannot_have_a_list_stay_the_same() {
    let text = b"\n\na text";
    let same = |header: &SegmentHeader, tracks: &[usize], additions: &[BlockAddition], name: &str| {
        let file = with_texts(header.clone(), tracks, additions, text);
        assert_not_listed(&file, name);
    };
    let one = header(None);
    assert_listed(&with_texts(one.clone(), &[2], &[], text), 1, "an event");
    let mut with_list = one.clone();
    with_list.has_event_list = true;
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), with_list).unwrap();
    for index in [0, 2] {
        let frame = Frame {
            track: one.track_number(index).unwrap(),
            timestamp_ns: 0,
            is_keyframe: true,
            discard_padding_ns: Some(1000).filter(|_| index == 2),
            data: text,
        };
        muxer.write_packet(Packet::new(frame)).unwrap();
    }
    assert_not_listed(&muxer.finalize().unwrap().into_inner(), "an event with a padding");
    same(&one, &[], &[], "no event");
    let mut two = one.clone();
    two.add_track(Track::text(TextKind::Metadata)).unwrap();
    same(&two, &[2, 3], &[], "two tracks of events");
    let mut subtitles = one.clone();
    subtitles.tracks.pop();
    subtitles.add_track(Track::text(TextKind::Subtitles)).unwrap();
    same(&subtitles, &[2], &[], "subtitles");
    let addition = BlockAddition {
        id: 1,
        data: b"more".to_vec(),
    };
    same(&one, &[2], &[addition], "an event with more data");
    let mut signed = one;
    signed.add_track(Track::signatures()).unwrap();
    assert_listed(&with_texts(signed, &[2], &[], text), 1, "a file for signatures");
}

#[test]
fn a_list_that_would_be_too_large_is_left_out() {
    let data = vec![b'a'; 5 << 20];
    assert_listed(&with_texts(header(None), &[2; 6], &[], &data), 6, "30 MiB");
    assert_not_listed(&with_texts(header(None), &[2; 7], &[], &data), "35 MiB");
}

#[test]
fn copies_have_a_list_of_what_they_have() {
    for is_encrypted in [false, true] {
        let with_list = recording(is_encrypted);
        let encryption = is_encrypted.then(|| Encryption::new(KEY_ID));
        // Also when the original has none, or a wrong one.
        let without_list = write(&header(encryption.as_ref()));
        let mut wrong_list = with_list.clone();
        let end = open(&with_list).event_list_range().unwrap().unwrap().end;
        wrong_list[usize::try_from(end).unwrap() - 25] ^= 1;
        assert_eq!(check(&wrong_list), EventListCheck::Wrong);

        for file in [with_list, without_list, wrong_list] {
            let output = || Cursor::new(Vec::new());
            let copy = Recording::parse_with(Cursor::new(&file), keep_all()).unwrap();
            let copy = copy.remux(output()).unwrap().into_inner();
            assert_listed(&copy, 5, "a copy");
            let old_copy = Recording::parse(Cursor::new(&file)).unwrap();
            assert_eq!(
                check(old_copy.remux(output()).unwrap().get_ref()),
                EventListCheck::Missing
            );

            let (part, _) = cut(&mut open(&file), 400 * MS, Some(900 * MS), output()).unwrap();
            assert_listed(part.get_ref(), 2, "a part");
            let mut inputs = [open(&file), open(&file), open(part.get_ref())];
            let (joined, _) = join(&mut inputs, output()).unwrap();
            assert_listed(joined.get_ref(), 12, "joined files");

            let mut files = 0;
            let limits = SplitLimits {
                max_duration_ns: Some(400 * MS),
                max_size: None,
            };
            let directory = std::env::temp_dir().join(format!("xmf-webm-list-{}", std::process::id()));
            std::fs::create_dir_all(&directory).unwrap();
            let create = |number: usize| {
                files = number;
                let mut options = std::fs::OpenOptions::new();
                let options = options.create(true).truncate(true).read(true).write(true);
                let file = options.open(directory.join(number.to_string()));
                Ok(file.unwrap())
            };
            split(&mut open(&file), limits, create).unwrap();
            assert_eq!(files, 3);
            for (number, count) in [(1, 2), (2, 1), (3, 2)] {
                let file = std::fs::read(directory.join(number.to_string())).unwrap();
                assert_listed(&file, count, "a split file");
            }
            std::fs::remove_dir_all(&directory).unwrap();

            let (copy, _) = Recovery::new(Cursor::new(&file)).unwrap().repair(output()).unwrap();
            assert_listed(copy.get_ref(), 5, "a repaired file");
            if !is_encrypted {
                let (copy, _) = shorten(&mut open(&file), output(), 100 * MS, |_, _| false).unwrap();
                assert_listed(copy.get_ref(), 5, "a shorter file");
                let (copy, _) = convert_to_webm(&mut open(&file), output(), UnsupportedTracks::Refuse).unwrap();
                assert_listed(copy.get_ref(), 5, "a converted file");
                let copy = change_key(&file, Some(KEY_ID));
                assert_listed(&copy, 5, "an encrypted copy");
                assert!(!copy.windows(6).any(|bytes| bytes == b"secret"));
            } else {
                assert_listed(&change_key(&file, None), 5, "a decrypted copy");
                let mut recording = Recording::parse_with(Cursor::new(&file), keep_all()).unwrap();
                recording.add_cipher(KEY_ID, TestCipher(KEY));
                recording.encrypt(Encryption::new(OTHER_ID), TestCipher(KEY), 1 << 40);
                let copy = recording.remux(output()).unwrap().into_inner();
                assert_listed(&copy, 5, "a copy with another key");
            }
        }
    }
}

#[test]
fn a_repaired_recording_gets_its_list() {
    let mut header = header(None);
    header.has_event_list = true;
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header.clone()).unwrap();
    write_all(&mut muxer, &header).unwrap();
    let file = muxer.get_mut().get_ref().clone();
    let mut recovery = Recovery::new(Cursor::new(&file)).unwrap();
    let (copy, _) = recovery.repair(Cursor::new(Vec::new())).unwrap();
    assert_listed(copy.get_ref(), 5, "a recording that was cut short");
}

#[test]
fn every_change_of_the_list_is_found() {
    for is_encrypted in [false, true] {
        let file = recording(is_encrypted);
        let expected = listed(&file).unwrap();
        let range = open(&file).event_list_range().unwrap().unwrap();
        for index in usize::try_from(range.start).unwrap()..usize::try_from(range.end).unwrap() {
            for bit in 0..8 {
                let mut damaged = file.clone();
                damaged[index] ^= 1 << bit;
                assert_eq!(check(&damaged), EventListCheck::Wrong, "bit {bit} of byte {index}");
                // The reader only finds what it can check at once.
                let mut reader = open(&damaged);
                if let Some(mut list) = reader.event_list().unwrap() {
                    let mut count = 0;
                    while !matches!(reader.next_event(&mut list), Ok(None)) {
                        count += 1;
                    }
                    assert!(count <= expected.len() + 1);
                }
            }
        }
    }
}

#[test]
fn a_change_of_the_events_is_found() {
    let file = recording(false);
    let text = b"secret event 14";
    let index = file.windows(text.len()).position(|bytes| bytes == text).unwrap();
    let mut changed = file.clone();
    changed[index] = b'S';
    assert_eq!(check(&changed), EventListCheck::Wrong);

    // The list of another file, or two lists.
    let range = open(&file).event_list_range().unwrap().unwrap();
    let range = usize::try_from(range.start).unwrap()..usize::try_from(range.end).unwrap();
    let without_index = write(&{
        let mut header = header(None);
        header.has_event_list = true;
        header.has_only_keyframe_cues = true;
        header.cues_room = Some(1000);
        header
    });
    let size_offset = without_index
        .windows(4)
        .position(|bytes| bytes == [0x18, 0x53, 0x80, 0x67])
        .unwrap()
        + 4;
    let mut twice = without_index;
    twice.extend_from_slice(&file[range]);
    let size = (twice.len() - size_offset - 8) as u64 | 1 << 56;
    twice[size_offset..][..8].copy_from_slice(&size.to_be_bytes());
    assert_eq!(check(&twice), EventListCheck::Wrong);
    // It is not where it says.
    assert_eq!(listed(&twice), None);
}

#[test]
fn a_frame_can_end_like_a_list() {
    // As when the wrong size of a damaged frame goes over the end of an old list. It is the last thing before the index, then the last
    // thing of the file.
    let data = [&[0x55; 20], MARK].concat();
    for cues_room in [None, Some(1000)] {
        for has_events in [false, true] {
            let mut header = header(None);
            header.cues_room = cues_room;
            header.has_only_keyframe_cues = true;
            header.has_event_list = true;
            if !has_events {
                header
                    .tracks
                    .retain(|track| track.codec_id != xmf_webm::CodecId::WebVtt(TextKind::Metadata));
            }
            let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header.clone()).unwrap();
            let track = header.track_number(0).unwrap();
            let frame = Frame {
                track,
                timestamp_ns: 0,
                is_keyframe: true,
                discard_padding_ns: None,
                data: &data,
            };
            muxer.write_frame(frame).unwrap();
            let file = muxer.finalize().unwrap().into_inner();
            assert_eq!(listed(&file), None);
            assert_eq!(check(&file), EventListCheck::Missing, "{cues_room:?} {has_events}");

            // What follows the damage is not known, so such a mark can be the end of a list.
            let position = file
                .windows(4)
                .rposition(|bytes| bytes == [0x1F, 0x43, 0xB6, 0x75])
                .unwrap();
            let mut damaged = file;
            damaged[position + 12..][..4].fill(0);
            assert_eq!(check(&damaged), EventListCheck::Wrong, "{cues_room:?} {has_events}");
        }
    }
}
