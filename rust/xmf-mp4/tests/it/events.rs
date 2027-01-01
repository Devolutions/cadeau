//! Tests of the events and of the tags.

use std::io::{Cursor, Write};

use xmf_mp4::{Frame, MovieHeader, MuxError, Muxer, ParseError, Recording, RemuxError, Track};

use crate::audio::{copy, merge, packets, read_all, sound_header, write_packet, write_with_sound, AnyFrame, Packet};
use crate::boxes::{File, ReadSample};
use crate::foreign::{ints, make_box};
use crate::outputs::{Journal, Pipe};
use crate::streams::{check_samples, header, mux, small_frame, small_frames, TestFrame, MS};

/// Units of the track in a millisecond.
const UNITS: u64 = 90;

type Event = (u64, &'static str, &'static str);

const EVENTS: [Event; 6] = [
    (0, "window", "Notepad"),
    (130, "window", "Deux\nlignes\r\n\n\u{1F381}"),
    (130, "key", ""),
    (130, "key", "a"),
    (700, "note", " "),
    (1150, "window", "End"),
];

fn text((_, kind, text): Event) -> Vec<u8> {
    [kind, "\n", text].concat().into_bytes()
}

fn tags() -> Vec<(String, String)> {
    let tags = [
        ("USER", "someone"),
        ("empty", ""),
        ("\u{540D}\u{524D}", "\u{1F381}"),
        ("TITLE", "Une d\u{E9}mo"),
        ("COMMENT", "two\nlines"),
    ];
    tags.map(|(name, value)| (name.to_owned(), value.to_owned())).to_vec()
}

fn with_events(mut header: MovieHeader) -> MovieHeader {
    header.events = true;
    header.tags = tags();
    header
}

/// Writes everything in the order of the times.
fn write<W: Write>(muxer: &mut Muxer<W>, frames: &[TestFrame], packets: &[Packet], events: &[Event]) {
    let mut events = events.iter().peekable();
    for (track, time_ns, is_keyframe, _, data) in merge(frames, packets) {
        while let Some((time_ms, kind, text)) = events.next_if(|(time_ms, ..)| time_ms * MS < time_ns) {
            muxer.write_event(time_ms * MS, kind, text).expect("write an event");
        }
        let frame = match track {
            Track::Video => Frame::video(time_ns, is_keyframe, &data),
            _ => Frame::audio(time_ns, &data),
        };
        muxer.write_frame(frame).expect("write a frame");
    }
    for (time_ms, kind, text) in events {
        muxer.write_event(time_ms * MS, kind, text).expect("write an event");
    }
}

/// Returns what a reader gives. Events at the same time are moved by a unit.
fn expected(frames: &[TestFrame], packets: &[Packet], events: &[Event]) -> Vec<AnyFrame> {
    let mut all = merge(frames, packets);
    let mut last = None;
    for event in events {
        let mut time = event.0 * UNITS;
        time = last.map_or(time, |last: u64| time.max(last + 1));
        last = Some(time);
        let time_ns = (time * 1_000_000 + UNITS / 2) / UNITS;
        all.push((Track::Events, time_ns, true, 0, text(*event)));
    }
    all.sort_by_key(|(_, time_ns, ..)| *time_ns);
    all
}

/// Returns a finished file, the same one without its index, and a live stream.
fn recordings(
    header: &MovieHeader,
    frames: &[TestFrame],
    packets: &[Packet],
    events: &[Event],
    end_ms: u64,
) -> [Vec<u8>; 3] {
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header.clone()).expect("create muxer");
    write(&mut muxer, frames, packets, events);
    let finished = muxer.finalize_at(end_ms * MS).expect("finalize").into_inner();
    let end = File::read(finished.clone()).one("mdat").payload.end;
    let unfinished = finished[..usize::try_from(end).expect("small file")].to_vec();
    let mut muxer = Muxer::new_live(Pipe::default(), header.clone()).expect("create muxer");
    write(&mut muxer, frames, packets, events);
    let live = muxer.finalize_at(end_ms * MS).expect("finalize").bytes;
    [finished, unfinished, live]
}

