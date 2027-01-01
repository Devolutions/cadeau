//! Muxer for seekable files and live streams.

use std::io::{self, Seek, SeekFrom, Write};
use std::{error, fmt};

use crate::boxes::{kind, large_box_header, put_box, to_u32, BOX_HEADER_LEN, LARGE_BOX_HEADER_LEN};
use crate::codec::{encode_entry, Packager};
use crate::event;
use crate::fragment::{encode_header, Part, TrackFragment};
use crate::header::{MovieHeader, MAX_FRAGMENT_BYTES};
use crate::index::{SampleIndex, MAX_SAMPLES, MAX_SAMPLE_DURATION};
use crate::movie::{
    encode_date, encode_file_type, encode_fragmented_movie, encode_movie, track_id, TrackHeader, TrackKind,
};
use crate::opus;

/// Units per second of the times in the file.
///
/// Milliseconds, the 90 kHz clock of video streams, and the usual frame rates, 30000/1001 included, are all exact.
const TIMESCALE: u32 = 90_000;

/// Largest frame. Its size with lengths instead of start codes, and with parameter sets, is still below 2 GiB.
const MAX_FRAME_LEN: usize = MAX_FRAGMENT_BYTES;

/// Longest duration of the last frame when its end is not known: 100 ms.
const MAX_GUESSED_DURATION: u64 = 9_000;

/// Packets of sound that are this close to the end of the previous one follow it, in samples: 1 ms.
///
/// Times that were rounded to milliseconds would otherwise change all the durations.
const MAX_AUDIO_JITTER: u64 = 48;

/// Limit on the number of samples that fill a pause, each of them as long as possible. The pause then is of several weeks.
const MAX_FILLERS: u64 = 64;

/// Error returned by a [`Muxer`].
#[derive(Debug)]
#[non_exhaustive]
pub enum MuxError {
    /// The output failed. What was written so far may be incomplete, and the muxer cannot be used anymore.
    Io(io::Error),
    /// The header cannot be written.
    InvalidHeader(&'static str),
    /// The frame cannot be written.
    InvalidFrame(&'static str),
    /// The frame is not after the previous one.
    NonMonotonicTimestamp {
        /// Timestamp of the last frame accepted, in nanoseconds.
        previous_ns: u64,
        /// Timestamp of the rejected frame, in nanoseconds.
        timestamp_ns: u64,
    },
    /// The frame is more than 6 hours after the previous one, which players do not support.
    TimestampOutOfRange,
    /// The file has reached the limit of 2^26 frames.
    TooManyFrames,
    /// An earlier call failed while writing, hence the output is incomplete and nothing more can be written.
    AlreadyFailed,
    /// The recording was finalized without any frame.
    NoFrames,
}

impl fmt::Display for MuxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(_) => write!(f, "failed to write the output"),
            Self::InvalidHeader(reason) => write!(f, "invalid header: {reason}"),
            Self::InvalidFrame(reason) => write!(f, "invalid frame: {reason}"),
            Self::NonMonotonicTimestamp {
                previous_ns,
                timestamp_ns,
            } => write!(
                f,
                "frame at {timestamp_ns} ns is not after the previous one at {previous_ns} ns"
            ),
            Self::TimestampOutOfRange => write!(f, "frame is too long after the previous one"),
            Self::TooManyFrames => write!(f, "too many frames"),
            Self::AlreadyFailed => write!(f, "an earlier write failed"),
            Self::NoFrames => write!(f, "no frames to write"),
        }
    }
}

impl error::Error for MuxError {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for MuxError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Track of a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Track {
    /// The video.
    Video,
    /// The sound.
    Audio,
    /// The events: see [`Muxer::write_event`].
    Events,
}

/// Encoded frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Frame<'data> {
    /// Track that has the frame.
    pub track: Track,
    /// Presentation time, in nanoseconds.
    ///
    /// For Opus, this is the time that the packet would have if the decoder added no delay, as in WebM.
    pub timestamp_ns: u64,
    /// Whether decoding can start at this frame.
    pub is_keyframe: bool,
    /// Sound to drop at the end of the packet, in nanoseconds. Only the last packet of a sound has some.
    pub discard_padding_ns: u64,
    /// Encoded data, in the form that the documentation of its [`Codec`](crate::Codec) or
    /// [`AudioCodec`](crate::AudioCodec) gives. For an event, it is what [`event`](Self::event) reads.
    pub data: &'data [u8],
}

