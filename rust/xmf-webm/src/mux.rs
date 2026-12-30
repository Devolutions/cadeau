//! Muxer for seekable files and live streams.

use std::collections::VecDeque;
use std::io::{self, Seek, SeekFrom, Write};
use std::{error, fmt, mem};

use crate::av1;
use crate::ebml::{
    encode_in_room, fixed_size, id, put_bytes, put_float, put_id, put_int, put_master, put_size, put_uint, UNKNOWN_SIZE,
};
use crate::header::{
    encode_seek_head, random_uid, CodecId, EncodedHeader, OutputKind, SeekEntry, SegmentHeader, Track, TrackNumber,
};

use crate::metadata::{put_chapters, put_tags, Chapter, Tag};
use crate::reader::Packet;
use crate::text::TextCue;

/// Block timecodes are signed 16-bit offsets from their cluster, and only positive ones are written.
pub(crate) const MAX_BLOCK_TIMECODE: u64 = 0x7FFF;

/// Duration after which a cluster is closed even without a keyframe.
pub(crate) const MAX_CLUSTER_DURATION_NS: u64 = 30_000_000_000;

/// Block header: track number on one byte, timecode on two, flags on one.
const BLOCK_HEADER_LEN: usize = 4;

/// Largest frame that libwebm can write.
const MAX_FRAME_LEN: usize = 0x7FFF_FFFF - BLOCK_HEADER_LEN;

/// Limit on the memory used by audio frames that wait for a video frame. This is hours of audio.
const MAX_QUEUED_BYTES: usize = 256 * 1024 * 1024;

/// What a queued frame costs in memory besides its data, to count it against [`MAX_QUEUED_BYTES`].
const QUEUED_FRAME_OVERHEAD: usize = 64;

const KEYFRAME_FLAG: u8 = 0x80;

/// Error returned by a [`Muxer`].
#[derive(Debug)]
#[non_exhaustive]
pub enum MuxError {
    /// The output failed. What was written so far may be incomplete, and the muxer cannot be used anymore.
    Io(io::Error),
    /// The tracks or the segment information cannot be written.
    InvalidHeader(&'static str),
    /// The frame, or the cues, refer to a track that is not in the header.
    UnknownTrack(TrackNumber),
    /// The frame cannot be written.
    InvalidFrame(&'static str),
    /// The frame is older than the previous one.
    NonMonotonicTimestamp {
        /// Timestamp of the last frame written, in nanoseconds.
        previous_ns: u64,
        /// Timestamp of the rejected frame, in nanoseconds.
        timestamp_ns: u64,
    },
    /// The timestamp cannot be stored.
    TimestampOutOfRange,
    /// An earlier call failed while writing, hence the output is incomplete and nothing more can be written.
    AlreadyFailed,
    /// Too much audio was written without any video in between.
    TooMuchQueuedAudio,
    /// The segment was finalized without any frame, or without any video frame when it has a video track.
    NoFrames,
}

impl fmt::Display for MuxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(_) => write!(f, "failed to write the output"),
            Self::InvalidHeader(reason) => write!(f, "invalid header: {reason}"),
            Self::UnknownTrack(number) => write!(f, "unknown track number {}", number.get()),
            Self::InvalidFrame(reason) => write!(f, "invalid frame: {reason}"),
            Self::NonMonotonicTimestamp {
                previous_ns,
                timestamp_ns,
            } => write!(
                f,
                "frame at {timestamp_ns} ns is older than the previous one at {previous_ns} ns"
            ),
            Self::TimestampOutOfRange => write!(f, "frame timestamp is out of range"),
            Self::AlreadyFailed => write!(f, "an earlier write failed"),
            Self::TooMuchQueuedAudio => write!(f, "too much audio without a video frame"),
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

/// Encoded frame to write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Frame<'data> {
    /// Track of the frame, as returned by [`SegmentHeader::add_track`].
    pub track: TrackNumber,
    /// Presentation time, in nanoseconds. It is rounded down to the timecode scale.
    pub timestamp_ns: u64,
    /// Whether decoding can start at this frame.
    pub is_keyframe: bool,
    /// Decoded audio to drop at the end of the frame, or at its start when negative, in nanoseconds.
    pub discard_padding_ns: Option<i64>,
    /// Encoded data, which must not be empty.
    pub data: &'data [u8],
}

impl Frame<'_> {
    fn has_padding(&self) -> bool {
        self.discard_padding_ns.is_some_and(|padding| padding != 0)
    }
}