/// Files for the tests of damaged ones.
pub(crate) fn small_recordings() -> Vec<Vec<u8>> {
    let [finished, _, live] = recordings(
        &with_events(sound_header()),
        &small_frames(3, 2),
        &packets(10, 3),
        &EVENTS[..4],
        140,
    );
    vec![finished, live]
}

/// Checks the events in an index, where each one lasts until the next one.
fn check_events(file: &File<Vec<u8>>, samples: &[ReadSample], events: &[Event], end_ms: u64) {
    let mut starts: Vec<u64> = Vec::new();
    for (time_ms, ..) in events {
        let time = time_ms * UNITS;
        starts.push(starts.last().map_or(time, |last| time.max(last + 1)));
    }
    assert_eq!(samples.len(), events.len());
    for (number, (sample, event)) in samples.iter().zip(events).enumerate() {
        let end = starts.get(number + 1).copied().unwrap_or(end_ms * UNITS);
        assert_eq!(
            (sample.time + starts[0], sample.duration),
            (starts[number], end - starts[number])
        );
        assert!(sample.is_keyframe);
        let data = file.data(sample);
        let len = u16::try_from(data.len() - 2).expect("a short text");
        assert_eq!(data, [&len.to_be_bytes(), text(*event).as_slice()].concat());
    }
}

#[test]
fn a_finished_file_has_a_text_track_that_is_disabled() {
    let frames = small_frames(30, 10);
    let events = &EVENTS[1..];
    let [finished, ..] = recordings(&with_events(header()), &frames, &[], events, 1200);
    let file = File::read(finished);
    assert_eq!(file.kinds(), ["ftyp", "mdat", "moov"]);
    assert_eq!(file.all("moov/trak").len(), 2);
    check_samples(&file, &file.indexed_samples_of(0), &frames, 1200);
    check_events(&file, &file.indexed_samples_of(1), events, 1200);

    let payload = |path: &str| file.payload(file.in_track(1, path).expect("a box"));
    assert_eq!(payload("tkhd")[..4], [0, 0, 0, 2], "in the movie, but not enabled");
    assert_eq!(payload("mdia/hdlr")[8..12], *b"sbtl");
    assert_eq!(payload("mdia/hdlr")[24..], *b"Events\0");
    assert_eq!(payload("mdia/minf/nmhd"), [0; 4]);
    assert!(file.in_track(1, "mdia/minf/stbl/stss").is_none());
    let edits = [2, 130 * 90, u32::MAX, 1 << 16, 1070 * 90, 0, 1 << 16];
    assert_eq!(payload("edts/elst"), [ints(&[0]), ints(&edits)].concat());

    let font = make_box(b"ftab", &[b"\0\x01\0\x01\x0ASans-Serif"]);
    let entry = make_box(
        b"tx3g",
        &[
            b"\0\0\0\0\0\0\0\x01\0\0\0\0\x01\xFF\0\0\0\0",
            &[0; 12],
            b"\0\x01\0\x12\xFF\xFF\xFF\xFF",
            &font,
        ],
    );
    assert_eq!(payload("mdia/minf/stbl/stsd"), [ints(&[0, 1]), entry].concat());
}

#[test]
fn each_tag_has_one_form() {
    let [finished, unfinished, live] = recordings(&with_events(header()), &small_frames(3, 2), &[], &[], 120);
    let handler = |kind: &[u8; 4], maker: &[u8; 4]| make_box(b"hdlr", &[&[0; 8], kind, maker, &[0; 9]]);
    let item = |kind: &[u8; 4], value: &str| make_box(kind, &[&make_box(b"data", &[&ints(&[1, 0]), value.as_bytes()])]);
    let old_values = make_box(
        b"ilst",
        &[&item(b"\xA9nam", "Une d\u{E9}mo"), &item(b"\xA9cmt", "two\nlines")],
    );
    let old = make_box(b"meta", &[&[0; 4], &handler(b"mdir", b"appl"), &old_values]);
    let names: Vec<_> = tags()[..3]
        .iter()
        .map(|(name, _)| make_box(b"mdta", &[name.as_bytes()]))
        .collect();
    let values: Vec<_> = (1u32..)
        .zip(tags().into_iter().take(3))
        .map(|(number, (_, value))| item(&number.to_be_bytes(), &value))
        .collect();
    let new = make_box(
        b"meta",
        &[
            &[0; 4],
            &handler(b"mdta", &[0; 4]),
            &make_box(b"keys", &[&ints(&[0, 3]), &names.concat()]),
            &make_box(b"ilst", &[&values.concat()]),
        ],
    );
    let expected = [make_box(b"udta", &[&old]), new].concat();
    let hidden = File::read(unfinished);
    for file in [
        File::read(finished),
        File::read(hidden.payload(hidden.one("mdat"))),
        File::read(live),
    ] {
        let movie = file.payload(file.one("moov"));
        assert!(movie.ends_with(&expected));
    }
}