impl<'data> Frame<'data> {
    /// Creates a frame of the video track.
    #[must_use]
    pub const fn video(timestamp_ns: u64, is_keyframe: bool, data: &'data [u8]) -> Self {
        Self {
            track: Track::Video,
            timestamp_ns,
            is_keyframe,
            discard_padding_ns: 0,
            data,
        }
    }

    /// Creates a packet of the sound track.
    #[must_use]
    pub const fn audio(timestamp_ns: u64, data: &'data [u8]) -> Self {
        Self {
            track: Track::Audio,
            timestamp_ns,
            is_keyframe: true,
            discard_padding_ns: 0,
            data,
        }
    }

    /// Returns the kind and the text of an event, or `None` if this is another frame.
    #[must_use]
    pub fn event(&self) -> Option<(&'data str, &'data str)> {
        event::split(self.data).filter(|_| self.track == Track::Events)
    }
}

/// Writes an MP4 file or stream.
///
/// Frames are written by fragments, which are readable without the rest of the file. A fragment ends before a key frame,
/// or when it reaches one of the limits in [`MovieHeader`]. Since a frame lasts until the next one, the last fragment is
/// only written when a frame comes after it, or by [`flush_until`](Self::flush_until). The output is flushed after each
/// fragment.
///
/// Nothing is written before the first frame. Times are relative to it, so that the file starts at zero.
///
/// The sound comes with the frames, in the order of their times. While it goes on without a new frame, fragments are
/// written too, without the last frame.
#[derive(Debug)]
pub struct Muxer<W> {
    writer: W,
    /// What only a seekable output has.
    seekable: Option<SeekableState<W>>,
    /// Bytes written so far.
    position: u64,
    header: MovieHeader,
    packager: Packager,
    /// Present once the start of the file is written.
    track: Option<TrackHeader>,
    audio: Option<Box<ExtraTrack>>,
    events: Option<Box<ExtraTrack>>,
    fragment: TrackFragment,
    /// When the current fragment starts, in units of the time scale.
    fragment_start: u64,
    sequence_number: u32,
    clock: Option<Clock>,
    /// Last sample, kept to reuse its memory.
    sample: Vec<u8>,
    /// Whether a call failed after it changed the output or the state, which cannot be trusted anymore.
    has_failed: bool,
}

#[derive(Debug)]
struct SeekableState<W> {
    /// Overwrites bytes already written.
    patch: PatchFn<W>,
    /// Position of the first byte of the file in the output.
    origin: u64,
    /// Position of the box that becomes the start of the media data.
    placeholder_offset: u64,
    index: SampleIndex,
}

/// Track besides the video. Its times are in units of its own time scale, from the first frame.
#[derive(Debug)]
struct ExtraTrack {
    header: TrackHeader,
    fragment: TrackFragment,
    /// Only for a seekable output.
    index: SampleIndex,
    last: Option<LastSample>,
    /// Sample without any content, for the pauses that are longer than a sample can be.
    filler: Option<Vec<u8>>,
}

#[derive(Debug, Clone, Copy)]
struct LastSample {
    timestamp_ns: u64,
    start: u64,
    end: u64,
}

impl ExtraTrack {
    fn new(header: TrackHeader, filler: Option<Vec<u8>>) -> Box<Self> {
        Box::new(Self {
            header,
            fragment: TrackFragment::default(),
            index: SampleIndex::default(),
            last: None,
            filler,
        })
    }

    /// Returns the start of a new sample, if it can be accepted. It is the end of the last one if they are close enough.
    fn next_start(&self, timestamp_ns: u64, start: u64, max_jitter: u64, can_be_equal: bool) -> Result<u64, MuxError> {
        let Some(last) = self.last else {
            return Ok(start);
        };
        if timestamp_ns < last.timestamp_ns || (timestamp_ns == last.timestamp_ns && !can_be_equal) {
            return Err(MuxError::NonMonotonicTimestamp {
                previous_ns: last.timestamp_ns,
                timestamp_ns,
            });
        }
        // A sample that is written cannot become shorter.
        let is_written = self.fragment.is_empty();
        let start = if start.abs_diff(last.end) <= max_jitter || (is_written && start < last.end) {
            last.end
        } else {
            start.max(last.start + 1)
        };
        let max_duration = match self.filler {
            Some(_) => MAX_SAMPLE_DURATION * MAX_FILLERS,
            None => MAX_SAMPLE_DURATION,
        };
        if start - last.start > max_duration {
            return Err(MuxError::TimestampOutOfRange);
        }
        Ok(start)
    }

