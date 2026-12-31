//! Tests of the sound track.

use std::cell::Cell;
use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};
use std::rc::Rc;

use xmf_mp4::{AudioTrack, Frame, MovieHeader, MuxError, Muxer, ParseError, Recording, RemuxError, Track};

use crate::boxes::{File, ReadSample};
use crate::foreign::{ints, make_box};
use crate::outputs::{Journal, Pipe};
use crate::streams::{check_samples, header, mux, small_frame, small_frames, TestFrame, MS};

/// Header of a stereo stream, with a delay of 312 samples.
pub(crate) const HEAD: [u8; 19] = *b"OpusHead\x01\x02\x38\x01\x80\xBB\0\0\0\0\0";
const DELAY: u64 = 312;

/// Samples in a millisecond.
const SAMPLES: u64 = 48;

/// Packet of 20 ms, whose content depends on its time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Packet {
    time_ms: u64,
    /// Sound to drop at the end.
    padding_ms: u64,
}

impl Packet {
    pub(crate) const fn new(time_ms: u64) -> Self {
        Self { time_ms, padding_ms: 0 }
    }

    fn data(&self) -> Vec<u8> {
        let [.., high, low] = self.time_ms.to_be_bytes();
        vec![31 << 3 | 4, high, low, 0xA5]
    }

    fn write<W: Write>(&self, muxer: &mut Muxer<W>) -> Result<(), MuxError> {
        let data = self.data();
        let mut frame = Frame::audio(self.time_ms * MS, &data);
        frame.discard_padding_ns = self.padding_ms * MS;
        muxer.write_frame(frame)
    }
}

/// Packets that follow each other.
pub(crate) fn packets(start_ms: u64, count: u64) -> Vec<Packet> {
    (0..count).map(|number| Packet::new(start_ms + 20 * number)).collect()
}

pub(crate) fn sound_header() -> MovieHeader {
    let mut header = header();
    header.audio = Some(AudioTrack::opus(HEAD));
    header
}

/// Frame of any track, with its time in nanoseconds, as a reader returns it.
pub(crate) type AnyFrame = (Track, u64, bool, u64, Vec<u8>);

/// Returns the frames and the packets in the order of their times.
pub(crate) fn merge(frames: &[TestFrame], packets: &[Packet]) -> Vec<AnyFrame> {
    let video = frames
        .iter()
        .map(|frame| (Track::Video, frame.time_ms * MS, frame.is_keyframe, 0, frame.encode()));
    let sound = packets.iter().map(|packet| {
        let padding_ns = packet.padding_ms * MS;
        (Track::Audio, packet.time_ms * MS, true, padding_ns, packet.data())
    });
    let mut all: Vec<_> = video.chain(sound).collect();
    all.sort_by_key(|(_, time_ns, ..)| *time_ns);
    all
}

/// Writes what [`merge`] returns.
pub(crate) fn write_packet<W: Write>(muxer: &mut Muxer<W>, (track, time_ns, is_keyframe, padding_ns, data): &AnyFrame) {
    let mut frame = match track {
        Track::Video => Frame::video(*time_ns, *is_keyframe, data),
        _ => Frame::audio(*time_ns, data),
    };
    frame.discard_padding_ns = *padding_ns;
    muxer.write_frame(frame).expect("write a frame");
}

pub(crate) fn write_with_sound<W: Write>(muxer: &mut Muxer<W>, frames: &[TestFrame], packets: &[Packet]) {
    for packet in merge(frames, packets) {
        write_packet(muxer, &packet);
    }
}

fn mux_sound(frames: &[TestFrame], packets: &[Packet], end_ms: u64) -> Vec<u8> {
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), sound_header()).expect("create muxer");
    write_with_sound(&mut muxer, frames, packets);
    muxer.finalize_at(end_ms * MS).expect("finalize").into_inner()
}

