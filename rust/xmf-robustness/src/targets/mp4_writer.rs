//! What writes MP4 files.

use std::cell::RefCell;
use std::io::{self, Cursor, Seek, SeekFrom, Write};
use std::rc::Rc;

use xmf_bitstream::av1::Packet;
use xmf_mp4::{AudioTrack, Codec, Frame, MovieHeader, MuxError, Muxer, Recording, Track, VideoTrack};

use crate::input::{Input, Packets};

const MS: u64 = 1_000_000;

/// The unit of the times of the video, rounded up.
const UNIT_NS: u64 = 11_112;

/// Bytes that are in the output before the file.
const ORIGIN: usize = 100;

const OPUS_HEAD: [u8; 19] = *b"OpusHead\x01\x02\x38\x01\x80\xBB\0\0\0\0\0";

/// Output that fails after some bytes, as when the disk is full or when the program is stopped.
#[derive(Debug, Clone)]
struct Output {
    data: Rc<RefCell<Vec<u8>>>,
    position: usize,
    /// Bytes that can still be written.
    left: usize,
}

impl Write for Output {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let len = bytes.len().min(self.left);
        if len == 0 && !bytes.is_empty() {
            return Err(io::ErrorKind::Other.into());
        }
        let mut data = self.data.borrow_mut();
        let end = self.position + len;
        if data.len() < end {
            data.resize(end, 0);
        }
        data[self.position..end].copy_from_slice(&bytes[..len]);
        self.position = end;
        self.left -= len;
        Ok(len)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Seek for Output {
    fn seek(&mut self, target: SeekFrom) -> io::Result<u64> {
        let position = match target {
            SeekFrom::Start(position) => Some(position),
            SeekFrom::End(offset) => (self.data.borrow().len() as u64).checked_add_signed(offset),
            SeekFrom::Current(offset) => (self.position as u64).checked_add_signed(offset),
        };
        let position = position.ok_or(io::ErrorKind::InvalidInput)?;
        self.position = usize::try_from(position).map_err(|_| io::ErrorKind::InvalidInput)?;
        Ok(position)
    }
}

/// A frame, a packet of sound or an event.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Sample {
    time_ns: u64,
    is_keyframe: bool,
    discard_padding_ns: u64,
    data: Vec<u8>,
}

impl Sample {
    fn new(frame: &Frame<'_>) -> Self {
        Self {
            time_ns: frame.timestamp_ns,
            is_keyframe: frame.is_keyframe,
            discard_padding_ns: frame.discard_padding_ns,
            data: frame.data.to_vec(),
        }
    }
}

/// The samples of the video, of the sound and of the events.
type Tracks = [Vec<Sample>; 3];

fn track_number(track: Track) -> usize {
    match track {
        Track::Video => 0,
        Track::Audio => 1,
        _ => 2,
    }
}

/// Reads all the samples, which must be valid and in order.
fn read_all(file: &[u8]) -> Tracks {
    let recording = Recording::parse(Cursor::new(file)).expect("it was parsed before");
    let mut frames = recording.into_frames();
    let mut tracks = Tracks::default();
    let mut last_ns = 0;
    while let Some(frame) = frames.next_frame().expect("the frame is valid") {
        assert!(frame.timestamp_ns >= last_ns, "the times are not in order");
        last_ns = frame.timestamp_ns;
        tracks[track_number(frame.track)].push(Sample::new(&frame));
    }
    tracks
}

/// Returns whether two pictures are the same, except for what the format moves or leaves out.
fn is_same(codec: Codec, written: &[u8], read: &[u8]) -> bool {
    match codec {
        Codec::H264 => units(written) == units(read),
        Codec::Av1 => {
            let mut sample = Vec::new();
            let packet = Packet::parse(written).expect("a damaged packet was accepted");
            packet.write_sample(&mut sample);
            sample == read
        }
        _ => written == read,
    }
}

/// Returns the units of a picture in H.264, without those that the format moves or leaves out.
fn units(data: &[u8]) -> Vec<&[u8]> {
    let codes = data.windows(3).enumerate().filter(|(_, bytes)| *bytes == [0, 0, 1]);
    let starts: Vec<_> = codes.map(|(position, _)| position).collect();
    let ends = starts.iter().skip(1).copied().chain([data.len()]);
    let units = starts.iter().zip(ends).map(|(start, end)| {
        let unit = &data[start + 3..end];
        &unit[..unit.iter().rposition(|byte| *byte != 0).map_or(0, |last| last + 1)]
    });
    let has_content = |unit: &&[u8]| !unit.is_empty() && !matches!(unit[0] & 0x1F, 7..=9 | 12);
    units.filter(has_content).collect()
}