/// Writes a WebM segment.
///
/// Nothing is written before the first frame. Each video keyframe starts a new cluster, and so does a frame that is 30
/// seconds after the start of its cluster.
///
/// When there is a video track, audio and text frames are held until the next video frame, so that the audio of a keyframe goes
/// in the same cluster. When that video frame is too far for this, the audio is written before its cluster.
#[derive(Debug)]
pub struct Muxer<W> {
    writer: W,
    /// Overwrites bytes already written. Absent when the output is live.
    patch: Option<PatchFn<W>>,
    /// Position of the first byte of the file in the output.
    origin: u64,
    /// Bytes written so far.
    position: u64,
    header: SegmentHeader,
    has_video: bool,
    cues_track: TrackNumber,
    encoded_header: EncodedHeader,
    is_header_written: bool,
    cluster: Option<Cluster>,
    cues: Vec<CuePoint>,
    is_cue_pending: bool,
    queue: VecDeque<QueuedFrame>,
    queued_bytes: usize,
    last_timestamp_ns: u64,
    last_track_timestamps_ns: Vec<u64>,
    /// In timecode units. Defaults to the timestamp of the last frame.
    duration: Option<f64>,
    end_ns: u64,
    /// Written after the last cluster.
    later_chapters: Vec<Chapter>,
    later_tags: Vec<Tag>,
    /// Whether a call failed after it changed the output or the state, which cannot be trusted anymore.
    has_failed: bool,
}

type PatchFn<W> = fn(&mut W, u64, &[u8], u64) -> io::Result<()>;

#[derive(Debug)]
struct Cluster {
    timecode: u64,
    /// Relative to the segment payload.
    position: u64,
    size_offset: u64,
    payload_size: u64,
    block_count: u64,
}

#[derive(Debug)]
struct CuePoint {
    timecode: u64,
    cluster_position: u64,
    block_number: u64,
}

#[derive(Debug)]
struct QueuedFrame {
    track: TrackNumber,
    timestamp_ns: u64,
    is_keyframe: bool,
    discard_padding_ns: Option<i64>,
    /// Only for text.
    duration_ns: Option<u64>,
    data: Vec<u8>,
}

impl QueuedFrame {
    fn as_frame(&self) -> Frame<'_> {
        Frame {
            track: self.track,
            timestamp_ns: self.timestamp_ns,
            is_keyframe: self.is_keyframe,
            discard_padding_ns: self.discard_padding_ns,
            data: &self.data,
        }
    }

    fn memory_size(data: &[u8]) -> usize {
        QUEUED_FRAME_OVERHEAD + data.len()
    }
}

impl<W: Write + Seek> Muxer<W> {
    /// Creates a muxer for a seekable output, starting at its current position.
    ///
    /// [`finalize`](Self::finalize) then writes the sizes, the duration and the seek head.
    ///
    /// # Errors
    ///
    /// Fails when the header is invalid, or when the position of the output cannot be read.
    pub fn new_seekable(mut writer: W, header: SegmentHeader) -> Result<Self, MuxError> {
        let origin = writer.stream_position()?;
        Self::new(writer, header, Some(patch), origin)
    }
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
    /// The segment and its clusters have an unknown size, and there is no duration or seek head.
    ///
    /// # Errors
    ///
    /// Fails when the header is invalid.
    pub fn new_live(writer: W, header: SegmentHeader) -> Result<Self, MuxError> {
        Self::new(writer, header, None, 0)
    }

    fn new(writer: W, mut header: SegmentHeader, patch: Option<PatchFn<W>>, origin: u64) -> Result<Self, MuxError> {
        let kind = if patch.is_some() {
            OutputKind::Seekable
        } else {
            OutputKind::Live
        };
        header.fill_uids();
        let encoded_header = EncodedHeader::new(&header, kind)?;
        Ok(Self {
            writer,
            patch,
            origin,
            position: 0,
            has_video: header.has_video(),
            cues_track: header.effective_cues_track(),
            last_track_timestamps_ns: vec![0; header.tracks.len()],
            header,
            encoded_header,
            is_header_written: false,
            cluster: None,
            cues: Vec::new(),
            is_cue_pending: false,
            queue: VecDeque::new(),
            queued_bytes: 0,
            last_timestamp_ns: 0,
            duration: None,
            end_ns: 0,
            later_chapters: Vec::new(),
            later_tags: Vec::new(),
            has_failed: false,
        })
    }

