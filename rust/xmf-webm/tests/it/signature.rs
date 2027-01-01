//! Tests of signed files. The real algorithms are not in this crate: these tests use simple ones.

#![allow(clippy::unwrap_used)] // A panic is how a test fails.

use std::io::{Cursor, Write};
use std::ops::Range;

use xmf_webm::{
    check_signatures, convert_to_webm, copy_header, cut, join, left_out_of_webm, shorten, split, Chapter, CodecId,
    CopyWriter, Dimensions, Encryption, Frame, FrameHasher, FrameSigner, MuxError, Muxer, Packet, ParseError, Reader,
    Recording, Recovery, RemuxError, RemuxOptions, SegmentHeader, SignatureCheck, SignatureResult, SignatureVerifier,
    SplitLimits, Tag, TextCue, TextKind, Track, TrackNumber, UnsupportedTracks,
};

use crate::encryption::{TestCipher, KEY_ID};

const SECOND: u64 = 1_000_000_000;

/// Signs without a secret, which is enough here.
struct TestKey(u64);

impl TestKey {
    fn hash(data: &[u8], mut state: u64) -> u64 {
        for byte in data {
            state = (state ^ u64::from(*byte))
                .wrapping_mul(0x0100_0000_01B3)
                .rotate_left(23);
        }
        state
    }
}

impl FrameHasher for TestKey {
    fn sha256(&self, data: &[u8]) -> [u8; 32] {
        let mut hash = [0; 32];
        for (index, bytes) in (1..).zip(hash.chunks_mut(8)) {
            bytes.copy_from_slice(&Self::hash(data, index).to_be_bytes());
        }
        hash
    }
}

impl FrameSigner for TestKey {
    fn algorithm(&self) -> &str {
        "test"
    }

    fn sign(&self, message: &[u8]) -> Option<Vec<u8>> {
        Some(Self::hash(message, self.0).to_be_bytes().to_vec())
    }
}

impl SignatureVerifier for TestKey {
    fn verify(&self, algorithm: &str, message: &[u8], signature: &[u8]) -> bool {
        algorithm == "test" && self.sign(message).is_some_and(|right| right == signature)
    }
}

const KEY: TestKey = TestKey(7);

/// A video, sound, events and signatures.
fn header(is_encrypted: bool) -> SegmentHeader {
    let mut header = SegmentHeader::new("test");
    header.title = Some(b"title".to_vec());
    header.date_utc_ns = Some(1_234_567_890);
    header.has_sorted_blocks = true;
    header.has_event_list = true;
    // Copies leave the second one out, except a repaired one.
    header.tags.push(Tag::new("USER", "someone"));
    header.tags.push(Tag::new("DURATION", "long"));
    header.chapters.push(Chapter::new(0, "start"));
    for mut track in [
        Track::video(CodecId::Vp8, Dimensions::new(640, 480)),
        Track::audio(CodecId::Opus, 48_000.0, 2),
        Track::text(TextKind::Metadata),
    ] {
        track.encryption = is_encrypted.then(|| Encryption::new(KEY_ID));
        header.add_track(track).unwrap();
    }
    header.add_track(Track::signatures()).unwrap();
    header
}

fn frame(track: TrackNumber, timestamp_ns: u64, is_keyframe: bool, data: &[u8]) -> Frame<'_> {
    Frame {
        track,
        timestamp_ns,
        is_keyframe,
        discard_padding_ns: None,
        data,
    }
}