#[test]
fn events_and_tags_are_read_in_order() {
    let frames = small_frames(30, 10);
    for (packets, events) in [
        (vec![], EVENTS.as_slice()),
        (vec![], &EVENTS[4..]),
        (packets(30, 55), &EVENTS),
        (packets(0, 20), &EVENTS[2..5]),
    ] {
        let header = with_events(if packets.is_empty() { header() } else { sound_header() });
        let expected = expected(&frames, &packets, events);
        let mut copies = Vec::new();
        for input in recordings(&header, &frames, &packets, events, 1200) {
            let recording = Recording::parse(Cursor::new(&input)).expect("parse");
            assert!(recording.has_events());
            assert_eq!(recording.tags(), tags());
            assert_eq!(recording.duration_ns(), 1200 * MS);
            let mut reader = recording.into_frames();
            assert!(read_all(&mut reader) == expected);
            reader.rewind();
            assert!(read_all(&mut reader) == expected);
            reader.rewind();
            let read = std::iter::from_fn(|| {
                let frame = reader.next_frame().expect("valid frame")?;
                Some(frame.event().map(|(kind, text)| (kind.to_owned(), text.to_owned())))
            });
            let texts = events
                .iter()
                .map(|(_, kind, text)| ((*kind).to_owned(), (*text).to_owned()));
            assert!(read.flatten().eq(texts));
            reader.set_track_enabled(Track::Events, false);
            reader.rewind();
            assert!(read_all(&mut reader) == merge(&frames, &packets));

            let copy = copy(&input);
            let again = Recording::parse(Cursor::new(&copy)).expect("parse the copy");
            assert_eq!(again.tags(), tags());
            assert!(read_all(&mut again.into_frames()) == expected);
            assert!(self::copy(&copy) == copy);
            let file = File::read(copy);
            check_samples(&file, &file.indexed_samples_of(0), &frames, 1200);
            let track = file.all("moov/trak").len() - 1;
            check_events(&file, &file.indexed_samples_of(track), events, 1200);
            copies.push(file.bytes);
        }
        assert!(copies.iter().all(|copy| *copy == copies[0]));
    }
}

#[test]
fn a_file_without_events_does_not_change() {
    let frames = small_frames(30, 10);
    let mut header = header();
    header.events = true;
    let [finished, ..] = recordings(&header, &frames, &[], &[], 1200);
    let file = File::read(finished);
    assert_eq!(file.all("moov/trak").len(), 1, "an empty track is not in the index");
    let without = mux(crate::streams::header(), &frames, Some(1200));
    let recording = Recording::parse(Cursor::new(&without)).expect("parse");
    assert!(!recording.has_events() && recording.tags().is_empty());
    assert!(copy(&file.bytes) == copy(&without));
}

#[test]
fn the_last_event_before_a_key_frame_is_read_after_a_seek() {
    let (frames, packets) = (small_frames(30, 10), packets(0, 60));
    for input in recordings(&with_events(sound_header()), &frames, &packets, &EVENTS, 1200) {
        let mut reader = Recording::parse(Cursor::new(&input)).expect("parse").into_frames();
        for (time_ms, keyframe_ms, first_event) in [(1199, 800, 4), (500, 400, 3), (399, 0, 0)] {
            assert_eq!(reader.seek(time_ms * MS), Some(keyframe_ms * MS));
            let start = usize::try_from(keyframe_ms).expect("small number");
            let events = expected(&[], &[], &EVENTS).split_off(first_event);
            let mut all = merge(&frames[start / 40..], &packets[start / 20..]);
            all.extend(events);
            all.sort_by_key(|(_, time_ns, ..)| *time_ns);
            assert!(read_all(&mut reader) == all, "{time_ms}");
        }
    }
}