    /// Makes the last sample end at `end`.
    fn finish_last_sample(&mut self, end: u64) -> Result<(), MuxError> {
        let Some(last) = &mut self.last else {
            return Ok(());
        };
        while last.end != end {
            let sample_end = end.min(last.start + MAX_SAMPLE_DURATION);
            match self.fragment.samples.last_mut() {
                Some(sample) => sample.duration = to_duration(sample_end - last.start)?,
                None => self.index.extend_last_sample(sample_end - last.end),
            }
            last.end = sample_end;
            if let Some(filler) = self.filler.as_ref().filter(|_| sample_end < end) {
                self.fragment.push(sample_end, 1, true, filler);
                (last.start, last.end) = (sample_end, sample_end + 1);
            }
        }
        Ok(())
    }

    /// Makes the last sample longer in the index, if it ends before `end`.
    fn extend_until(&mut self, end: u64) {
        if let Some(last) = &self.last {
            self.index.extend_last_sample(end.saturating_sub(last.end));
        }
    }

    fn push(&mut self, timestamp_ns: u64, start: u64, duration: u32, data: &[u8]) {
        if self.last.is_none() {
            self.header.start = i64::try_from(start).unwrap_or(i64::MAX);
        }
        self.last = Some(LastSample {
            timestamp_ns,
            start,
            end: start + u64::from(duration),
        });
        self.fragment.push(start, duration, true, data);
    }
}

type PatchFn<W> = fn(&mut W, u64, &[u8], u64) -> io::Result<()>;

/// Times of the last frame. The ones in units of the time scale are relative to the first frame.
#[derive(Debug, Clone, Copy)]
struct Clock {
    origin_ns: u64,
    last_ns: u64,
    last: u64,
    /// Duration of the frame before the last one.
    previous_duration: Option<u64>,
    /// End of the last frame, when it was written before the next one was known.
    written_end: Option<u64>,
}

impl Clock {
    /// Converts a timestamp. Each one is rounded separately, so that errors do not add up.
    ///
    /// Rounding to the nearest unit gives the original value when the timestamp was itself converted from 90 kHz.
    fn convert(&self, timestamp_ns: u64) -> u64 {
        from_ns(timestamp_ns.saturating_sub(self.origin_ns), TIMESCALE)
    }

    /// Returns the duration of the last frame if it is shown until `end_ns`.
    fn duration_until(&self, end_ns: u64) -> u64 {
        self.convert(end_ns)
            .saturating_sub(self.last)
            .clamp(1, MAX_SAMPLE_DURATION)
    }
}

impl<W: Write + Seek> Muxer<W> {
    /// Creates a muxer for a seekable output, starting at its current position.
    ///
    /// [`finalize`](Self::finalize) then changes it to a plain MP4 file, with an index of all its frames. Until then,
    /// it is a fragmented MP4 file, that most players can open, and that [`remux_file`](crate::remux_file) can repair.
    ///
    /// # Errors
    ///
    /// Fails when the header is invalid, or when the position of the output cannot be read.
    pub fn new_seekable(mut writer: W, header: MovieHeader) -> Result<Self, MuxError> {
        let origin = writer.stream_position()?;
        Self::new(
            writer,
            header,
            Some(SeekableState {
                patch,
                origin,
                placeholder_offset: 0,
                index: SampleIndex::default(),
            }),
        )
    }
}

/// Converts a duration to the nearest unit.
fn from_ns(duration_ns: u64, timescale: u32) -> u64 {
    let units = (u128::from(duration_ns) * u128::from(timescale) + 500_000_000) / 1_000_000_000;
    u64::try_from(units).unwrap_or(u64::MAX)
}

fn patch<W: Write + Seek>(writer: &mut W, offset: u64, bytes: &[u8], end: u64) -> io::Result<()> {
    writer.seek(SeekFrom::Start(offset))?;
    writer.write_all(bytes)?;
    writer.seek(SeekFrom::Start(end))?;
    Ok(())
}

impl<W: Write> Muxer<W> {
    /// Creates a muxer for an output that is only written forward.
    ///
    /// The result is a fragmented MP4 stream without a duration or an index, for players and for Media Source Extensions.
    ///
    /// # Errors
    ///
    /// Fails when the header is invalid.
    pub fn new_live(writer: W, header: MovieHeader) -> Result<Self, MuxError> {
        Self::new(writer, header, None)
    }