/// Writes `count` pictures, one every half second, with sound that is a little late and some events.
fn write_frames<W: Write>(muxer: &mut Muxer<W>, header: &SegmentHeader, count: u64) {
    let [video, audio, events] = [0, 1, 2].map(|index| header.track_number(index).unwrap());
    for index in 0..count {
        let time_ns = index * SECOND / 2;
        let is_keyframe = index % 8 == 0;
        let start: &[u8] = if is_keyframe {
            b"\x10\0\0\x9D\x01\x2A\x80\x02\xE0\x01"
        } else {
            b"\x11"
        };
        let picture = [start, format!("picture {index}").as_bytes()].concat();
        muxer.write_frame(frame(video, time_ns, is_keyframe, &picture)).unwrap();
        // In the same millisecond as the picture, but later. A copy can change their order.
        for (part, delay_ns) in [(0, 300_000), (1, 250_000_000)] {
            let sound = format!("sound {index}.{part}");
            muxer
                .write_frame(frame(audio, time_ns + delay_ns, true, sound.as_bytes()))
                .unwrap();
        }
        if index % 5 == 0 {
            let text = format!("event {index}");
            let cue = TextCue::new(&text);
            muxer
                .write_text(events, time_ns + 260_000_000, Some(SECOND), &cue)
                .unwrap();
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Seekable,
    CuesFirst,
    Live,
    Encrypted,
}

const KINDS: [Kind; 4] = [Kind::Seekable, Kind::CuesFirst, Kind::Live, Kind::Encrypted];

/// Returns a recording of 23 seconds, or what there is of it when it is interrupted.
fn recording(kind: Kind, is_finished: bool) -> Vec<u8> {
    let mut header = header(kind == Kind::Encrypted);
    if kind == Kind::CuesFirst {
        header.cues_room = Some(1000);
    }
    let output = Cursor::new(Vec::new());
    let mut muxer = match kind {
        Kind::Live => Muxer::new_live(output, header.clone()),
        _ => Muxer::new_seekable(output, header.clone()),
    }
    .unwrap();
    if kind == Kind::Encrypted {
        muxer.set_cipher(TestCipher(3), 5).unwrap();
    }
    muxer.set_signer(KEY).unwrap();
    write_frames(&mut muxer, &header, 46);
    if is_finished {
        muxer.set_end(23 * SECOND);
        muxer.finalize().unwrap().into_inner()
    } else {
        muxer.get_mut().get_ref().clone()
    }
}

fn check(file: &[u8]) -> (SignatureResult, u64) {
    let SignatureCheck { result, proven_ns, .. } = check_signatures(Cursor::new(file), &KEY).unwrap();
    (result, proven_ns)
}

type Read = (u8, u64, bool, Option<u64>, Vec<u8>);

/// Reads all the frames, without the signatures.
fn read(file: &[u8]) -> Result<(SegmentHeader, Vec<Read>), ParseError> {
    let mut reader = Reader::new(Cursor::new(file))?;
    reader.add_cipher(KEY_ID, TestCipher(3));
    let header = reader.header().clone();
    let mut frames = Vec::new();
    while let Some(packet) = reader.next_frame()? {
        let frame = packet.frame;
        if !header.track(frame.track).unwrap().is_signatures() {
            frames.push((
                frame.track.get(),
                frame.timestamp_ns,
                frame.is_keyframe,
                packet.duration_ns,
                frame.data.to_vec(),
            ));
        }
    }
    Ok((header, frames))
}

/// Returns the events of the list at the end, as [`read`] does.
fn read_list(file: &[u8]) -> Option<Vec<Read>> {
    let mut reader = Reader::new(Cursor::new(file)).unwrap();
    reader.add_cipher(KEY_ID, TestCipher(3));
    let mut list = reader.event_list().unwrap()?;
    let mut events = Vec::new();
    while let Some(packet) = reader.next_event(&mut list).unwrap() {
        let frame = packet.frame;
        events.push((
            frame.track.get(),
            frame.timestamp_ns,
            frame.is_keyframe,
            packet.duration_ns,
            frame.data.to_vec(),
        ));
    }
    Some(events)
}

/// Checks that the list, if there is one, has the events that are in `frames`.
fn assert_list_is_right(file: &[u8], frames: &[Read], context: &str) {
    if let Some(list) = read_list(file) {
        assert!(list.iter().eq(frames.iter().filter(|frame| frame.0 == 3)), "{context}");
    }
}

fn signature_texts(file: &[u8]) -> Vec<(u64, String)> {
    let mut reader = Reader::new(Cursor::new(file)).unwrap();
    let last = reader.header().tracks.len() - 1;
    assert!(reader.header().tracks[last].is_signatures());
    for index in 0..last {
        let track = reader.header().track_number(index).unwrap();
        reader.set_track_enabled(track, false);
    }
    let mut texts = Vec::new();
    while let Some(packet) = reader.next_frame().unwrap() {
        let cue = TextCue::parse(packet.frame.data).unwrap();
        texts.push((packet.frame.timestamp_ns, cue.text.to_owned()));
    }
    texts
}

fn repair(file: &[u8]) -> Vec<u8> {
    let mut recovery = Recovery::new(Cursor::new(file)).unwrap();
    recovery.repair(Cursor::new(Vec::new())).unwrap().0.into_inner()
}

#[test]
fn a_recording_is_right_as_it_was_written() {
    for kind in KINDS {
        let file = recording(kind, true);
        assert_eq!(check(&file), (SignatureResult::Complete, 23 * SECOND), "{kind:?}");
        let texts = signature_texts(&file);
        let starts = [
            (
                10_000,
                "version=1 algorithm=test time=10000000000 end=0 frames=21,40,4 signature=",
            ),
            (
                20_000,
                "version=1 algorithm=test time=20000000000 end=0 frames=41,80,8 signature=",
            ),
            (
                22_760,
                "version=1 algorithm=test time=23000000000 end=1 frames=46,92,10 signature=",
            ),
        ];
        assert_eq!(texts.len(), starts.len(), "{kind:?}: {texts:?}");
        for ((time_ns, text), (right_ms, start)) in texts.iter().zip(starts) {
            assert!(text.starts_with(start), "{kind:?}: {texts:?}");
            assert_eq!(*time_ns, right_ms * 1_000_000, "{kind:?}: {texts:?}");
        }
        // Media Source needs this order.
        let mut reader = Reader::new(Cursor::new(&file)).unwrap();
        reader.add_cipher(KEY_ID, TestCipher(3));
        let mut last_ns = 0;
        while let Some(packet) = reader.next_frame().unwrap() {
            assert!(packet.frame.timestamp_ns >= last_ns);
            last_ns = packet.frame.timestamp_ns;
        }
    }
}

#[test]
fn another_key_proves_nothing() {
    let file = recording(Kind::Seekable, true);
    let result = check_signatures(Cursor::new(&file), &TestKey(8)).unwrap();
    assert_eq!((result.result, result.proven_ns), (SignatureResult::Changed, 0));
}

#[test]
fn files_without_signatures_are_told_apart() {
    let mut header = header(false);
    header.tracks.pop();
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header.clone()).unwrap();
    write_frames(&mut muxer, &header, 30);
    let file = muxer.finalize().unwrap().into_inner();
    assert_eq!(check(&file), (SignatureResult::NotSigned, 0));
}

/// Whatever byte is changed, the check fails, or nothing that matters is different.
#[test]
fn every_changed_byte_is_found() {
    for kind in KINDS {
        let file = recording(kind, true);
        let (mut right_header, right_frames) = read(&file).unwrap();
        let mut harmless = 0;
        // All the bits, and all the bytes of each kind, would take a long time.
        let step = if kind == Kind::Seekable { 1 } else { 5 };
        for index in (0..file.len()).step_by(step) {
            let bit = 1 << (index % 8);
            let mut changed = file.clone();
            changed[index] ^= bit;
            let Ok(SignatureCheck { result, proven_ns, .. }) = check_signatures(Cursor::new(&changed), &KEY) else {
                continue;
            };
            if result == SignatureResult::Changed {
                continue;
            }
            let context = format!("{kind:?}, byte {index}, bit {bit}: {result:?} until {proven_ns}");
            if result == SignatureResult::NotSigned {
                // The kind or the name of the track.
                let header = Reader::new(Cursor::new(&changed)).unwrap().header().clone();
                assert!(!header.tracks.last().unwrap().is_signatures(), "{context}");
                continue;
            }
            let (mut header, frames) = read(&changed).unwrap();
            let is_proven = |frame: &&Read| result == SignatureResult::Complete || frame.1 < proven_ns;
            assert!(
                frames
                    .iter()
                    .filter(is_proven)
                    .eq(right_frames.iter().filter(is_proven)),
                "{context}"
            );
            for header in [&mut header, &mut right_header] {
                header.muxing_app.clear();
                header.writing_app.clear();
            }
            assert_eq!(header, right_header, "{context}");
            assert_list_is_right(&changed, &frames, &context);
            harmless += 1;
        }
        // The names of the programs, the duration, and empty room, above all.
        assert!(harmless < 1300, "{kind:?}: {harmless}");
    }
}

/// What is there of an interrupted recording is proven up to the last signature, and never said to be complete or changed.
#[test]
fn the_end_can_be_missing() {
    for kind in KINDS {
        for file in [recording(kind, false), recording(kind, true)] {
            let (_, right_frames) = read(&file).unwrap();
            let mut last_ns = 0;
            for len in (0..file.len()).step_by(3) {
                let context = format!("{kind:?}, {len} of {}", file.len());
                let Ok(check) = check_signatures(Cursor::new(&file[..len]), &KEY) else {
                    assert_eq!(last_ns, 0, "{context}");
                    continue;
                };
                match check.result {
                    SignatureResult::NotSigned => assert_eq!((last_ns, check.proven_ns), (0, 0), "{context}"),
                    SignatureResult::EndMissing => {
                        assert!(check.proven_ns >= last_ns, "{context}");
                        last_ns = check.proven_ns;
                        let Ok((_, frames)) = read(&file[..len]) else {
                            panic!("{context}")
                        };
                        let is_proven = |frame: &&Read| frame.1 < last_ns;
                        let right_frames = right_frames.iter().filter(is_proven);
                        assert!(frames.iter().filter(is_proven).eq(right_frames), "{context}");
                    }
                    // Only what is after the frames is missing.
                    SignatureResult::Complete => {
                        assert!(len > file.len() - 500, "{context}");
                        assert_list_is_right(&file[..len], &right_frames, &context);
                        last_ns = check.proven_ns;
                    }
                    SignatureResult::Changed => panic!("{context}"),
                }
            }
            assert!(last_ns >= 20 * SECOND, "{kind:?}: {last_ns}");
        }
    }
}

#[test]
fn a_repaired_file_is_still_proven() {
    for kind in KINDS {
        let file = recording(kind, true);
        assert_eq!(check(&repair(&file)), check(&file), "{kind:?}");
        // Twice does not change more than once.
        assert_eq!(repair(&repair(&file)), repair(&file), "{kind:?}");

        for file in [
            &recording(kind, false)[..],
            &file[..file.len() * 9 / 10],
            &file[..file.len() * 2 / 3],
        ] {
            let expected = check(file);
            assert_eq!(expected.0, SignatureResult::EndMissing, "{kind:?}");
            let repaired = repair(file);
            assert_eq!(check(&repaired), expected, "{kind:?}");
            // The repair makes the list, but no signature.
            assert_list_is_right(&repaired, &read(&repaired).unwrap().1, "a repaired file");
            assert!(read_list(&repaired).is_some(), "{kind:?}");
        }
    }
}

/// Damage in the middle ends the proof, before and after a repair.
#[test]
fn a_repair_does_not_hide_what_is_lost() {
    let mut file = recording(Kind::Seekable, true);
    let text = b"picture 27";
    let position = file.windows(text.len()).position(|bytes| bytes == text).unwrap();
    file[position - 12..position + 5].fill(0);
    let expected = (SignatureResult::Changed, 10 * SECOND);
    assert_eq!(check(&file).0, expected.0);
    assert_eq!(check(&repair(&file)), expected);
}

/// Copies a file with its signatures, after `change` of the frames.
fn copy_with(file: &[u8], mut change: impl FnMut(&mut Vec<Read>)) -> Vec<u8> {
    let mut reader = Reader::new(Cursor::new(file)).unwrap();
    let header = reader.header().clone();
    let mut frames = Vec::new();
    while let Some(packet) = reader.next_frame().unwrap() {
        let frame = packet.frame;
        frames.push((
            frame.track.get(),
            frame.timestamp_ns,
            frame.is_keyframe,
            packet.duration_ns,
            frame.data.to_vec(),
        ));
    }
    change(&mut frames);
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header.clone()).unwrap();
    for (track, timestamp_ns, is_keyframe, duration_ns, data) in &frames {
        let mut packet = Packet::new(Frame {
            track: header.track_number(usize::from(*track) - 1).unwrap(),
            timestamp_ns: *timestamp_ns,
            is_keyframe: *is_keyframe,
            discard_padding_ns: None,
            data,
        });
        packet.duration_ns = *duration_ns;
        muxer.write_packet(packet).unwrap();
    }
    muxer.finalize().unwrap().into_inner()
}