/// The screen can stay the same for a long time, and a sample has 12 hours at most.
#[test]
fn events_can_be_far_from_each_other() {
    const HOUR_MS: u64 = 3600 * 1000;
    let mut frames = small_frames(20, 1);
    for (number, frame) in (0..).zip(&mut frames) {
        frame.time_ms = number * 5 * HOUR_MS;
    }
    let events = [(10, "a", "1"), (13 * HOUR_MS, "b", ""), (90 * HOUR_MS, "c", "3")];
    for input in recordings(&with_events(header()), &frames, &[], &events, 96 * HOUR_MS) {
        for input in [copy(&input), input] {
            let recording = Recording::parse(Cursor::new(&input)).expect("parse");
            assert!(read_all(&mut recording.into_frames()) == expected(&frames, &[], &events));
        }
    }

    let mut muxer = Muxer::new_live(Pipe::default(), with_events(header())).expect("create muxer");
    write(&mut muxer, &small_frames(1, 1), &[], &[]);
    for second in 0..60 {
        muxer
            .write_event(second * 1000 * MS, "tick", "")
            .expect("write an event");
    }
    // Events are written without the next frame, one second later at most.
    let written = File::read(muxer.get_mut().bytes.clone()).fragments_of_tracks();
    let count: usize = written.iter().map(|[_, events, _]| events.len()).sum();
    assert!(count >= 58, "{count}");
}

#[test]
fn invalid_events_and_tags_are_refused() {
    let mut muxer = Muxer::new_live(Pipe::default(), header()).expect("create muxer");
    write(&mut muxer, &small_frames(1, 1), &[], &[]);
    assert!(matches!(
        muxer.write_event(0, "kind", "text"),
        Err(MuxError::InvalidFrame(_))
    ));

    let mut muxer = Muxer::new_live(Pipe::default(), with_events(header())).expect("create muxer");
    assert!(matches!(
        muxer.write_event(100 * MS, "kind", "text"),
        Err(MuxError::InvalidFrame(_))
    ));
    write(&mut muxer, &[small_frame(100, Some((640, 360)))], &[], &[]);
    let longest = "a".repeat(65_534 - 4);
    let too_long = "a".repeat(65_534 - 3);
    for (time_ms, kind, text) in [
        (99, "kind", "text"),
        (100, "", "text"),
        (100, "two\nlines", "text"),
        (100, "two\rlines", "text"),
        (100, "kind", &too_long),
    ] {
        let result = muxer.write_event(time_ms * MS, kind, text);
        assert!(matches!(result, Err(MuxError::InvalidFrame(_))), "{kind:?}");
    }
    let mut frame = Frame::video(100 * MS, true, b"text without a kind");
    frame.track = Track::Events;
    assert!(matches!(muxer.write_frame(frame), Err(MuxError::InvalidFrame(_))));
    muxer.write_event(120 * MS, "kind", &longest).expect("write");
    assert!(matches!(
        muxer.write_event(119 * MS, "kind", "text"),
        Err(MuxError::NonMonotonicTimestamp { .. })
    ));
    // The errors changed nothing, and an event that was read can be written.
    frame.timestamp_ns = 130 * MS;
    frame.data = b"kind\ntext";
    muxer.write_frame(frame).expect("write");
    let live = muxer.finalize_at(140 * MS).expect("finalize").bytes;
    let mut reader = Recording::parse(Cursor::new(&live)).expect("parse").into_frames();
    let lens: Vec<_> = read_all(&mut reader).iter().map(|frame| frame.4.len()).collect();
    assert_eq!(lens[1..], [65_535, 9]);

    for (name, value) in [("", "value"), ("name", &"a".repeat(8 * 1024 * 1024))] {
        let mut header = header();
        header.tags = vec![(name.to_owned(), value.to_owned())];
        let result = Muxer::new_live(Pipe::default(), header);
        assert!(matches!(result, Err(MuxError::InvalidHeader(_))));
    }
}