    fn new(writer: W, header: MovieHeader, seekable: Option<SeekableState<W>>) -> Result<Self, MuxError> {
        header.validate()?;
        let head = header.audio.as_ref().and_then(|audio| audio.opus_head());
        let audio = head.map(|head| ExtraTrack::new(TrackHeader::opus(&head), opus::silence(&head)));
        let events = header.events.then(|| {
            let filler = event::EMPTY_SAMPLE.to_vec();
            ExtraTrack::new(TrackHeader::events(TIMESCALE), Some(filler))
        });
        Ok(Self {
            writer,
            seekable,
            position: 0,
            packager: Packager::new(header.video.codec, header.video.colour),
            header,
            track: None,
            audio,
            events,
            fragment: TrackFragment::default(),
            fragment_start: 0,
            sequence_number: 1,
            clock: None,
            sample: Vec::new(),
            has_failed: false,
        })
    }

    /// Returns the output, for instance to flush it.
    pub fn get_mut(&mut self) -> &mut W {
        &mut self.writer
    }

    /// Writes a frame, or a packet of sound.
    ///
    /// The first frame must be a key frame, and each frame must be later than the previous one. An encoder expects that
    /// all its frames are kept, so a recorder must correct its timestamps before it encodes, rather than drop a frame
    /// rejected here: for instance, use the previous timestamp plus one millisecond when the clock did not advance.
    ///
    /// The sound cannot start before the first frame. Each packet follows the previous one if its time is right within one
    /// millisecond. Otherwise there is a silence before it, or the end of the previous one is not played.
    ///
    /// # Errors
    ///
    /// - [`MuxError::InvalidFrame`], [`MuxError::NonMonotonicTimestamp`], [`MuxError::TimestampOutOfRange`] and
    ///   [`MuxError::TooManyFrames`]: the frame is ignored, and the muxer can still be used.
    /// - [`MuxError::Io`] when the output fails: it is incomplete, and every later call returns
    ///   [`MuxError::AlreadyFailed`].
    pub fn write_frame(&mut self, frame: Frame<'_>) -> Result<(), MuxError> {
        if self.has_failed {
            return Err(MuxError::AlreadyFailed);
        }
        if frame.data.is_empty() {
            return Err(MuxError::InvalidFrame("the frame is empty"));
        }
        if frame.data.len() > MAX_FRAME_LEN {
            return Err(MuxError::InvalidFrame("the frame is too large"));
        }
        if self.seekable.is_some() && self.sample_count() >= MAX_SAMPLES {
            return Err(MuxError::TooManyFrames);
        }
        match frame.track {
            Track::Video => self.write_video(frame),
            Track::Audio => self.write_audio(frame),
            Track::Events => {
                let event = frame.event().ok_or(MuxError::InvalidFrame("the event is invalid"))?;
                self.write_event(frame.timestamp_ns, event.0, event.1)
            }
        }
    }

    /// Writes an event, such as a change of window. Players do not show it.
    ///
    /// The kind is one line. The events come with the frames, in the order of their times. Those that have the same time are
    /// moved by a few microseconds, since the format does not allow this.
    ///
    /// # Errors
    ///
    /// Same as [`write_frame`](Self::write_frame). [`MuxError::InvalidFrame`] is also for an event whose kind and text have more
    /// than 65,534 bytes together, whose kind is not a line, or that comes before the first frame.
    pub fn write_event(&mut self, timestamp_ns: u64, kind: &str, text: &str) -> Result<(), MuxError> {
        if self.has_failed {
            return Err(MuxError::AlreadyFailed);
        }
        if self.seekable.is_some() && self.sample_count() >= MAX_SAMPLES {
            return Err(MuxError::TooManyFrames);
        }
        let Some(events) = &self.events else {
            return Err(MuxError::InvalidFrame("there is no track for events"));
        };
        if kind.is_empty() || kind.contains(['\r', '\n']) {
            return Err(MuxError::InvalidFrame("the kind of an event is not a line"));
        }
        let data = [kind, "\n", text].concat();
        let sample = event::to_sample(data.as_bytes()).ok_or(MuxError::InvalidFrame("the event is too long"))?;
        let Some(clock) = self.clock.filter(|clock| timestamp_ns >= clock.origin_ns) else {
            return Err(MuxError::InvalidFrame("the event is before the first frame"));
        };
        let time = clock.convert(timestamp_ns);
        let start = events.next_start(timestamp_ns, time, 0, true)?;

        // Stays set when one of the next steps fails.
        self.has_failed = true;
        if self.is_fragment_empty() {
            self.fragment_start = time;
        }
        if let Some(events) = &mut self.events {
            events.finish_last_sample(start)?;
        }
        self.make_room(clock, time, sample.len())?;
        if let Some(events) = &mut self.events {
            // It lasts until the next one.
            events.push(timestamp_ns, start, 1, &sample);
        }
        self.has_failed = false;
        Ok(())
    }