#[test]
fn changed_frames_are_found() {
    let file = recording(Kind::Seekable, true);
    let complete = (SignatureResult::Complete, 23 * SECOND);
    assert_eq!(check(&copy_with(&file, |_| {})), complete);

    // Another time or duration of a signature would make the recording seem longer.
    for (time_ns, duration_ns) in [(40 * SECOND, 1_000_000), (22_760_000_000, 9 * SECOND)] {
        let result = copy_with(&file, |frames| {
            let signature = frames.last_mut().unwrap();
            (signature.1, signature.3) = (time_ns, Some(duration_ns));
        });
        assert_eq!(check(&result), (SignatureResult::Changed, 0));
    }

    let find = |frames: &[Read], text: &str| {
        let text = text.as_bytes();
        frames.iter().position(|frame| frame.4.ends_with(text)).unwrap()
    };
    let changed = (SignatureResult::Changed, 10 * SECOND);
    // Another picture, a time, a keyframe, a duration, without a frame, with one more, and two that are swapped.
    let result = copy_with(&file, |frames| {
        frames
            .iter_mut()
            .find(|frame| frame.4.ends_with(b"picture 27"))
            .unwrap()
            .4[3] ^= 1
    });
    assert_eq!(check(&result), changed);
    let result = copy_with(&file, |frames| {
        let index = find(frames, "sound 27.1");
        frames[index].1 += 1_000_000;
    });
    assert_eq!(check(&result), changed);
    let result = copy_with(&file, |frames| {
        let index = find(frames, "event 25");
        frames[index].3 = Some(SECOND * 2);
    });
    assert_eq!(check(&result), changed);
    let result = copy_with(&file, |frames| {
        frames.remove(find(frames, "event 25"));
    });
    assert_eq!(check(&result), changed);
    let result = copy_with(&file, |frames| {
        let index = find(frames, "event 25");
        frames.insert(index, frames[index].clone());
    });
    assert_eq!(check(&result), changed);
    let result = copy_with(&file, |frames| {
        let [first, second] = ["sound 27.0", "sound 27.1"].map(|text| find(frames, text));
        let data = frames[first].4.clone();
        frames[first].4 = std::mem::replace(&mut frames[second].4, data);
    });
    assert_eq!(check(&result), changed);
    // Before the first signature, nothing is proven.
    let result = copy_with(&file, |frames| {
        frames.remove(find(frames, "sound 3.1"));
    });
    assert_eq!(check(&result), (SignatureResult::Changed, 0));
    // After the end.
    let result = copy_with(&file, |frames| {
        frames.push((2, 23 * SECOND, true, None, b"sound".to_vec()));
    });
    assert_eq!(check(&result), (SignatureResult::Changed, 23 * SECOND));
    // Without the last signature, the end is missing. A signature less in the middle changes nothing.
    let result = copy_with(&file, |frames| {
        frames.pop();
    });
    assert_eq!(check(&result), (SignatureResult::EndMissing, 20 * SECOND));
    let result = copy_with(&file, |frames| {
        let index = frames.iter().position(|frame| frame.0 == 4).unwrap();
        frames.remove(index);
    });
    assert_eq!(check(&result), complete);
}