/// Checks the first bytes of a file, for every length.
fn check_truncations(input: &[u8], samples: &[ReadSample], frames: &[TestFrame], events: &[Event]) {
    let all = expected(&[], &[], events);
    for len in 0..input.len() {
        let recording = match Recording::parse(Cursor::new(&input[..len])) {
            Ok(recording) => recording,
            Err(ParseError::Truncated { .. }) => continue,
            Err(error) => panic!("{len} bytes: {error:?}"),
        };
        assert_eq!(recording.tags(), tags(), "{len} bytes");
        let read = read_all(&mut recording.into_frames());
        let count = samples.iter().filter(|sample| sample.offset + sample.len <= len as u64);
        assert_eq!(read.len(), count.count(), "{len} bytes");
        for (track, all) in [(Track::Video, merge(frames, &[])), (Track::Events, all.clone())] {
            let read: Vec<_> = read.iter().filter(|frame| frame.0 == track).cloned().collect();
            assert!(read == all[..read.len()], "{len} bytes");
        }
        let recording = Recording::parse(Cursor::new(&input[..len])).expect("parse again");
        match recording.remux(Vec::new()) {
            Ok(copy) => drop(File::read(copy)),
            Err(RemuxError::Mux(MuxError::NoFrames)) => {
                assert!(!read.iter().any(|frame| frame.0 == Track::Video));
            }
            Err(error) => panic!("{len} bytes: {error:?}"),
        }
    }
}

#[test]
fn an_interrupted_recording_keeps_its_events_and_its_tags() {
    let frames = small_frames(30, 10);
    let [finished, _, live] = recordings(&with_events(header()), &frames, &[], &EVENTS, 1200);
    let copy = copy(&finished);
    for input in [finished, copy] {
        let file = File::read(input);
        let samples = [file.indexed_samples_of(0), file.indexed_samples_of(1)].concat();
        check_truncations(&file.bytes, &samples, &frames, &EVENTS);
    }
    let file = File::read(live);
    let samples = file.fragments_of_tracks().into_iter().flatten().flatten();
    check_truncations(&file.bytes, &samples.collect::<Vec<_>>(), &frames, &EVENTS);
}

#[test]
fn files_have_their_date() {
    const SECOND: i64 = 1_000_000_000;
    // 1904-01-01 00:00:01, 2000-12-31 23:59:59, 2026-12-31, and after the year 2040, which needs 64 bits.
    let dates = [-3_061_151_999, -1, 820_454_400, 2_000_000_000].map(|seconds| (Some(seconds * SECOND), seconds));
    let frames = small_frames(30, 10);
    for (date, seconds) in dates {
        let mut header = header();
        // Files have whole seconds.
        header.date_utc_ns = date.map(|date| date + SECOND / 2);
        for file in recordings(&header, &frames, &[], &[], 1200) {
            // The start of an interrupted file has it too.
            let interrupted = file[..file.len() * 3 / 4].to_vec();
            let copy = copy(&file);
            for file in [file, copy] {
                let recording = Recording::parse(Cursor::new(&file)).expect("the file is right");
                assert_eq!(recording.date_utc_ns(), date);
                let reader = xmf_mp4::file::Reader::new(Cursor::new(&file)).expect("the file is right");
                assert_eq!(reader.info().created, Some(seconds + 978_307_200));
            }
            if let Ok(recording) = Recording::parse(Cursor::new(interrupted)) {
                assert_eq!(recording.date_utc_ns(), date);
            }
        }
    }
    // What a file cannot have is as if it was not known.
    for date in [None, Some(i64::MIN), Some(-3_061_152_001 * SECOND)] {
        let mut header = header();
        header.date_utc_ns = date;
        for file in recordings(&header, &frames, &[], &[], 1200) {
            let recording = Recording::parse(Cursor::new(file)).expect("the file is right");
            assert_eq!(recording.date_utc_ns(), None);
        }
    }
}