    /// Number of samples of all the tracks, for a seekable output.
    fn sample_count(&self) -> usize {
        let video = self.seekable.as_ref().map_or(0, |state| state.index.sizes().len()) + self.fragment.samples.len();
        let others = self.extra_tracks();
        let others = others.map(|track| track.index.sizes().len() + track.fragment.samples.len());
        video + others.sum::<usize>()
    }

    /// The tracks besides the video, in the order of the file.
    fn extra_tracks(&self) -> impl Iterator<Item = &ExtraTrack> {
        [&self.audio, &self.events].into_iter().flatten().map(Box::as_ref)
    }

    /// Returns the description of the fragments that follow.
    fn encode_description(&self, video: &TrackHeader) -> Vec<u8> {
        let others = self.extra_tracks().map(|track| &track.header);
        let tracks: Vec<_> = [video].into_iter().chain(others).collect();
        encode_fragmented_movie(
            &tracks,
            &self.header.tags,
            &self.header.covers,
            encode_date(self.header.date_utc_ns),
        )
    }

    fn write_video(&mut self, frame: Frame<'_>) -> Result<(), MuxError> {
        if self.clock.is_none() && !frame.is_keyframe {
            return Err(MuxError::InvalidFrame("the first frame is not a key frame"));
        }
        let clock = self.advance_clock(frame.timestamp_ns)?;

        let description = self
            .packager
            .package(frame.data, frame.is_keyframe, &mut self.sample)
            .map_err(MuxError::InvalidFrame)?;

        // Stays set when one of the next steps fails.
        self.has_failed = true;
        self.finish_last_frame(clock)?;
        self.clock = Some(clock);
        if !self.is_fragment_empty()
            && (frame.is_keyframe || self.is_fragment_full(clock.last, self.fragment.data.len() + self.sample.len()))
        {
            self.write_fragment()?;
        }
        if let Some(description) = description {
            let is_first = self.track.is_none();
            let size = self.header.video.size.filter(|_| is_first).unwrap_or(description.size);
            let entry = encode_entry(&description, size, self.header.video.colour);
            let track = TrackHeader::video(self.header.video.codec, TIMESCALE, entry);
            if is_first {
                self.write_start(track)?;
            } else if self.seekable.is_none() {
                // Media Source Extensions expect a new description. Other players ignore it, and use the frames.
                let movie = self.encode_description(&track);
                self.write(&movie)?;
            }
        }

        if self.is_fragment_empty() {
            self.fragment_start = clock.last;
        }
        // The duration is known later.
        self.fragment.push(clock.last, 0, frame.is_keyframe, &self.sample);
        self.has_failed = false;
        Ok(())
    }

    fn write_audio(&mut self, frame: Frame<'_>) -> Result<(), MuxError> {
        let Some(audio) = &self.audio else {
            return Err(MuxError::InvalidFrame("there is no sound track"));
        };
        let len = opus::packet_len(frame.data).ok_or(MuxError::InvalidFrame("the packet of sound is invalid"))?;
        let Some(clock) = self.clock.filter(|clock| frame.timestamp_ns >= clock.origin_ns) else {
            return Err(MuxError::InvalidFrame("the sound is before the first frame"));
        };
        let start = from_ns(frame.timestamp_ns - clock.origin_ns, opus::TIMESCALE);
        let start = audio.next_start(frame.timestamp_ns, start, MAX_AUDIO_JITTER, false)?;
        let padding = u32::try_from(from_ns(frame.discard_padding_ns, opus::TIMESCALE)).unwrap_or(u32::MAX);
        let duration = len.saturating_sub(padding).max(1);

        // Stays set when one of the next steps fails.
        self.has_failed = true;
        let time = clock.convert(frame.timestamp_ns);
        if self.is_fragment_empty() {
            self.fragment_start = time;
        }
        if let Some(audio) = &mut self.audio {
            audio.finish_last_sample(start)?;
        }
        self.make_room(clock, time, frame.data.len())?;
        if let Some(audio) = &mut self.audio {
            audio.push(frame.timestamp_ns, start, duration, frame.data);
        }
        self.has_failed = false;
        Ok(())
    }