/// Someone who removes the end can add frames that seem to be from before the last signature.
#[test]
fn late_frames_are_not_proven() {
    // A cluster at 5 s, with one event.
    let block = [&[0xA3, 0x89, 0x83, 0, 0, 0x80][..], b"\n\nnew"].concat();
    let cluster = [&[0xE7, 0x82, 0x13, 0x88][..], &block].concat();
    let cluster = [
        &[0x1F, 0x43, 0xB6, 0x75, 0x80 | u8::try_from(cluster.len()).unwrap()][..],
        &cluster,
    ]
    .concat();
    for kind in [Kind::Seekable, Kind::Live] {
        let file = recording(kind, true);
        let (_, text) = signature_texts(&file).swap_remove(1);
        let start = file.windows(text.len()).position(|bytes| bytes == text.as_bytes());
        // The duration of the block comes after its text.
        let end = start.unwrap() + text.len() + 3;
        assert_eq!(check(&file[..end]), (SignatureResult::EndMissing, 20 * SECOND));
        let longer = [&file[..end], &cluster].concat();
        // The size of the last cluster is known in one of the files, so that the new one seems to be in it.
        let expected = match kind {
            Kind::Live => (SignatureResult::EndMissing, 5 * SECOND),
            _ => (SignatureResult::Changed, 20 * SECOND),
        };
        assert_eq!(check(&longer), expected, "{kind:?}");
    }
}