#[test]
fn everything_but_the_last_frame_can_be_written() {
    let (frames, packets) = (small_frames(30, 10), packets(30, 55));
    let mut muxer = Muxer::new_live(Pipe::default(), with_events(sound_header())).expect("create muxer");
    muxer.flush_finished().expect("no frames yet");
    let mut events = EVENTS.iter().peekable();
    let mut frame_count = 0;
    for packet in merge(&frames, &packets) {
        let (track, time_ns) = (packet.0, packet.1);
        while let Some((time, kind, text)) = events.next_if(|event| event.0 * MS < time_ns) {
            muxer.write_event(time * MS, kind, text).expect("write event");
        }
        write_packet(&mut muxer, &packet);
        frame_count += usize::from(track == Track::Video);
        muxer.flush_finished().expect("flush");
        let file = muxer.get_mut().bytes.clone();
        muxer.flush_finished().expect("nothing to flush");
        assert_eq!(muxer.get_mut().bytes.len(), file.len());
        if frame_count > 1 {
            // The stream can stop here.
            let read = read_all(&mut Recording::parse(Cursor::new(file)).expect("parse").into_frames());
            let count = |track| read.iter().filter(|frame| frame.0 == track).count();
            assert_eq!(count(Track::Video), frame_count - 1);
            assert_eq!(count(Track::Events), EVENTS.len() - events.len());
        }
    }
    for (time, kind, text) in events {
        muxer.write_event(time * MS, kind, text).expect("write event");
    }
    let file = muxer.finalize_at(1200 * MS).expect("finalize").bytes;
    let recording = Recording::parse(Cursor::new(file)).expect("parse");
    assert!(read_all(&mut recording.into_frames()) == expected(&frames, &packets, &EVENTS));
}

#[test]
fn a_finalization_can_stop_anywhere() {
    let (frames, packets) = (small_frames(30, 10), packets(30, 55));
    let mut muxer = Muxer::new_seekable(Journal::default(), with_events(sound_header())).expect("create muxer");
    write(&mut muxer, &frames, &packets, &EVENTS);
    muxer.flush_until(1200 * MS).expect("flush");
    let start_count = muxer.get_mut().writes.len();
    let writes = muxer.finalize_at(1200 * MS).expect("finalize").writes;
    let (start, steps) = writes.split_at(start_count);
    let expected = expected(&frames, &packets, &EVENTS);
    for (number, (offset, bytes)) in steps.iter().enumerate() {
        for len in 0..=bytes.len() {
            let partial = [(*offset, bytes[..len].to_vec())];
            let file = Journal::replay(start.iter().chain(&steps[..number]).chain(&partial));
            let recording = Recording::parse(Cursor::new(file)).expect("parse");
            assert_eq!(recording.tags(), tags());
            let read = read_all(&mut recording.into_frames());
            assert!(read == expected, "{len} bytes of step {number}");
        }
    }
}

/// Replaces the last bytes that are equal to `old`.
fn replace_last(file: &mut [u8], old: &[u8], new: &[u8]) {
    let start = file.windows(old.len()).rposition(|bytes| bytes == old).expect("found");
    file[start..start + old.len()].copy_from_slice(new);
}

#[test]
fn subtitles_are_not_events() {
    let frames = small_frames(3, 2);
    let [finished, ..] = recordings(&with_events(header()), &frames, &[], &EVENTS[..4], 140);
    for (old, new) in [
        (b"Events", b"French"),
        (b"sbtl\0\0", b"clcp\0\0"),
        (b"tx3g\0\0", b"wvtt\0\0"),
    ] {
        let mut file = finished.clone();
        replace_last(&mut file, old, new);
        let recording = Recording::parse(Cursor::new(&file)).expect("parse");
        assert!(!recording.has_events());
        assert_eq!(read_all(&mut recording.into_frames()).len(), 3);
        assert_eq!(File::read(copy(&file)).all("moov/trak").len(), 1);
    }
    // A text without a kind is an error, and the next ones are still there.
    let mut file = finished;
    let start = file
        .windows(7)
        .position(|bytes| bytes == b"window\n")
        .expect("the first event");
    file[start + 6] = b' ';
    let mut reader = Recording::parse(Cursor::new(&file)).expect("parse").into_frames();
    let results: Vec<_> = (0..7)
        .map(|_| reader.next_frame().map(|frame| frame.is_some()))
        .collect();
    assert_eq!(results.iter().filter(|result| result.is_err()).count(), 1);
    assert_eq!(results.iter().filter(|result| matches!(result, Ok(true))).count(), 6);
}