/// Returns a finished file, the same one without its index, and a live stream.
fn recordings(frames: &[TestFrame], packets: &[Packet], end_ms: u64) -> [Vec<u8>; 3] {
    let finished = mux_sound(frames, packets, end_ms);
    let end = File::read(finished.clone()).one("mdat").payload.end;
    let unfinished = finished[..usize::try_from(end).expect("small file")].to_vec();
    let mut muxer = Muxer::new_live(Pipe::default(), sound_header()).expect("create muxer");
    write_with_sound(&mut muxer, frames, packets);
    let live = muxer.finalize_at(end_ms * MS).expect("finalize").bytes;
    [finished, unfinished, live]
}

/// Checks the sound of a file. Times are relative to `origin_ms`, and each packet lasts until the next one.
fn check_sound(file: &File<Vec<u8>>, samples: &[ReadSample], packets: &[Packet], origin_ms: u64) {
    assert_eq!(samples.len(), packets.len());
    let next = packets.iter().skip(1).map(|packet| packet.time_ms);
    let end = packets.last().map(|packet| packet.time_ms + 20 - packet.padding_ms);
    for ((sample, packet), end) in samples.iter().zip(packets).zip(next.chain(end)) {
        let times = ((packet.time_ms - origin_ms) * SAMPLES, (end - packet.time_ms) * SAMPLES);
        assert_eq!((sample.time, sample.duration), times, "{packet:?}");
        assert!(sample.is_keyframe);
        assert_eq!(file.data(sample), packet.data());
    }
}

/// Reads all that is left.
pub(crate) fn read_all<R: Read + Seek>(frames: &mut xmf_mp4::Frames<R>) -> Vec<AnyFrame> {
    let mut all = Vec::new();
    while let Some(frame) = frames.next_frame().expect("valid frame") {
        let data = frame.data.to_vec();
        all.push((
            frame.track,
            frame.timestamp_ns,
            frame.is_keyframe,
            frame.discard_padding_ns,
            data,
        ));
    }
    all
}

pub(crate) fn copy(input: &[u8]) -> Vec<u8> {
    let recording = Recording::parse(Cursor::new(input)).expect("parse");
    recording.remux(Vec::new()).expect("remux")
}

#[test]
fn a_finished_file_has_a_sound_track() {
    let frames = small_frames(50, 25);
    let mut packets = packets(30, 100);
    packets[99].padding_ms = 15;
    let file = File::read(mux_sound(&frames, &packets, 2000));
    assert_eq!(file.kinds(), ["ftyp", "mdat", "moov"]);
    assert_eq!(file.all("moov/trak").len(), 2);
    check_samples(&file, &file.indexed_samples_of(0), &frames, 2000);
    check_sound(&file, &file.indexed_samples_of(1), &packets, 30);

    let payload = |path: &str| file.payload(file.in_track(1, path).expect("a box"));
    assert_eq!(payload("mdia/hdlr")[8..12], *b"soun");
    assert_eq!(payload("mdia/minf/smhd"), [0; 8]);
    assert!(file.in_track(1, "mdia/minf/vmhd").is_none() && file.in_track(1, "mdia/minf/stbl/stss").is_none());
    assert!(file.in_track(0, "edts").is_none(), "the video starts with the file");

    // The sound starts after 30 ms. The movie counts in units of 1/90000 of a second, and the sound in samples.
    let sound_len = 1985 * SAMPLES - DELAY;
    let end = 30 * 90 + (sound_len * 90_000 + 24_000) / 48_000;
    let edits = [2, 30 * 90, u64::from(u32::MAX), 1 << 16, end - 30 * 90, DELAY, 1 << 16];
    let edits = edits.map(|value| u32::try_from(value).expect("32 bits"));
    assert_eq!(payload("edts/elst"), [ints(&[0]), ints(&edits)].concat());
    let duration = |payload: Vec<u8>, offset: usize| {
        u64::from(u32::from_be_bytes(
            payload[offset..offset + 4].try_into().expect("4 bytes"),
        ))
    };
    assert_eq!(duration(payload("tkhd"), 20), end);
    assert_eq!(duration(payload("mdia/mdhd"), 12), 48_000);
    assert_eq!(duration(payload("mdia/mdhd"), 16), 1985 * SAMPLES);
    assert_eq!(duration(file.payload(file.one("moov/mvhd")), 16), end.max(2000 * 90));

    let mut fixed = [0; 28];
    (fixed[7], fixed[17], fixed[19]) = (1, 2, 16);
    fixed[24..26].copy_from_slice(&48_000u16.to_be_bytes());
    let head = make_box(b"dOps", &[&[0, 2, 1, 0x38, 0, 0, 0xBB, 0x80, 0, 0, 0]]);
    let entry = make_box(b"Opus", &[&fixed, &head]);
    assert_eq!(payload("mdia/minf/stbl/stsd"), [ints(&[0, 1]), entry].concat());
    // A player must start 4 packets before.
    let description = payload("mdia/minf/stbl/sgpd");
    assert_eq!(description[4..], *b"roll\0\0\0\x02\0\0\0\x01\xFF\xFC");
    assert_eq!(
        payload("mdia/minf/stbl/sbgp")[4..],
        *b"roll\0\0\0\x01\0\0\0\x64\0\0\0\x01"
    );
}