    /// Returns the output, for instance to flush it.
    pub fn get_mut(&mut self) -> &mut W {
        &mut self.writer
    }

    /// Replaces the duration written by [`finalize`](Self::finalize), in timecode units.
    pub(crate) fn set_duration(&mut self, duration: f64) {
        self.duration = Some(duration);
    }

    /// Tells when the last frame ends. [`finalize`](Self::finalize) then writes this as the duration of the file, instead of
    /// the timestamp of the last frame, unless that one is later.
    pub fn set_end(&mut self, end_ns: u64) {
        self.end_ns = end_ns;
    }

    /// Adds a chapter after the last frame, for instance when an event happens during a recording.
    ///
    /// They are written in the order of their times by [`finalize`](Self::finalize), hence are lost without it. A live output
    /// has nothing that tells where they are.
    ///
    /// # Errors
    ///
    /// Fails when the times are invalid, or when there are [chapters](SegmentHeader::chapters) at the start of the file: it can
    /// only have one list.
    pub fn add_chapter(&mut self, mut chapter: Chapter) -> Result<(), MuxError> {
        if !self.header.chapters.is_empty() {
            return Err(MuxError::InvalidHeader("there are chapters at the start of the file"));
        }
        chapter.validate()?;
        chapter.uid.get_or_insert_with(random_uid);
        self.later_chapters.push(chapter);
        Ok(())
    }

    /// Adds a tag after the last frame, for what is not known at the start.
    ///
    /// As with [`add_chapter`](Self::add_chapter), it is written by [`finalize`](Self::finalize).
    ///
    /// # Errors
    ///
    /// Fails when the tag is about a track that does not exist.
    pub fn add_tag(&mut self, tag: Tag) -> Result<(), MuxError> {
        tag.validate(&self.header)?;
        self.later_tags.push(tag);
        Ok(())
    }

    /// Writes a text of a [text track](Track::text).
    ///
    /// The order is the same as for [frames](Self::write_frame). Without a duration, players may not show the text. A duration
    /// that is not zero is stored as at least one timecode unit.
    ///
    /// # Errors
    ///
    /// Fails in the same cases as [`write_frame`](Self::write_frame), and when the identifier or the settings of the cue have
    /// several lines.
    pub fn write_text(
        &mut self,
        track: TrackNumber,
        timestamp_ns: u64,
        duration_ns: Option<u64>,
        cue: &TextCue<'_>,
    ) -> Result<(), MuxError> {
        if !self.header.track(track).ok_or(MuxError::UnknownTrack(track))?.is_text() {
            return Err(MuxError::InvalidFrame("the track is not text"));
        }
        let frame = Frame {
            track,
            timestamp_ns,
            is_keyframe: true,
            discard_padding_ns: None,
            data: &cue.encode()?,
        };
        self.write_unless_empty(frame, duration_ns).map(|_| ())
    }

    /// Writes what a [`Reader`](crate::Reader) returned, to copy a file. The header must have the same tracks.
    ///
    /// The duration is only stored for text, like in most files. A frame with nothing to store is left out.
    ///
    /// # Errors
    ///
    /// Fails in the same cases as [`write_frame`](Self::write_frame).
    pub fn write_packet(&mut self, packet: Packet<'_>) -> Result<(), MuxError> {
        self.write_unless_empty(packet.frame, packet.duration_ns).map(|_| ())
    }