/// Players could show what is hidden in these places.
/// Matroska files can have pictures that come after later ones.
#[test]
fn pictures_in_the_order_of_decoding_can_be_signed() {
    let mut header = SegmentHeader::new("test");
    let codec = CodecId::Other(b"V_MPEG4/ISO/AVC".to_vec());
    let video = header
        .add_track(Track::video(codec, Dimensions::new(640, 480)))
        .unwrap();
    header.add_track(Track::signatures()).unwrap();
    let write = |times: &[u64]| {
        let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header.clone()).unwrap();
        muxer.set_signer(KEY).unwrap();
        for (index, time) in times.iter().enumerate() {
            let data = format!("picture {time}");
            let frame = frame(video, time * SECOND / 2, index % 8 == 0, data.as_bytes());
            muxer.write_frame(frame).unwrap();
        }
        muxer.finalize().unwrap().into_inner()
    };
    let times: Vec<_> = (0..10)
        .flat_map(|group| [4, 2, 1, 3].map(|time| 4 * group + time))
        .collect();
    let file = write(&times);
    let (result, _) = check(&file);
    assert_eq!(result, SignatureResult::Complete);
    // In another place, with another time, or without one.
    for change in 0..3 {
        let copy = copy_with(&file, |frames| match change {
            0 => frames.swap(9, 10),
            1 => frames[9].1 += SECOND / 2,
            _ => drop(frames.remove(9)),
        });
        assert_ne!(check(&copy).0, SignatureResult::Complete, "change {change}");
    }
}

#[test]
fn hidden_parts_are_refused() {
    let file = recording(Kind::Seekable, true);
    let hidden = recording(Kind::Live, true);
    // Another file at the end.
    let result = check(&[&file[..], &hidden].concat());
    assert_eq!(result, (SignatureResult::Changed, 23 * SECOND));
    // The same after a file that is cut short, in an element that looks incomplete.
    let live = recording(Kind::Live, false);
    let cut_short = [&live[..], &[0xEC, 0x01, 0, 0, 0x7F, 0, 0, 0, 0], &hidden].concat();
    assert_eq!(check(&live).0, SignatureResult::EndMissing);
    assert_eq!(check(&cut_short).0, SignatureResult::Changed);

    // An empty element with a cluster, where the index leads.
    let mut file = recording(Kind::CuesFirst, true);
    assert_eq!(check(&file).0, SignatureResult::Complete);
    // The position of the second cluster in the cues, on two bytes.
    // The first ones are in the seek head.
    let cues = file
        .windows(4)
        .rposition(|bytes| bytes == [0x1C, 0x53, 0xBB, 0x6B])
        .unwrap();
    let position = cues + file[cues..].windows(2).position(|bytes| bytes == [0xF1, 0x82]).unwrap() + 3;
    file[position] ^= 1;
    assert_eq!(check(&file), (SignatureResult::Changed, 0));
}

fn position_of(file: &[u8], id: [u8; 4]) -> usize {
    file.windows(4).position(|bytes| bytes == id).unwrap()
}

const SEGMENT: [u8; 4] = [0x18, 0x53, 0x80, 0x67];
const CUES: [u8; 4] = [0x1C, 0x53, 0xBB, 0x6B];

/// Sizes of what a list has before and after its events.
const LIST_ENDS: (usize, usize) = (32, 21);

/// Where the list of a file is.
fn list_range(file: &[u8]) -> Range<usize> {
    let range = Reader::new(Cursor::new(file)).unwrap().event_list_range().unwrap();
    let range = range.expect("a list");
    usize::try_from(range.start).unwrap()..usize::try_from(range.end).unwrap()
}