#[test]
fn fragments_have_the_sound_too() {
    let frames = small_frames(50, 25);
    let packets = packets(30, 97);
    let [_, unfinished, live] = recordings(&frames, &packets, 2000);
    for (file, start) in [(unfinished, 2), (live, 1)] {
        let mut file = File::read(file);
        if start == 2 {
            // What the placeholder hides.
            file = File::read(file.payload(file.one("mdat")));
        }
        assert_eq!(file.all("moov/trak").len(), 2);
        assert_eq!(file.all("moov/mvex/trex").len(), 2);
        assert!(file.in_track(1, "edts").is_none());
    }
    let [.., live] = recordings(&frames, &packets, 2000);
    let file = File::read(live);
    let fragments = file.fragments_of_tracks();
    assert!(fragments.len() >= 2);
    let [video, sound] = [0, 1].map(|track| {
        let samples = fragments.iter().map(|fragment| fragment[track].clone());
        samples.collect::<Vec<_>>().concat()
    });
    check_samples(&file, &video, &frames, 2000);
    check_sound(&file, &sound, &packets, 0);
}

#[test]
fn a_file_without_sound_does_not_change() {
    let frames = small_frames(50, 25);
    let file = File::read(mux_sound(&frames, &[], 2000));
    assert_eq!(file.all("moov/trak").len(), 1, "an empty track is not in the index");
    let without = File::read(mux(header(), &frames, Some(2000)));
    let movie = |file: &File<Vec<u8>>| file.payload(file.one("moov"));
    // Only the positions of the frames are different.
    assert_eq!(movie(&file).len(), movie(&without).len());
    let recording = Recording::parse(Cursor::new(&without.bytes)).expect("parse");
    assert_eq!(recording.audio(), None);
    assert!(copy(&file.bytes) == copy(&without.bytes));
}

#[test]
fn all_the_frames_are_read_in_order() {
    let frames = small_frames(60, 20);
    let mut late = packets(40, 110);
    late[109].padding_ms = 7;
    // Two pauses, and a part whose end is not played.
    let with_gaps = [packets(0, 30), packets(660, 1), packets(1000, 20), packets(1390, 40)].concat();
    let long = packets(1, 200);
    for packets in [late, with_gaps, long] {
        let mut copies = Vec::new();
        for input in recordings(&frames, &packets, 2400) {
            let recording = Recording::parse(Cursor::new(&input)).expect("parse");
            assert_eq!(recording.audio(), Some(AudioTrack::opus(HEAD)));
            assert_eq!(recording.frame_count(), 60);
            let last = packets.last().expect("a packet");
            let sound_end = (last.time_ms + 20 - last.padding_ms) * MS - 6_500_000;
            assert_eq!(recording.duration_ns(), sound_end.max(2400 * MS));

            let mut reader = recording.into_frames();
            let expected = merge(&frames, &packets);
            assert!(read_all(&mut reader) == expected);
            reader.rewind();
            assert!(read_all(&mut reader) == expected);

            let copy = copy(&input);
            let again = Recording::parse(Cursor::new(&copy)).expect("parse the copy");
            assert_eq!(again.duration_ns(), sound_end.max(2400 * MS));
            assert!(read_all(&mut again.into_frames()) == expected);
            assert!(self::copy(&copy) == copy);

            let file = File::read(copy);
            assert_eq!(file.kinds(), ["ftyp", "moov", "mdat"]);
            check_samples(&file, &file.indexed_samples_of(0), &frames, 2400);
            check_sound(&file, &file.indexed_samples_of(1), &packets, packets[0].time_ms);
            copies.push(file.bytes);
        }
        assert!(copies.iter().all(|copy| *copy == copies[0]));
    }
}