    /// Writes a frame.
    ///
    /// Frames must come in order of increasing timestamps, across all tracks. Equal timestamps are accepted. A video frame
    /// can also be older than the audio frames that are held.
    ///
    /// AV1 frames are temporal units. What a file should not have is removed: temporal delimiters, padding and repeated
    /// frame headers. They are only marked as keyframes if they are, since the format forbids it otherwise.
    ///
    /// # Errors
    ///
    /// - [`MuxError::UnknownTrack`], [`MuxError::InvalidFrame`], [`MuxError::NonMonotonicTimestamp`] and
    ///   [`MuxError::TooMuchQueuedAudio`]: the frame is ignored, and the muxer can still be used.
    /// - [`MuxError::Io`] when the output fails: the output is incomplete, and every later call returns
    ///   [`MuxError::AlreadyFailed`].
    pub fn write_frame(&mut self, frame: Frame<'_>) -> Result<(), MuxError> {
        if self.header.track(frame.track).is_some_and(Track::is_text) {
            return Err(MuxError::InvalidFrame("text is written with another function"));
        }
        if self.write_unless_empty(frame, None)? {
            Ok(())
        } else {
            Err(MuxError::InvalidFrame("the frame is empty"))
        }
    }

    /// Writes a frame of any track. Returns `false` if there is nothing to store. The duration is only for text.
    pub(crate) fn write_unless_empty(&mut self, frame: Frame<'_>, duration_ns: Option<u64>) -> Result<bool, MuxError> {
        if self.has_failed {
            return Err(MuxError::AlreadyFailed);
        }
        let track = self
            .header
            .track(frame.track)
            .ok_or(MuxError::UnknownTrack(frame.track))?;
        let is_video = Track::is_video(track);
        let is_av1 = track.codec_id == CodecId::Av1;
        let block = Some(frame.data).filter(|_| is_av1).and_then(av1::block_data);
        let frame = match &block {
            Some(block) => Frame {
                data: &block.data,
                is_keyframe: frame.is_keyframe && block.is_keyframe,
                ..frame
            },
            None => frame,
        };

        if frame.data.is_empty() {
            return Ok(false);
        }
        if frame.data.len() > MAX_FRAME_LEN {
            return Err(MuxError::InvalidFrame("the frame is too large"));
        }
        if frame.timestamp_ns < self.last_timestamp_ns {
            return Err(MuxError::NonMonotonicTimestamp {
                previous_ns: self.last_timestamp_ns,
                timestamp_ns: frame.timestamp_ns,
            });
        }

        let timecode = self.timecode(frame.timestamp_ns);
        let age = self
            .cluster
            .as_ref()
            .map(|cluster| timecode.wrapping_sub(cluster.timecode));
        let is_out_of_reach = age.is_some_and(|age| age > MAX_BLOCK_TIMECODE);
        let is_held = self.has_video && !is_video && !is_out_of_reach;
        if is_held {
            self.check_queueable(frame)?;
        }

        // Stays set when one of the next steps fails.
        self.has_failed = true;
        if !self.is_header_written {
            let bytes = mem::take(&mut self.encoded_header.bytes);
            self.write(&bytes)?;
            self.is_header_written = true;
        }
        if is_held {
            self.queue_frame(frame, duration_ns);
        } else {
            self.write_now(frame, duration_ns, age, is_video)?;
        }
        self.has_failed = false;
        Ok(true)
    }

    /// Writes a frame, after the ones that were held.
    ///
    /// `age` is the difference between the timecodes of the frame and of the current cluster.
    fn write_now(
        &mut self,
        frame: Frame<'_>,
        duration_ns: Option<u64>,
        age: Option<u64>,
        is_video: bool,
    ) -> Result<(), MuxError> {
        let needs_cluster = match age {
            None => true,
            Some(age) => {
                age > MAX_BLOCK_TIMECODE
                    || (frame.is_keyframe && is_video)
                    || age.saturating_mul(self.header.timecode_scale_ns) >= MAX_CLUSTER_DURATION_NS
            }
        };
        if needs_cluster {
            self.start_cluster(frame.timestamp_ns)?;
        }
        let limit_ns = if self.header.has_sorted_blocks {
            frame.timestamp_ns
        } else {
            u64::MAX
        };
        self.write_queued_until(limit_ns)?;

        let reference_ns = self.last_track_timestamps_ns.get(frame.track.index()).copied();
        self.write_block(frame, duration_ns, reference_ns.unwrap_or_default())?;
        self.set_last_timestamp(frame.track, frame.timestamp_ns);
        Ok(())
    }