    /// Writes the current fragment if it is too full for a sample of `len` bytes at `time`, in a track besides the video.
    ///
    /// The last frame is not in the fragment, since its end is not known.
    fn make_room(&mut self, clock: Clock, time: u64, len: usize) -> Result<(), MuxError> {
        let last_len = self.fragment.samples.last().map_or(0, |sample| sample.len as usize);
        if self.is_fragment_full(time, self.fragment.data.len() - last_len + len) {
            let held = self.fragment.split_last(clock.last);
            self.write_fragment()?;
            self.fragment = held;
            self.fragment_start = time;
        }
        Ok(())
    }

    /// Writes the frames received so far, without waiting for the next one. The last frame is shown until `end_ns`.
    ///
    /// This is for a recorder that gets no new frame because the screen does not change: a crash then loses nothing, and
    /// live viewers see the last frame. Does nothing when all the frames are already written.
    ///
    /// The next frame starts at `end_ns` at the earliest: its timestamp is increased if needed. If it starts later, the
    /// file has the correct duration, but a live stream has a gap.
    ///
    /// # Errors
    ///
    /// Same as [`write_frame`](Self::write_frame) when the output fails.
    pub fn flush_until(&mut self, end_ns: u64) -> Result<(), MuxError> {
        if self.has_failed {
            return Err(MuxError::AlreadyFailed);
        }
        let Some(clock) = self.clock.filter(|_| !self.is_fragment_empty()) else {
            return Ok(());
        };
        self.has_failed = true;
        self.write_last_fragment(clock.duration_until(end_ns))?;
        self.has_failed = false;
        Ok(())
    }

    /// Writes what was received so far, except the last frame, because its end is not known yet.
    ///
    /// Unlike [`flush_until`](Self::flush_until), this never makes a gap in a live stream. To show the last frame, write it
    /// again with a later time.
    ///
    /// # Errors
    ///
    /// Same as [`write_frame`](Self::write_frame) when the output fails.
    pub fn flush_finished(&mut self) -> Result<(), MuxError> {
        if self.has_failed {
            return Err(MuxError::AlreadyFailed);
        }
        let Some(clock) = self.clock else {
            return Ok(());
        };
        self.has_failed = true;
        let held = self.fragment.split_last(clock.last);
        self.write_fragment()?;
        self.fragment = held;
        self.fragment_start = clock.last;
        self.has_failed = false;
        Ok(())
    }

    /// Writes the remaining frames and, for a seekable output, the index. Then flushes the output.
    ///
    /// The last frame is shown as long as the previous one, but at most 100 ms.
    ///
    /// A recording that is dropped without being finalized is still readable, up to its last fragment. This includes one
    /// whose finalization is interrupted, at any point.
    ///
    /// # Errors
    ///
    /// Fails when no frame was written, when the output fails, or when an earlier call failed while writing.
    pub fn finalize(self) -> Result<W, MuxError> {
        self.finish(None)
    }

    /// Same as [`finalize`](Self::finalize), but the last frame is shown until `end_ns`.
    ///
    /// A time that is not after the last frame gives it the shortest duration.
    ///
    /// # Errors
    ///
    /// Same as [`finalize`](Self::finalize).
    pub fn finalize_at(self, end_ns: u64) -> Result<W, MuxError> {
        self.finish(Some(end_ns))
    }

    fn finish(mut self, end_ns: Option<u64>) -> Result<W, MuxError> {
        if self.has_failed {
            return Err(MuxError::AlreadyFailed);
        }
        let clock = self.clock.ok_or(MuxError::NoFrames)?;
        if self.fragment.is_empty() {
            // The last frame was written by `flush_until`. It can only become longer.
            if let (Some(state), Some(written_end), Some(end_ns)) = (&mut self.seekable, clock.written_end, end_ns) {
                let end = clock.last + clock.duration_until(end_ns);
                state.index.extend_last_sample(end.saturating_sub(written_end));
            }
            self.write_fragment()?;
        } else {
            let duration = match end_ns {
                Some(end_ns) => clock.duration_until(end_ns),
                None => clock
                    .previous_duration
                    .map_or(MAX_GUESSED_DURATION, |duration| duration.min(MAX_GUESSED_DURATION)),
            };
            self.write_last_fragment(duration)?;
        }
        // The last event lasts until the end of the video.
        if let (Some(events), Some(state)) = (&mut self.events, &self.seekable) {
            events.extend_until(state.index.duration());
        }
        self.write_index()?;
        self.writer.flush()?;
        Ok(self.writer)
    }