#[test]
fn tracks_can_be_read_alone() {
    let (frames, packets) = (small_frames(20, 10), packets(10, 40));
    let input = mux_sound(&frames, &packets, 800);
    let mut reader = Recording::parse(Cursor::new(&input)).expect("parse").into_frames();
    reader.set_track_enabled(Track::Audio, false);
    assert!(read_all(&mut reader) == merge(&frames, &[]));
    reader.set_track_enabled(Track::Audio, true);
    reader.set_track_enabled(Track::Video, false);
    assert!(read_all(&mut reader) == merge(&[], &packets));
    reader.set_track_enabled(Track::Video, true);
    reader.rewind();
    assert!(read_all(&mut reader) == merge(&frames, &packets));
}

#[test]
fn the_sound_follows_when_seeking() {
    let frames = small_frames(60, 20);
    for packets in [packets(10, 110), packets(1000, 60), packets(0, 10)] {
        for input in recordings(&frames, &packets, 2400) {
            let mut reader = Recording::parse(Cursor::new(&input)).expect("parse").into_frames();
            for (time_ms, keyframe_ms) in [(2399, 1600), (1599, 800), (5, 0), (800, 800)] {
                assert_eq!(reader.seek(time_ms * MS), Some(keyframe_ms * MS));
                let frames = &frames[usize::try_from(keyframe_ms / 40).expect("small number")..];
                let first = packets.partition_point(|packet| packet.time_ms + 20 <= keyframe_ms);
                assert!(read_all(&mut reader) == merge(frames, &packets[first..]), "{time_ms}");
            }
        }
    }
}

/// Times in WebM are in milliseconds, although packets can have a part of one.
#[test]
fn rounded_times_do_not_change_the_durations() {
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), sound_header()).expect("create muxer");
    write_with_sound(&mut muxer, &small_frames(1, 1), &[]);
    // Packets of 2.5 ms.
    let packet = [16 << 3 | 4, 1, 2, 3];
    for number in 0..400 {
        let time_ms = number * 5 / 2;
        muxer.write_frame(Frame::audio(time_ms * MS, &packet)).expect("write");
    }
    let file = File::read(muxer.finalize().expect("finalize").into_inner());
    assert!(file.indexed_samples_of(1).iter().all(|sample| sample.duration == 120));
}

/// A sample has 12 hours at most.
#[test]
fn the_sound_can_be_silent_for_days() {
    const DAY_MS: u64 = 24 * 3600 * 1000;

    let mut frames = small_frames(4, 1);
    for (day, frame) in (0..).zip(&mut frames) {
        // 6 hours at most between two frames.
        frame.time_ms = day * DAY_MS / 5;
    }
    let packets = [Packet::new(0), Packet::new(20), Packet::new(3 * DAY_MS)];
    for input in recordings(&frames, &packets, 3 * DAY_MS / 5 + 40) {
        for input in [copy(&input), input] {
            let mut reader = Recording::parse(Cursor::new(&input)).expect("parse").into_frames();
            let mut read = read_all(&mut reader);
            assert_eq!(read.len(), 4 + 3 + 5);
            // Silence between the packets.
            read.retain(|frame| frame.0 == Track::Video || frame.4.len() == 4);
            assert!(read == merge(&frames, &packets));
        }
    }
}