    /// Writes the remaining frames, the cues and, for a seekable output, the final sizes. Then flushes the output.
    ///
    /// The duration is the timestamp of the last frame, or the [end](Self::set_end) that was given. The cues go in the
    /// [room](SegmentHeader::cues_room) that was kept for them, if any. A segment that is dropped without being finalized is
    /// still readable, up to its last frame.
    ///
    /// # Errors
    ///
    /// Fails when no frame was written, when the output fails, or when [`write_frame`](Self::write_frame) failed while
    /// writing.
    pub fn finalize(mut self) -> Result<W, MuxError> {
        if self.has_failed {
            return Err(MuxError::AlreadyFailed);
        }
        if self.cluster.is_none() {
            return Err(MuxError::NoFrames);
        }
        self.write_all_queued()?;
        self.finish_cluster()?;

        let duration = self
            .duration
            .filter(|duration| *duration > 0.0)
            .unwrap_or_else(|| ratio(self.last_timestamp_ns.max(self.end_ns), self.header.timecode_scale_ns));
        // A segment with a single frame at zero keeps the placeholder, like with libwebm.
        if duration > 0.0 {
            let mut bytes = Vec::new();
            put_float(&mut bytes, id::DURATION, to_f32(duration));
            self.patch(self.encoded_header.duration_offset as u64, &bytes)?;
        }

        let mut seek_entries = mem::take(&mut self.encoded_header.seek_entries);
        self.write_later_metadata(&mut seek_entries)?;
        let cues_position = self.write_cues()?;
        seek_entries.push(SeekEntry {
            id: id::CUES,
            position: cues_position,
        });
        self.patch(
            self.encoded_header.payload_offset as u64,
            &encode_seek_head(&seek_entries),
        )?;
        self.patch(
            self.encoded_header.segment_size_offset as u64,
            &fixed_size(self.segment_position()),
        )?;

        self.writer.flush()?;
        Ok(self.writer)
    }

    /// Writes the tags and chapters that were added, and adds their positions to `seek_entries`.
    fn write_later_metadata(&mut self, seek_entries: &mut Vec<SeekEntry>) -> Result<(), MuxError> {
        let mut chapters = mem::take(&mut self.later_chapters);
        if !chapters.is_empty() {
            chapters.sort_by_key(|chapter| chapter.start_ns);
            seek_entries.push(SeekEntry {
                id: id::CHAPTERS,
                position: self.segment_position(),
            });
            let mut bytes = Vec::new();
            put_chapters(&mut bytes, &chapters);
            self.write(&bytes)?;
        }
        let tags = mem::take(&mut self.later_tags);
        if !tags.is_empty() {
            seek_entries.push(SeekEntry {
                id: id::TAGS,
                position: self.segment_position(),
            });
            let mut bytes = Vec::new();
            put_tags(&mut bytes, &tags, &self.header);
            self.write(&bytes)?;
        }
        Ok(())
    }

    fn check_queueable(&self, frame: Frame<'_>) -> Result<(), MuxError> {
        if self.queued_bytes + QueuedFrame::memory_size(frame.data) > MAX_QUEUED_BYTES {
            return Err(MuxError::TooMuchQueuedAudio);
        }
        // Same limitation as libwebm, which forgets the reference of the frames that it holds.
        if !frame.is_keyframe && frame.has_padding() {
            return Err(MuxError::InvalidFrame("held audio with padding is not a keyframe"));
        }
        Ok(())
    }

    fn queue_frame(&mut self, frame: Frame<'_>, duration_ns: Option<u64>) {
        self.queued_bytes += QueuedFrame::memory_size(frame.data);
        let is_sorted = self.header.has_sorted_blocks;
        let is_before = |queued: &QueuedFrame| !is_sorted || queued.timestamp_ns <= frame.timestamp_ns;
        let index = self.queue.iter().rposition(is_before).map_or(0, |last| last + 1);
        self.queue.insert(
            index,
            QueuedFrame {
                track: frame.track,
                timestamp_ns: frame.timestamp_ns,
                is_keyframe: frame.is_keyframe,
                discard_padding_ns: frame.discard_padding_ns,
                duration_ns,
                data: frame.data.to_vec(),
            },
        );
    }

    /// Writes the queued frames up to `limit_ns` that the current cluster can hold. The next ones are later than the last video
    /// frame.
    fn write_queued_until(&mut self, limit_ns: u64) -> Result<(), MuxError> {
        let is_next = |muxer: &Self, frame: &QueuedFrame| frame.timestamp_ns <= limit_ns && muxer.is_in_reach(frame);
        while self.queue.front().is_some_and(|frame| is_next(self, frame)) {
            if let Some(frame) = self.queue.pop_front() {
                self.write_queued(&frame)?;
            }
        }
        Ok(())
    }