/// Checks that the file has the first samples that were written, and at least `counts` of them.
fn check(codec: Codec, written: &Tracks, read: &Tracks, counts: [usize; 3], is_exact: bool) {
    let [video, audio, events] = read;
    for track in read {
        let is_ordered = track.windows(2).all(|pair| pair[0].time_ns < pair[1].time_ns);
        assert!(is_ordered, "two samples have the same time");
    }
    assert!(video.len() <= written[0].len(), "more frames than were written");
    for (written, read) in written[0].iter().zip(video) {
        assert_eq!(written.is_keyframe, read.is_keyframe, "a key frame");
        assert!(is_same(codec, &written.data, &read.data), "the data of a frame");
        assert!(read.time_ns + UNIT_NS > written.time_ns, "a frame comes too early");
        assert!(
            !is_exact || read.time_ns < written.time_ns + UNIT_NS,
            "a frame comes too late"
        );
    }

    // A long pause has packets of silence.
    let mut rest = written[1].iter().peekable();
    for packet in audio {
        match rest.next_if(|written| written.data == packet.data) {
            Some(written) => assert!(packet.time_ns + 2 * MS > written.time_ns, "a packet comes too early"),
            None => assert_eq!(packet.data, [0xFC, 0xFF, 0xFE], "another packet of sound"),
        }
    }

    assert!(events.len() <= written[2].len(), "more events than were written");
    for (written, read) in written[2].iter().zip(events) {
        assert_eq!(written.data, read.data, "an event");
        assert!(read.time_ns + UNIT_NS > written.time_ns, "an event comes too early");
    }

    let found = [video.len(), written[1].len() - rest.count(), events.len()];
    let is_complete = found.iter().zip(counts).all(|(found, count)| *found >= count);
    assert!(is_complete, "{found:?} samples instead of {counts:?}");
}

fn read_header(input: &mut Input<'_>, options: u8) -> MovieHeader {
    let codec = match options & 32 {
        0 => Codec::H264,
        _ => [Codec::Av1, Codec::Vp9, Codec::Vp8][usize::from(input.byte() % 3)],
    };
    let mut header = MovieHeader::new(VideoTrack::new(codec));
    header.audio = (options & 2 != 0).then(|| AudioTrack::opus(OPUS_HEAD));
    header.events = options & 4 != 0;
    header.max_fragment_duration_ns = u64::from(input.byte()) * 10 * MS;
    header.max_fragment_bytes = usize::from(input.u16()) * 16;
    for _ in 0..options >> 6 {
        let (name_len, value_len) = (input.byte(), input.byte());
        let mut text = |len: u8| String::from_utf8_lossy(input.take(len.into())).into_owned();
        header.tags.push((text(name_len), text(value_len)));
    }
    header
}

fn check_tags(written: &[(String, String)], read: &[(String, String)]) {
    for tag in read {
        assert!(written.contains(tag), "another tag");
        assert_eq!(read.iter().filter(|(name, _)| *name == tag.0).count(), 1);
    }
    for (name, _) in written {
        assert!(read.iter().any(|(other, _)| other == name), "a tag is not there");
    }
}

/// What was given to the muxer.
#[derive(Debug, Default)]
struct Written {
    /// The samples that it accepted. Their times are from the first one.
    tracks: Tracks,
    origin_ns: Option<u64>,
    /// How many of them a failure cannot lose.
    safe: [usize; 3],
    /// Whether some frames can have a later time: those that are too close, or that come after a flush.
    has_moved: bool,
}

impl Written {
    fn add(&mut self, frame: &Frame<'_>) {
        let mut sample = Sample::new(frame);
        sample.time_ns -= *self.origin_ns.get_or_insert(frame.timestamp_ns);
        let track = &mut self.tracks[track_number(frame.track)];
        self.has_moved |= track
            .last()
            .is_some_and(|last| sample.time_ns < last.time_ns + 2 * UNIT_NS);
        track.push(sample);
    }