/// The screen can stay the same for a long time while there is sound.
#[test]
fn the_sound_does_not_wait_for_the_next_frame() {
    let mut muxer = Muxer::new_live(Pipe::default(), sound_header()).expect("create muxer");
    let frames = [small_frame(0, Some((640, 360))), small_frame(9000, None)];
    let packets = packets(0, 500);
    write_with_sound(&mut muxer, &frames[..1], &packets[..400]);
    let output = muxer.get_mut().bytes.clone();
    let written = File::read(output).fragments_of_tracks();
    let sound_count: usize = written.iter().map(|[_, sound, _]| sound.len()).sum();
    // By default, a fragment has one second at most.
    assert!(sound_count >= 350, "{sound_count}");
    assert!(written.iter().all(|[video, ..]| video.is_empty()));

    // The rest is as usual, also when the frame is written before its end is known.
    muxer.flush_until(8000 * MS).expect("flush");
    write_with_sound(&mut muxer, &[], &packets[400..450]);
    write_with_sound(&mut muxer, &frames[1..], &packets[450..]);
    let live = muxer.finalize_at(10_000 * MS).expect("finalize").bytes;
    let recording = Recording::parse(Cursor::new(&live)).expect("parse");
    assert!(read_all(&mut recording.into_frames()) == merge(&frames, &packets));
}

#[test]
fn invalid_sound_is_refused() {
    let packet = Packet::new(0);
    let mut muxer = Muxer::new_live(Pipe::default(), header()).expect("create muxer");
    write_with_sound(&mut muxer, &small_frames(1, 1), &[]);
    assert!(matches!(packet.write(&mut muxer), Err(MuxError::InvalidFrame(_))));

    let mut muxer = Muxer::new_live(Pipe::default(), sound_header()).expect("create muxer");
    assert!(matches!(packet.write(&mut muxer), Err(MuxError::InvalidFrame(_))));
    write_with_sound(&mut muxer, &[small_frame(100, Some((640, 360)))], &[]);
    assert!(matches!(
        Packet::new(99).write(&mut muxer),
        Err(MuxError::InvalidFrame(_))
    ));
    for data in [[].as_slice(), &[31 << 3 | 3], &[31 << 3 | 3, 7]] {
        let result = muxer.write_frame(Frame::audio(100 * MS, data));
        assert!(matches!(result, Err(MuxError::InvalidFrame(_))), "{data:?}");
    }
    Packet::new(100).write(&mut muxer).expect("write");
    let error = Packet::new(100).write(&mut muxer).expect_err("the same time");
    assert!(matches!(error, MuxError::NonMonotonicTimestamp { .. }));
    let error = Packet::new(u64::MAX / MS).write(&mut muxer).expect_err("too late");
    assert!(matches!(error, MuxError::TimestampOutOfRange));
    // The errors changed nothing.
    Packet::new(120).write(&mut muxer).expect("write");
    let live = muxer.finalize_at(140 * MS).expect("finalize").bytes;
    let mut reader = Recording::parse(Cursor::new(&live)).expect("parse").into_frames();
    assert_eq!(read_all(&mut reader).len(), 3);

    for head in [
        b"".as_slice(),
        &HEAD[..18],
        b"OpusHeaf\x01\x02\x38\x01\x80\xBB\0\0\0\0\0",
    ] {
        let mut header = header();
        header.audio = Some(AudioTrack::opus(head));
        let result = Muxer::new_live(Pipe::default(), header);
        assert!(matches!(result, Err(MuxError::InvalidHeader(_))));
    }
}