    /// Writes all the queued frames, in new clusters where needed.
    fn write_all_queued(&mut self) -> Result<(), MuxError> {
        self.write_queued_until(u64::MAX)?;
        self.queue.make_contiguous().sort_by_key(|frame| frame.timestamp_ns);
        while let Some(frame) = self.queue.pop_front() {
            if !self.is_in_reach(&frame) {
                self.open_cluster(self.timecode(frame.timestamp_ns))?;
            }
            self.write_queued(&frame)?;
        }
        Ok(())
    }

    /// Returns whether the current cluster can hold the frame.
    fn is_in_reach(&self, frame: &QueuedFrame) -> bool {
        let timecode = self.timecode(frame.timestamp_ns);
        let age = self
            .cluster
            .as_ref()
            .and_then(|cluster| timecode.checked_sub(cluster.timecode));
        age.is_some_and(|age| age <= MAX_BLOCK_TIMECODE)
    }

    /// Writes the queued frames that end before `timestamp_ns` in the current cluster, until one that it cannot hold. The
    /// start of the next frame is taken as the end of each.
    fn write_queued_before(&mut self, timestamp_ns: u64) -> Result<(), MuxError> {
        while self.queue.get(1).is_some_and(|next| next.timestamp_ns <= timestamp_ns)
            && self.queue.front().is_some_and(|frame| self.is_in_reach(frame))
        {
            if let Some(frame) = self.queue.pop_front() {
                self.write_queued(&frame)?;
            }
        }
        Ok(())
    }

    fn write_queued(&mut self, frame: &QueuedFrame) -> Result<(), MuxError> {
        self.queued_bytes -= QueuedFrame::memory_size(&frame.data);
        // The reference is only for frames that are not keyframes, and `check_queueable` rejects the ones that need it.
        self.write_block(frame.as_frame(), frame.duration_ns, 0)?;
        if frame.timestamp_ns > self.last_timestamp_ns {
            self.set_last_timestamp(frame.track, frame.timestamp_ns);
        }
        Ok(())
    }

    fn set_last_timestamp(&mut self, track: TrackNumber, timestamp_ns: u64) {
        self.last_timestamp_ns = timestamp_ns;
        if let Some(last) = self.last_track_timestamps_ns.get_mut(track.index()) {
            *last = timestamp_ns;
        }
    }

    fn start_cluster(&mut self, timestamp_ns: u64) -> Result<(), MuxError> {
        if self.cluster.is_some() {
            self.write_queued_before(timestamp_ns)?;
        }
        self.sort_queue_if_needed(timestamp_ns);
        self.write_queued_out_of_reach(timestamp_ns)?;

        let start_ns = self
            .queue
            .front()
            .map_or(timestamp_ns, |queued| queued.timestamp_ns.min(timestamp_ns));
        self.open_cluster(self.timecode(start_ns))
    }

    /// Puts the queued frames in order when one of them could not be written otherwise, in a cluster that starts with the
    /// first one or with the frame at `timestamp_ns`.
    ///
    /// They are not in order when a track is late compared with another one. libwebm fails here. It keeps the order when it
    /// can, and so does this.
    fn sort_queue_if_needed(&mut self, timestamp_ns: u64) {
        let Some(first) = self.queue.front() else { return };
        let start_ns = first.timestamp_ns.min(timestamp_ns);
        let timecode = self.timecode(timestamp_ns);
        let is_lost = |frame: &QueuedFrame| {
            let is_out_of_reach = timecode.saturating_sub(self.timecode(frame.timestamp_ns)) > MAX_BLOCK_TIMECODE;
            frame.timestamp_ns < start_ns || is_out_of_reach
        };
        if self.queue.iter().any(is_lost) {
            let frames = self.queue.make_contiguous();
            frames.sort_by_key(|frame| frame.timestamp_ns);
        }
    }