#[test]
fn tags_from_other_writers_are_read() {
    let mut header = header();
    header.tags = [("USER", "someone"), ("other", "1"), ("TITLE", "a"), ("COMMENT", "b")]
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .to_vec();
    let [finished, ..] = recordings(&header, &small_frames(3, 2), &[], &[], 120);
    let read = |file: &[u8]| {
        let recording = Recording::parse(Cursor::new(file)).expect("parse");
        assert_eq!(recording.frame_count(), 3);
        let to_text = |(name, value): &(String, String)| [name, "=", value].concat();
        let tags: Vec<_> = recording.tags().iter().map(to_text).collect();
        let copy = copy(file);
        let copy = Recording::parse(Cursor::new(&copy)).expect("parse the copy");
        let copy: Vec<_> = copy.tags().iter().map(to_text).collect();
        // A copy can only change the order.
        assert_eq!(copy.len(), tags.len());
        assert!(tags.iter().all(|tag| copy.contains(tag)));
        tags
    };
    assert_eq!(read(&finished), ["USER=someone", "other=1", "TITLE=a", "COMMENT=b"]);
    // The older form adds nothing when the name is there, also in lower case as FFmpeg writes it.
    for (name, expected) in [(b"mdtaTITLE", "TITLE=1"), (b"mdtatitle", "title=1")] {
        let mut file = finished.clone();
        replace_last(&mut file, b"mdtaother", name);
        assert_eq!(read(&file), ["USER=someone", expected, "COMMENT=b"]);
    }
    // Not a text, not in UTF-8, or without a name: the others are still there.
    for (old, new) in [
        (b"\0\0\0\x01\0\0\0\0some", b"\0\0\0\x0D\0\0\0\0some"),
        (b"\0\0\0\x01\0\0\0\0some", b"\0\0\0\x01\0\0\0\0\xFFome"),
        (b"\0\0\0\x0CmdtaUSER", b"\0\0\0\x0CmdtaUS\xFFR"),
        (b"\0\0\0\x0CmdtaUSER", b"\0\0\0\x0CudtaUSER"),
    ] {
        let mut file = finished.clone();
        replace_last(&mut file, old, new);
        assert_eq!(read(&file), ["other=1", "TITLE=a", "COMMENT=b"]);
    }
    // Damaged tags do not lose the video, or the other form.
    for (old, new, expected) in [
        (b"keys\0\0\0\0", b"keyz\0\0\0\0", ["TITLE=a", "COMMENT=b"]),
        (b"\0\0mdirap", b"\0\0nonenn", ["USER=someone", "other=1"]),
    ] {
        let mut file = finished.clone();
        replace_last(&mut file, old, new);
        assert_eq!(read(&file), expected);
    }
}

#[test]
fn live_streams_that_change_keep_their_tags() {
    let frames = [small_frame(0, Some((640, 360))), small_frame(1500, Some((320, 192)))];
    let mut muxer = Muxer::new_live(Pipe::default(), with_events(header())).expect("create muxer");
    write_with_sound(&mut muxer, &frames, &[]);
    let live = muxer.finalize_at(3000 * MS).expect("finalize").bytes;
    let file = File::read(live);
    let movies = file.all("moov");
    assert_eq!(movies.len(), 2);
    let is_tagged = |movie| file.payload(movie).windows(4).any(|kind| kind == b"keys");
    assert!(movies.into_iter().all(is_tagged));
    let recording = Recording::parse(Cursor::new(&file.bytes)).expect("parse");
    assert_eq!(recording.tags(), tags());
    let copy = File::read(copy(&file.bytes));
    assert_eq!(copy.all("moov/udta").len(), 1);
}