/// Puts other bytes instead of the list, and corrects the size of the segment and where the seek head says that the index is.
fn replace_list(file: &[u8], list: &[u8]) -> Vec<u8> {
    let range = list_range(file);
    let mut changed = [&file[..range.start], list, &file[range.end..]].concat();
    let start = position_of(file, SEGMENT) + 12;
    let size = (changed.len() - start) as u64 | 1 << 56;
    changed[start - 8..start].copy_from_slice(&size.to_be_bytes());
    if range.end < file.len() {
        move_index(&mut changed, range.start + list.len() - start);
    }
    changed
}

/// Changes where the seek head says that the index is.
fn move_index(file: &mut [u8], position: usize) {
    // The ID of the index, the one of the position, its size, and the position.
    let entry = position_of(file, CUES) + 4;
    assert_eq!(file[entry..entry + 2], [0x53, 0xAC]);
    let len = usize::from(file[entry + 2] & 0x7F);
    file[entry + 3..][..len].copy_from_slice(&(position as u64).to_be_bytes()[8 - len..]);
}

/// Returns the bytes of each event of a list. These ones have a time that takes up to two bytes.
fn split_events(list: &[u8]) -> Vec<Vec<u8>> {
    let mut rest = &list[LIST_ENDS.0..list.len() - LIST_ENDS.1];
    let mut events = Vec::new();
    while !rest.is_empty() {
        let mut position = 0;
        let mut len = 0;
        // The time, the duration and the size.
        for _ in 0..3 {
            len = 0;
            for shift in (0..).step_by(7) {
                let byte = rest[position];
                position += 1;
                len |= usize::from(byte & 0x7F) << shift;
                if byte & 0x80 == 0 {
                    break;
                }
            }
        }
        let (event, others) = rest.split_at(position + (len >> 1));
        events.push(event.to_vec());
        rest = others;
    }
    events
}

/// Makes a list with other events, for the same place.
fn join_events(list: &[u8], events: &[Vec<u8>]) -> Vec<u8> {
    let events = events.concat();
    let size = (LIST_ENDS.0 + events.len() + LIST_ENDS.1) as u64;
    let mut head = list[..LIST_ENDS.0].to_vec();
    head[1..9].copy_from_slice(&((size - 9) | 1 << 56).to_be_bytes());
    let mut tail = list[list.len() - LIST_ENDS.1..].to_vec();
    tail[..8].copy_from_slice(&size.to_be_bytes());
    [head, events, tail].concat()
}

/// A player shows the events of the list, and does not see that they are not those of the file.
#[test]
fn false_lists_of_events_are_found() {
    for kind in [Kind::Seekable, Kind::CuesFirst, Kind::Encrypted] {
        let file = recording(kind, true);
        let right = (SignatureResult::Complete, 23 * SECOND);
        assert_eq!(check(&file), right);
        let (_, frames) = read(&file).unwrap();
        assert_eq!(read_list(&file).unwrap().len(), 10);
        assert_list_is_right(&file, &frames, "a recording");

        let list = &file[list_range(&file)];
        let events = split_events(list);
        assert_eq!(events.len(), 10);
        assert_eq!(replace_list(&file, &join_events(list, &events)), file);
        let change = |change: &dyn Fn(&mut Vec<Vec<u8>>)| {
            let mut events = events.clone();
            change(&mut events);
            join_events(list, &events)
        };
        let false_lists = [
            ("a changed text", change(&|events| *events[4].last_mut().unwrap() ^= 1)),
            ("a changed time", change(&|events| events[0][0] ^= 2)),
            ("a changed duration", change(&|events| events[9][2] ^= 1)),
            ("an added event", change(&|events| events.push(events[3].clone()))),
            (
                "an added event at the start",
                change(&|events| events.insert(0, events[3].clone())),
            ),
            ("a missing event", change(&|events| drop(events.remove(5)))),
            ("the last event is missing", change(&|events| drop(events.pop()))),
            ("the first event is missing", change(&|events| drop(events.remove(0)))),
            ("another order", change(&|events| events.swap(1, 2))),
            ("no event", change(&|events| events.clear())),
        ];
        for (name, false_list) in false_lists {
            let context = format!("{kind:?}: {name}");
            let changed = replace_list(&file, &false_list);
            // The reader takes it, so only the check can tell.
            let mut reader = Reader::new(Cursor::new(&changed)).unwrap();
            assert!(reader.event_list().unwrap().is_some(), "{context}");
            assert_eq!(read(&changed).unwrap().1, frames, "{context}");
            assert_eq!(check(&changed), (SignatureResult::Changed, 23 * SECOND), "{context}");
            // The repair makes a new list from the events.
            let repaired = repair(&changed);
            assert_eq!(check(&repaired), right, "{context}");
            assert_list_is_right(&repaired, &frames, &context);
        }

        // Without a list, a player looks for the events in the whole file.
        let mut zeros = list.to_vec();
        zeros[9..].fill(0);
        for list in [&[][..], &zeros] {
            let changed = replace_list(&file, list);
            assert_eq!(read_list(&changed), None, "{kind:?}");
            assert_eq!(check(&changed), right, "{kind:?}");
        }
    }
}