    /// Returns the clock for a frame at `timestamp_ns`, if it can be accepted.
    fn advance_clock(&self, timestamp_ns: u64) -> Result<Clock, MuxError> {
        let Some(clock) = &self.clock else {
            return Ok(Clock {
                origin_ns: timestamp_ns,
                last_ns: timestamp_ns,
                last: 0,
                previous_duration: None,
                written_end: None,
            });
        };
        if timestamp_ns <= clock.last_ns {
            return Err(MuxError::NonMonotonicTimestamp {
                previous_ns: clock.last_ns,
                timestamp_ns,
            });
        }
        // Timestamps that are closer than the time scale can tell still make different times.
        let earliest = clock.written_end.unwrap_or(clock.last + 1);
        let current = clock.convert(timestamp_ns).max(earliest);
        let duration = current - clock.last;
        if duration > MAX_SAMPLE_DURATION {
            return Err(MuxError::TimestampOutOfRange);
        }
        Ok(Clock {
            origin_ns: clock.origin_ns,
            last_ns: timestamp_ns,
            last: current,
            previous_duration: Some(duration),
            written_end: None,
        })
    }

    /// Sets the duration of the last frame, now that the next one is known.
    fn finish_last_frame(&mut self, next: Clock) -> Result<(), MuxError> {
        let Some(clock) = self.clock else {
            return Ok(());
        };
        if let Some(last) = self.fragment.samples.last_mut() {
            last.duration = to_duration(next.last - clock.last)?;
        } else if let (Some(state), Some(written_end)) = (&mut self.seekable, clock.written_end) {
            state.index.extend_last_sample(next.last - written_end);
        }
        Ok(())
    }

    fn is_fragment_empty(&self) -> bool {
        self.fragment.is_empty() && self.extra_tracks().all(|track| track.fragment.is_empty())
    }

    /// Returns whether the current fragment reaches a limit, if a frame starts at `time`. `len` is the size of all the
    /// data besides the other tracks.
    fn is_fragment_full(&self, time: u64, len: usize) -> bool {
        let units_to_ns = |units: u64| u128::from(units) * 1_000_000_000 / u128::from(TIMESCALE);
        let duration = time.saturating_sub(self.fragment_start);
        let others_len: usize = self.extra_tracks().map(|track| track.fragment.data.len()).sum();
        units_to_ns(duration) >= u128::from(self.header.max_fragment_duration_ns)
            || len + others_len > self.header.max_fragment_bytes
    }

    /// Writes everything that goes before the first fragment.
    fn write_start(&mut self, track: TrackHeader) -> Result<(), MuxError> {
        let mut bytes = encode_file_type(self.header.video.codec);
        if let Some(state) = &mut self.seekable {
            state.placeholder_offset = to_u32(bytes.len()).into();
            let placeholder = [0; LARGE_BOX_HEADER_LEN - BOX_HEADER_LEN];
            put_box(&mut bytes, kind::FREE, |out| out.extend_from_slice(&placeholder));
        }
        bytes.extend_from_slice(&self.encode_description(&track));
        self.track = Some(track);
        self.write(&bytes)
    }

    /// Writes the current fragment, whose last frame has the given duration.
    fn write_last_fragment(&mut self, duration: u64) -> Result<(), MuxError> {
        if let Some(last) = self.fragment.samples.last_mut() {
            last.duration = to_duration(duration)?;
            if let Some(clock) = &mut self.clock {
                clock.written_end = Some(clock.last + duration);
            }
        }
        self.write_fragment()
    }

    /// Writes the samples that wait, if there are some.
    fn write_fragment(&mut self) -> Result<(), MuxError> {
        let video = Part {
            track_id: track_id(0),
            kind: TrackKind::Video(self.header.video.codec),
            samples: &self.fragment,
        };
        let others = (1..).zip(self.extra_tracks()).map(|(position, track)| Part {
            track_id: track_id(position),
            kind: track.header.kind,
            samples: &track.fragment,
        });
        let parts = [video].into_iter().chain(others);
        let parts: Vec<_> = parts.filter(|part| !part.samples.is_empty()).collect();
        if parts.is_empty() {
            return Ok(());
        }
        let fragment_header = encode_header(self.sequence_number, &parts);
        self.sequence_number = self.sequence_number.wrapping_add(1);
        self.write(&fragment_header)?;

        let index = self.seekable.as_mut().map(|state| &mut state.index);
        self.position = write_samples(&mut self.writer, self.position, &self.fragment, index)?;
        for track in self.audio.iter_mut().chain(&mut self.events) {
            let index = self.seekable.is_some().then_some(&mut track.index);
            self.position = write_samples(&mut self.writer, self.position, &track.fragment, index)?;
            track.fragment.clear(self.header.max_fragment_bytes);
        }
        self.writer.flush()?;

        // Does not keep the memory of an exceptionally large frame.
        self.fragment.clear(self.header.max_fragment_bytes);
        self.sample
            .shrink_to(self.header.max_fragment_bytes.max(self.sample.len()));
        Ok(())
    }