/// Checks the first bytes of a file, for every length: the frames of each track are the first ones.
fn check_truncations(input: &[u8], samples: &[ReadSample], frames: &[TestFrame], packets: &[Packet]) {
    for len in 0..input.len() {
        let recording = match Recording::parse(Cursor::new(&input[..len])) {
            Ok(recording) => recording,
            Err(ParseError::Truncated { .. }) => continue,
            Err(error) => panic!("{len} bytes: {error:?}"),
        };
        let mut read = read_all(&mut recording.into_frames());
        let expected = samples.iter().filter(|sample| sample.offset + sample.len <= len as u64);
        assert_eq!(read.len(), expected.count(), "{len} bytes");
        // The end of a sound that is cut short is played.
        if let Some(last) = read.iter_mut().filter(|frame| frame.0 == Track::Audio).last() {
            last.3 = 0;
        }
        for (track, all) in [(Track::Video, merge(frames, &[])), (Track::Audio, merge(&[], packets))] {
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
fn only_the_end_of_a_truncated_recording_is_lost() {
    let (frames, packets) = (small_frames(30, 10), packets(30, 58));
    let [finished, _, live] = recordings(&frames, &packets, 1200);
    let copy = copy(&finished);
    for input in [finished, copy] {
        let file = File::read(input);
        let samples = [file.indexed_samples_of(0), file.indexed_samples_of(1)].concat();
        check_truncations(&file.bytes, &samples, &frames, &packets);
    }
    let file = File::read(live);
    let samples = file.fragments_of_tracks().into_iter().flatten().flatten();
    check_truncations(&file.bytes, &samples.collect::<Vec<_>>(), &frames, &packets);
}

#[test]
fn a_finalization_can_stop_anywhere() {
    let (frames, packets) = (small_frames(30, 10), packets(30, 58));
    let mut muxer = Muxer::new_seekable(Journal::default(), sound_header()).expect("create muxer");
    write_with_sound(&mut muxer, &frames, &packets);
    muxer.flush_until(1200 * MS).expect("flush");
    let start_count = muxer.get_mut().writes.len();
    let writes = muxer.finalize_at(1200 * MS).expect("finalize").writes;
    let (start, steps) = writes.split_at(start_count);
    assert_eq!(steps.len(), 4);
    for (number, (offset, bytes)) in steps.iter().enumerate() {
        for len in 0..=bytes.len() {
            let partial = [(*offset, bytes[..len].to_vec())];
            let file = Journal::replay(start.iter().chain(&steps[..number]).chain(&partial));
            let recording = Recording::parse(Cursor::new(file)).expect("parse");
            let read = read_all(&mut recording.into_frames());
            assert!(read == merge(&frames, &packets), "{len} bytes of step {number}");
        }
    }
}

/// Input that counts the bytes that are read.
#[derive(Debug)]
struct Counted {
    input: Cursor<Vec<u8>>,
    count: Rc<Cell<usize>>,
}

impl Read for Counted {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let len = self.input.read(buffer)?;
        self.count.set(self.count.get() + len);
        Ok(len)
    }
}

impl Seek for Counted {
    fn seek(&mut self, target: SeekFrom) -> io::Result<u64> {
        self.input.seek(target)
    }
}

/// Frames are not needed to open a file that has an index: this would take long with a slow disk or network.
#[test]
fn opening_a_complete_file_does_not_read_its_frames() {
    let frames: Vec<_> = (0..20u64)
        .map(|number| {
            let mut frame = small_frame(number * 40, Some((640, 360)));
            frame.units[2].resize(300_000, 0x55);
            frame
        })
        .collect();
    let finished = mux_sound(&frames, &packets(0, 40), 800);
    let copy = copy(&finished);
    let finished_len = finished.len();
    let index_len = finished_len - usize::try_from(File::read(finished.clone()).one("mdat").payload.end).expect("size");
    for (input, is_complete) in [
        (finished.clone(), true),
        (copy, true),
        (finished[..finished_len - index_len].to_vec(), false),
    ] {
        let count = Rc::new(Cell::new(0));
        let input = Counted {
            input: Cursor::new(input),
            count: Rc::clone(&count),
        };
        let recording = Recording::parse(input).expect("parse");
        assert_eq!(recording.frame_count(), 20);
        // The input is read by blocks of 64 KiB. Fragments are read one by one.
        let expected = index_len + 3 * 65_536;
        assert_eq!(count.get() <= expected, is_complete, "{} bytes", count.get());
    }
}

/// Returns a file with one frame that has no edit list, then a sound with the given box between its header and its data.
fn foreign_file(edits: &[u32], format: &[u8; 4]) -> Vec<u8> {
    let mut file = mux_sound(&small_frames(1, 1), &packets(0, 3), 1000);
    let find = |file: &[u8], kind: &[u8; 4], number: usize| {
        let mut positions = (0..file.len() - 4).filter(|start| file[*start..].starts_with(kind));
        positions.nth(number).expect("a box") - 4
    };
    let format_offset = file
        .windows(4)
        .rposition(|kind| kind == b"Opus")
        .expect("a sample entry");
    file[format_offset..format_offset + 4].copy_from_slice(format);
    // The sizes of what contains the list, which comes after the data.
    let start = find(&file, b"edts", 0);
    let track = (0..start)
        .rev()
        .find(|start| file[start + 4..].starts_with(b"trak"))
        .expect("a track");
    let movie = (0..start)
        .rev()
        .find(|start| file[start + 4..].starts_with(b"moov"))
        .expect("a movie");
    let old_len = 8 + 8 + 8 + 12;
    let new = match edits {
        [] => Vec::new(),
        _ => make_box(b"edts", &[&make_box(b"elst", &[&ints(edits)])]),
    };
    file.splice(start..start + old_len, new.iter().copied());
    for offset in [track, movie] {
        let size = u32::from_be_bytes(file[offset..offset + 4].try_into().expect("4 bytes"));
        let new_len = u32::try_from(new.len()).expect("small box");
        file[offset..offset + 4].copy_from_slice(&(size - 36 + new_len).to_be_bytes());
    }
    file
}

#[test]
fn edit_lists_from_other_writers_tell_when_the_sound_starts() {
    const SPEED: u32 = 1 << 16;
    const EMPTY: u32 = u32::MAX;
    for (edits, times_ms) in [
        // Without the list, the sound starts at once.
        ([].as_slice(), [0, 20, 40].as_slice()),
        (&[0, 1, 90_000, 312, SPEED], &[0, 20, 40]),
        (&[0, 0], &[0, 20, 40]),
        (&[0, 2, 900, EMPTY, SPEED, 90_000, 312, SPEED], &[10, 30, 50]),
        (
            &[0, 3, 900, EMPTY, SPEED, 900, EMPTY, SPEED, 0, 312, SPEED],
            &[20, 40, 60],
        ),
        // The first packet is not played.
        (&[0, 1, 90_000, 312 + 960, SPEED], &[0, 20]),
        // On 64 bits.
        (&[1 << 24, 1, 0, 90_000, 0, 312, SPEED], &[0, 20, 40]),
        // Damaged.
        (&[0, 9, 900, EMPTY, SPEED], &[0, 20, 40]),
    ] {
        let file = foreign_file(edits, b"Opus");
        let mut reader = Recording::parse(Cursor::new(&file)).expect("parse").into_frames();
        reader.set_track_enabled(Track::Video, false);
        let times: Vec<_> = read_all(&mut reader).iter().map(|frame| frame.1 / MS).collect();
        assert_eq!(times, times_ms, "{edits:?}");

        // The copy has the packets that are not played too, since the decoder can need them.
        let copy = copy(&file);
        assert_eq!(File::read(copy.clone()).indexed_samples_of(1).len(), 3);
        let mut reader = Recording::parse(Cursor::new(&copy)).expect("parse").into_frames();
        reader.set_track_enabled(Track::Video, false);
        let times: Vec<_> = read_all(&mut reader).iter().map(|frame| frame.1 / MS).collect();
        assert_eq!(times, times_ms, "{edits:?}");
    }
}

#[test]
fn other_sound_codecs_are_ignored() {
    let file = foreign_file(&[0, 1, 90_000, 312, 1 << 16], b"mp4a");
    let recording = Recording::parse(Cursor::new(&file)).expect("parse");
    assert_eq!(recording.audio(), None);
    assert_eq!(read_all(&mut recording.into_frames()).len(), 1);
    assert_eq!(File::read(copy(&file)).all("moov/trak").len(), 1);
}