/// The same when the end of the recording is missing: a repair makes a list, but no signature.
#[test]
fn false_lists_of_unfinished_files_are_found() {
    for kind in [Kind::Seekable, Kind::CuesFirst, Kind::Encrypted] {
        let file = repair(&recording(kind, false));
        let (result, proven_ns) = check(&file);
        assert_eq!(result, SignatureResult::EndMissing, "{kind:?}");
        let list = &file[list_range(&file)];
        let mut events = split_events(list);
        events.pop();
        let changed = replace_list(&file, &join_events(list, &events));
        assert_eq!(read_list(&changed).unwrap().len(), events.len());
        assert_eq!(check(&changed), (SignatureResult::Changed, proven_ns), "{kind:?}");
    }
}

/// The check finds a list where the reader does, whatever else is changed.
#[test]
fn false_lists_are_found_in_other_places() {
    let file = recording(Kind::Seekable, true);
    let start = position_of(&file, SEGMENT) + 12;
    let range = list_range(&file);
    let list = &file[range.clone()];
    let mut events = split_events(list);
    events.pop();
    let false_list = |place: usize| {
        let mut list = join_events(list, &events);
        list[23..31].copy_from_slice(&((place - start) as u64).to_be_bytes());
        list
    };
    let resize = |mut file: Vec<u8>| {
        let size = (file.len() - start) as u64 | 1 << 56;
        file[start - 8..start].copy_from_slice(&size.to_be_bytes());
        file
    };
    let changed = |file: &[u8], is_read: bool, name: &str| {
        assert_eq!(
            read_list(file).is_some_and(|read| read.len() == events.len()),
            is_read,
            "{name}"
        );
        assert_eq!(check(file).0, SignatureResult::Changed, "{name}");
    };

    let without = replace_list(&file, &[]);
    let at_the_end = |file: &[u8]| resize([file, &false_list(file.len())].concat());
    // The reader looks before the index first.
    changed(&at_the_end(&file), false, "a second list after the index");
    changed(&at_the_end(&without), true, "a list after the index");
    let twice = [&false_list(range.start)[..], list].concat();
    changed(
        &replace_list(&file, &twice),
        false,
        "a second list before the right one",
    );

    // In an index that is cut short, where the seek head says that the index is after the list.
    let index_start = [&CUES[..], &[0x10, 0xFF, 0xFF, 0xFF]].concat();
    let cut_short = [&without[..range.start], &index_start].concat();
    assert_eq!(check(&cut_short), (SignatureResult::Complete, 23 * SECOND));
    let mut hidden = [&cut_short[..], &false_list(cut_short.len())].concat();
    let end = hidden.len() - start;
    move_index(&mut hidden, end);
    changed(&hidden, true, "a list in the index");

    // What is after the segment is for nobody.
    let after = [&file[..], &false_list(file.len())].concat();
    assert_eq!(read_list(&after), read_list(&file));
    assert_eq!(check(&after), (SignatureResult::Complete, 23 * SECOND));
}