    /// Changes a seekable output to a plain file, whose media data is everything between the first and the last box.
    ///
    /// Each step leaves a file that can be played, or at least repaired:
    ///
    /// 1. The index is added as a free box, which players skip. The file is still a fragmented one.
    /// 2. The free box becomes a `moov`. Players use it, or the first one, which is still there.
    /// 3. The placeholder at the start receives the size of the media data, where it is not used yet.
    /// 4. The placeholder becomes an `mdat` that covers the first `moov` and all the fragments. This is a write of 8
    ///    bytes, and any part of it gives a box of the right size.
    ///
    /// If a power failure keeps the last step without the first two, the fragments can still be found in the `mdat`.
    fn write_index(&mut self) -> Result<(), MuxError> {
        let (Some(state), Some(track)) = (&self.seekable, &mut self.track) else {
            return Ok(());
        };
        if let Some(format) = self.packager.final_format() {
            track.set_format(format);
        }
        let placeholder_offset = state.placeholder_offset;
        let others = [&self.audio, &self.events].into_iter().flatten().map(Box::as_ref);
        let others = others.filter(|track| !track.index.is_empty());
        let tracks: Vec<_> = [(&*track, &state.index)]
            .into_iter()
            .chain(others.map(|track| (&track.header, &track.index)))
            .collect();
        let mut movie = encode_movie(
            &tracks,
            &self.header.tags,
            &self.header.covers,
            encode_date(self.header.date_utc_ns),
        )
        .ok_or(MuxError::TooManyFrames)?;
        movie[4..8].copy_from_slice(&kind::FREE);
        let movie_offset = self.position;
        self.write(&movie)?;
        self.writer.flush()?;
        drop(movie);

        self.patch(movie_offset + 4, &kind::MOOV)?;
        self.writer.flush()?;

        let payload_len = movie_offset - placeholder_offset - LARGE_BOX_HEADER_LEN as u64;
        let media_data = large_box_header(kind::MDAT, payload_len);
        let (start, size) = media_data.split_at(BOX_HEADER_LEN);
        self.patch(placeholder_offset + BOX_HEADER_LEN as u64, size)?;
        self.writer.flush()?;
        self.patch(placeholder_offset, start)
    }

    fn write(&mut self, bytes: &[u8]) -> Result<(), MuxError> {
        self.writer.write_all(bytes)?;
        self.position += bytes.len() as u64;
        Ok(())
    }

    /// Overwrites bytes at an offset from the start of the file. Does nothing when the output is live.
    fn patch(&mut self, offset: u64, bytes: &[u8]) -> Result<(), MuxError> {
        if let Some(state) = &self.seekable {
            let (start, end) = (state.origin + offset, state.origin + self.position);
            (state.patch)(&mut self.writer, start, bytes, end)?;
        }
        Ok(())
    }
}

/// Writes the data of a track at a position of the file, and adds it to the index of the track. Returns the next position.
fn write_samples<W: Write>(
    writer: &mut W,
    position: u64,
    fragment: &TrackFragment,
    index: Option<&mut SampleIndex>,
) -> Result<u64, MuxError> {
    if let Some(index) = index.filter(|_| !fragment.is_empty()) {
        index.push_chunk(position, 0);
        for (number, sample) in fragment.samples.iter().enumerate() {
            let is_keyframe = number == 0 && fragment.starts_with_keyframe;
            if !index.push_sample(sample.len, sample.duration, is_keyframe) {
                return Err(MuxError::TooManyFrames);
            }
        }
    }
    writer.write_all(&fragment.data)?;
    Ok(position + fragment.data.len() as u64)
}

fn to_duration(duration: u64) -> Result<u32, MuxError> {
    u32::try_from(duration).map_err(|_| MuxError::TimestampOutOfRange)
}