    /// Writes the queued frames that cannot be in the same cluster as a frame at `timestamp_ns`.
    ///
    /// They go in the current cluster, or in new ones when it cannot hold them. libwebm fails instead.
    fn write_queued_out_of_reach(&mut self, timestamp_ns: u64) -> Result<(), MuxError> {
        let timecode = self.timecode(timestamp_ns);
        while let Some(queued) = self.queue.front() {
            let queued_timecode = self.timecode(queued.timestamp_ns);
            if timecode.saturating_sub(queued_timecode) <= MAX_BLOCK_TIMECODE {
                break;
            }
            if !self.is_in_reach(queued) {
                self.open_cluster(queued_timecode)?;
            }
            if let Some(frame) = self.queue.pop_front() {
                self.write_queued(&frame)?;
            }
        }
        Ok(())
    }

    /// Ends the current cluster, and starts one at `timecode`.
    fn open_cluster(&mut self, timecode: u64) -> Result<(), MuxError> {
        self.finish_cluster()?;
        self.is_cue_pending = true;
        let position = self.segment_position();

        let mut bytes = Vec::new();
        put_id(&mut bytes, id::CLUSTER);
        let size_offset = self.position + bytes.len() as u64;
        bytes.extend_from_slice(&UNKNOWN_SIZE);
        let payload_start = bytes.len();
        put_uint(&mut bytes, id::TIMECODE, timecode);
        let payload_size = (bytes.len() - payload_start) as u64;
        self.write(&bytes)?;

        self.cluster = Some(Cluster {
            timecode,
            position,
            size_offset,
            payload_size,
            block_count: 0,
        });
        Ok(())
    }

    fn finish_cluster(&mut self) -> Result<(), MuxError> {
        match &self.cluster {
            Some(cluster) => self.patch(cluster.size_offset, &fixed_size(cluster.payload_size)),
            None => Ok(()),
        }
    }

    /// Writes a frame in the current cluster, and its cue point when it is the first one of the indexed track.
    ///
    /// The duration is only for text. `reference_ns` is the timestamp of the frame that this one depends on, unless it is a
    /// keyframe.
    fn write_block(&mut self, frame: Frame<'_>, duration_ns: Option<u64>, reference_ns: u64) -> Result<(), MuxError> {
        let timecode = self.timecode(frame.timestamp_ns);
        let is_text = self.header.track(frame.track).is_some_and(Track::is_text);
        let relative_timecode = self
            .cluster
            .as_ref()
            .and_then(|cluster| timecode.checked_sub(cluster.timecode))
            .filter(|relative| *relative <= MAX_BLOCK_TIMECODE)
            .and_then(|relative| u16::try_from(relative).ok())
            .ok_or(MuxError::TimestampOutOfRange)?;
        let [timecode_high, timecode_low] = relative_timecode.to_be_bytes();
        let block_header = |flags: u8| {
            [
                0x80 | frame.track.get(), // One byte variable-length integer.
                timecode_high,
                timecode_low,
                flags,
            ]
        };
        let block_len = BLOCK_HEADER_LEN + frame.data.len();

        let mut before = Vec::with_capacity(32);
        let mut after = Vec::new();
        match frame.discard_padding_ns.filter(|padding| *padding != 0) {
            None if is_text => {
                if let Some(duration_ns) = duration_ns {
                    let end = self.timecode(frame.timestamp_ns.saturating_add(duration_ns));
                    let duration = (end - timecode).max(duration_ns.min(1));
                    put_uint(&mut after, id::BLOCK_DURATION, duration);
                }
                put_block_group(&mut before, &block_header(0), frame.data.len(), after.len());
            }
            None => {
                put_id(&mut before, id::SIMPLE_BLOCK);
                put_size(&mut before, block_len);
                before.extend_from_slice(&block_header(if frame.is_keyframe { KEYFRAME_FLAG } else { 0 }));
            }
            Some(padding) => {
                put_int(&mut after, id::DISCARD_PADDING, padding);
                if !frame.is_keyframe {
                    // Readers only look at whether the element is there. libwebm writes an absolute time.
                    put_uint(&mut after, id::REFERENCE_BLOCK, self.timecode(reference_ns));
                }
                put_block_group(&mut before, &block_header(0), frame.data.len(), after.len());
            }
        }

        self.write(&before)?;
        self.write(frame.data)?;
        self.write(&after)?;

        if let Some(cluster) = &mut self.cluster {
            cluster.payload_size += (before.len() + frame.data.len() + after.len()) as u64;
            cluster.block_count += 1;
            if self.is_cue_pending && frame.track == self.cues_track {
                self.is_cue_pending = false;
                if self.header.has_only_keyframe_cues && !frame.is_keyframe {
                    return Ok(());
                }
                self.cues.push(CuePoint {
                    timecode,
                    cluster_position: cluster.position,
                    block_number: cluster.block_count,
                });
            }
        }
        Ok(())
    }