    fn set_safe(&mut self) {
        self.safe = [0, 1, 2].map(|track: usize| self.tracks[track].len());
    }
}

/// Makes the calls until the end, or until the output fails. Returns the time of the last one, or `None` after a failure.
fn write(muxer: &mut Muxer<Output>, written: &mut Written, start_ns: u64, calls: Packets<'_>) -> Option<u64> {
    let mut time_ns = start_ns;
    for (kind, data) in calls {
        let step = u64::from(kind >> 3);
        let kind = kind & 7;
        time_ns = match kind {
            5 if step < 8 => time_ns.saturating_sub(step * 10 * MS),
            // Hours, for the longest durations.
            5 => time_ns.saturating_add(step << 40),
            6 => time_ns.saturating_add(step * 1_000),
            _ => time_ns.saturating_add(step * 5 * MS),
        };
        let mut frame = match kind {
            0 | 1 | 5 | 6 => Frame::video(time_ns, kind == 1, data),
            _ => Frame::audio(time_ns, data),
        };
        match kind {
            3 => frame.track = Track::Events,
            7 => frame.discard_padding_ns = step * MS,
            _ => {}
        }
        let result = if kind == 4 {
            muxer.flush_until(time_ns)
        } else {
            muxer.write_frame(frame)
        };
        match result {
            Ok(()) if kind == 4 => {
                written.set_safe();
                written.has_moved = true;
            }
            Ok(()) => written.add(&frame),
            Err(MuxError::Io(_)) => return None,
            Err(MuxError::AlreadyFailed) => panic!("it did not fail before"),
            // Only this sample is ignored.
            Err(_) => {}
        }
    }
    Some(time_ns)
}

/// Writes samples in any order, until the end or until the output fails. Then reads the file.
pub(crate) fn mp4_writer(data: &[u8]) {
    let mut input = Input(data);
    let options = input.byte();
    let is_live = options & 1 != 0;
    let end = input.byte();
    let limit = usize::from(input.u16());
    let can_fail_early = options & 8 != 0;
    let can_fail_at_the_end = options & 16 != 0;
    let header = read_header(&mut input, options);
    let tags = header.tags.clone();
    let codec = header.video.codec;
    let output = Output {
        data: Rc::new(RefCell::new(vec![0; ORIGIN])),
        position: ORIGIN,
        left: if can_fail_early { limit } else { usize::MAX },
    };
    let file = Rc::clone(&output.data);
    let muxer = if is_live {
        Muxer::new_live(output, header)
    } else {
        Muxer::new_seekable(output, header)
    };
    let Ok(mut muxer) = muxer else {
        assert!(tags.iter().any(|(name, _)| name.is_empty()), "the header is valid");
        return;
    };

    let mut written = Written::default();
    if let Some(time_ns) = write(&mut muxer, &mut written, u64::from(end) * MS, Packets(input)) {
        if can_fail_at_the_end {
            muxer.get_mut().left = limit;
        }
        let result = match end % 3 {
            0 => muxer.finalize(),
            1 => muxer.finalize_at(time_ns),
            _ => muxer.finalize_at(time_ns.saturating_add(u64::from(end) << 36)),
        };
        match result {
            Ok(_) => written.set_safe(),
            Err(MuxError::NoFrames) => assert!(written.tracks[0].is_empty(), "there are frames"),
            Err(MuxError::Io(_)) => {}
            Err(error) => panic!("cannot finish: {error}"),
        }
    } else {
        assert!(matches!(muxer.flush_until(u64::MAX), Err(MuxError::AlreadyFailed)));
        assert!(matches!(muxer.finalize(), Err(MuxError::AlreadyFailed)));
    }

    let file = &file.borrow()[ORIGIN..];
    let Ok(recording) = Recording::parse(Cursor::new(file)) else {
        assert_eq!(written.safe, [0; 3], "the file cannot be read");
        return;
    };
    check_tags(&tags, recording.tags());
    let read = read_all(file);
    assert_eq!(recording.codec(), codec);
    check(codec, &written.tracks, &read, written.safe, !written.has_moved);
    match recording.remux(Vec::new()) {
        Ok(copy) => assert!(read_all(&copy) == read, "the copy has other samples"),
        Err(error) => assert!(read[0].is_empty(), "cannot copy: {error}"),
    }
}