#[test]
fn changed_copies_are_not_signed() {
    for kind in [Kind::Seekable, Kind::Live] {
        let file = recording(kind, true);
        let reader = || Reader::new(Cursor::new(&file[..])).unwrap();
        let output = || Cursor::new(Vec::new());
        let options = |keep_all| {
            let mut options = RemuxOptions::default();
            options.keep_all = keep_all;
            options
        };
        let remuxed = |keep_all| {
            let recording = Recording::parse_with(Cursor::new(&file[..]), options(keep_all)).unwrap();
            recording.remux(output()).unwrap().into_inner()
        };
        #[allow(clippy::field_reassign_with_default)] // It is not exhaustive.
        let limits = {
            let mut limits = SplitLimits::default();
            limits.max_duration_ns = Some(10 * SECOND);
            limits
        };
        let directory = std::env::temp_dir().join(format!("xmf-webm-signature-{}-{kind:?}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let path = |number: usize| directory.join(format!("{number}.webm"));
        let parts = split(&mut reader(), limits, |number| {
            std::fs::File::create(path(number)).map_err(RemuxError::Open)
        })
        .unwrap();
        assert!(parts.len() > 1);
        for number in 1..=parts.len() {
            let part = std::fs::read(path(number)).unwrap();
            assert_eq!(check(&part), (SignatureResult::NotSigned, 0), "part {number}");
            assert_eq!(read(&part).unwrap().0.tracks.len(), 3, "part {number}");
        }
        std::fs::remove_dir_all(&directory).unwrap();

        let mut source = reader();
        let mut writer = CopyWriter::new(output(), copy_header(&mut source).unwrap()).unwrap();
        while let Some(packet) = source.next_frame().unwrap() {
            writer.write(packet).unwrap();
        }
        let copies = [
            ("remux", remuxed(false), 2),
            ("remux all", remuxed(true), 3),
            ("cut", cut(&mut reader(), 0, None, output()).unwrap().0.into_inner(), 3),
            (
                "cut later",
                cut(&mut reader(), 9 * SECOND, None, output()).unwrap().0.into_inner(),
                3,
            ),
            (
                "join",
                join(&mut [reader(), reader()], output()).unwrap().0.into_inner(),
                3,
            ),
            (
                "shorten",
                shorten(&mut reader(), output(), SECOND, |_, _| true)
                    .unwrap()
                    .0
                    .into_inner(),
                3,
            ),
            (
                "convert",
                convert_to_webm(&mut reader(), output(), UnsupportedTracks::Refuse)
                    .unwrap()
                    .0
                    .into_inner(),
                3,
            ),
            ("copy", writer.finish(23 * SECOND).unwrap().into_inner(), 3),
        ];
        for (name, copy, track_count) in copies {
            assert_eq!(check(&copy), (SignatureResult::NotSigned, 0), "{name}");
            let (header, frames) = read(&copy).unwrap();
            assert_eq!(header.tracks.len(), track_count, "{name}");
            assert!(!frames.is_empty(), "{name}");
        }
        assert!(left_out_of_webm(&reader()).is_empty());
        let left_out = convert_to_webm(&mut reader(), output(), UnsupportedTracks::Refuse)
            .unwrap()
            .1;
        assert!(left_out.is_empty(), "{left_out:?}");
    }
}

#[test]
fn a_signed_file_can_be_joined_with_another_one() {
    let signed = recording(Kind::Seekable, true);
    let other = cut(
        &mut Reader::new(Cursor::new(&signed[..])).unwrap(),
        0,
        None,
        Cursor::new(Vec::new()),
    );
    let other = other.unwrap().0.into_inner();
    let mut inputs = [&signed, &other].map(|file| Reader::new(Cursor::new(&file[..])).unwrap());
    let joined = join(&mut inputs, Cursor::new(Vec::new())).unwrap().0.into_inner();
    assert_eq!(read(&joined).unwrap().0.tracks.len(), 3);
}

#[test]
fn the_muxer_refuses_what_it_cannot_sign() {
    let new = |header: &SegmentHeader| Muxer::new_seekable(Cursor::new(Vec::new()), header.clone()).unwrap();
    let is_refused = |result: Result<(), MuxError>| matches!(result, Err(MuxError::InvalidHeader(_)));

    let right = header(false);
    let mut unsigned = right.clone();
    unsigned.tracks.pop();
    assert!(is_refused(new(&unsigned).set_signer(KEY)));
    let mut only_signatures = SegmentHeader::new("test");
    only_signatures.add_track(Track::signatures()).unwrap();
    assert!(is_refused(new(&only_signatures).set_signer(KEY)));
    let mut detailed = right.clone();
    detailed.has_detailed_cues = true;
    assert!(is_refused(new(&detailed).set_signer(KEY)));

    let mut muxer = new(&right);
    write_frames(&mut muxer, &right, 1);
    assert!(is_refused(muxer.set_signer(KEY)));

    let mut unsigned = right.clone();
    unsigned.chapters.clear();
    let mut muxer = new(&unsigned);
    muxer.set_signer(KEY).unwrap();
    assert!(is_refused(muxer.add_chapter(Chapter::new(0, "later"))));
    assert!(is_refused(muxer.add_tag(Tag::default())));
    let signatures = unsigned.track_number(3).unwrap();
    let result = muxer.write_text(signatures, 0, Some(1), &TextCue::new("text"));
    assert!(matches!(result, Err(MuxError::InvalidFrame(_))));

    /// Has a name that cannot be written.
    struct Unnamed;
    impl FrameHasher for Unnamed {
        fn sha256(&self, _: &[u8]) -> [u8; 32] {
            [0; 32]
        }
    }
    impl FrameSigner for Unnamed {
        fn algorithm(&self) -> &str {
            "a name"
        }
        fn sign(&self, _: &[u8]) -> Option<Vec<u8>> {
            None
        }
    }
    assert!(is_refused(new(&right).set_signer(Unnamed)));
}

/// A recording is never without the signatures that it should have.
#[test]
fn the_muxer_fails_when_it_cannot_sign() {
    struct Broken;
    impl FrameHasher for Broken {
        fn sha256(&self, data: &[u8]) -> [u8; 32] {
            KEY.sha256(data)
        }
    }
    impl FrameSigner for Broken {
        fn algorithm(&self) -> &str {
            "test"
        }
        fn sign(&self, _: &[u8]) -> Option<Vec<u8>> {
            None
        }
    }
    let header = header(false);
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header.clone()).unwrap();
    muxer.set_signer(Broken).unwrap();
    write_frames(&mut muxer, &header, 5);
    assert!(matches!(muxer.finalize(), Err(MuxError::InvalidHeader(_))));
}