    /// Writes the cues before the clusters if there is room, or else at the end. Returns their position in the segment.
    fn write_cues(&mut self) -> Result<u64, MuxError> {
        if let Some((offset, bytes)) = self.cues_for_room() {
            self.patch(offset, &bytes)?;
            return Ok(offset - self.encoded_header.payload_offset as u64);
        }
        let position = self.segment_position();
        let payload = self.encode_cue_points(1);
        let mut bytes = Vec::with_capacity(payload.len() + 12);
        put_bytes(&mut bytes, id::CUES, &payload);
        self.write(&bytes)?;
        Ok(position)
    }

    /// Returns what to write in the room kept for the cues, and where. Leaves out cue points until the others fit.
    fn cues_for_room(&self) -> Option<(u64, Vec<u8>)> {
        let room = self.encoded_header.cues_room.clone()?;
        let mut step = 1;
        while step < 2 * self.cues.len() {
            if let Some(bytes) = encode_in_room(id::CUES, &self.encode_cue_points(step), room.len()) {
                return Some((room.start as u64, bytes));
            }
            step *= 2;
        }
        None
    }

    /// Encodes one cue point out of `step`, including the first one.
    fn encode_cue_points(&self, step: usize) -> Vec<u8> {
        let mut points = Vec::new();
        for cue in self.cues.iter().step_by(step) {
            put_master(&mut points, id::CUE_POINT, |out| {
                put_uint(out, id::CUE_TIME, cue.timecode);
                put_master(out, id::CUE_TRACK_POSITIONS, |out| {
                    put_uint(out, id::CUE_TRACK, self.cues_track.get().into());
                    put_uint(out, id::CUE_CLUSTER_POSITION, cue.cluster_position);
                    if cue.block_number > 1 {
                        put_uint(out, id::CUE_BLOCK_NUMBER, cue.block_number);
                    }
                });
            });
        }
        points
    }

    fn write(&mut self, bytes: &[u8]) -> Result<(), MuxError> {
        self.writer.write_all(bytes)?;
        self.position += bytes.len() as u64;
        Ok(())
    }

    /// Overwrites bytes at an offset from the start of the file. Does nothing when the output is live.
    fn patch(&mut self, offset: u64, bytes: &[u8]) -> Result<(), MuxError> {
        if let Some(patch) = self.patch {
            patch(
                &mut self.writer,
                self.origin + offset,
                bytes,
                self.origin + self.position,
            )?;
        }
        Ok(())
    }

    fn timecode(&self, timestamp_ns: u64) -> u64 {
        timestamp_ns / self.header.timecode_scale_ns
    }

    /// Current position, relative to the segment payload.
    fn segment_position(&self) -> u64 {
        self.position - self.encoded_header.payload_offset as u64
    }
}

/// Writes the start of a block group, up to the data of the block. The elements after the block take `after_len` bytes.
fn put_block_group(out: &mut Vec<u8>, block_header: &[u8; BLOCK_HEADER_LEN], data_len: usize, after_len: usize) {
    let mut block_start = Vec::new();
    put_id(&mut block_start, id::BLOCK);
    put_size(&mut block_start, BLOCK_HEADER_LEN + data_len);
    block_start.extend_from_slice(block_header);

    put_id(out, id::BLOCK_GROUP);
    put_size(out, block_start.len() + data_len + after_len);
    out.extend_from_slice(&block_start);
}

#[allow(clippy::cast_precision_loss)] // The result is stored as a 32-bit float anyway.
pub(crate) fn ratio(value: u64, divisor: u64) -> f64 {
    value as f64 / divisor as f64
}

#[allow(clippy::cast_possible_truncation)] // The file format of libwebm has 32-bit floats.
pub(crate) fn to_f32(value: f64) -> f32 {
    value as f32
}
