//! Muxer for seekable files and live streams.

use std::collections::VecDeque;
use std::io::{self, Seek, SeekFrom, Write};
use std::{error, fmt, mem};

use crate::av1;
use crate::chapters::{put_chapters, Edition};
use crate::ebml::{
    encode_in_room, fixed_size, id, put_bytes, put_float, put_id, put_int, put_master, put_size, put_uint, UNKNOWN_SIZE,
};
use crate::encryption::{Cipher, FrameCipher, Protection, MAX_OVERHEAD};
use crate::event_list::EventListWriter;
use crate::header::{
    encode_seek_head, random_uid, BlockAddition, CodecId, EncodedHeader, OutputKind, SeekEntry, SegmentHeader, Track,
    TrackNumber,
};
use crate::metadata::{put_tags, Chapter, Tag};
use crate::order::can_reorder;
use crate::reader::Packet;
use crate::signature::{FrameSigner, Signer};
use crate::text::TextCue;

/// Block timecodes are signed 16-bit offsets from their cluster, and only positive ones are written.
pub(crate) const MAX_BLOCK_TIMECODE: u64 = 0x7FFF;

/// Duration after which a cluster is closed even without a keyframe.
pub(crate) const MAX_CLUSTER_DURATION_NS: u64 = 30_000_000_000;

/// Block header: track number on one byte, timecode on two, flags on one.
const BLOCK_HEADER_LEN: usize = 4;

/// Largest frame that libwebm can write.
const MAX_FRAME_LEN: usize = 0x7FFF_FFFF - BLOCK_HEADER_LEN;

/// Lowest timecode of a block, compared with its cluster. Only used next to pictures that come after later ones.
const MIN_BLOCK_TIMECODE: i64 = -0x8000;

/// Limit on the memory used by audio frames that wait for a video frame. This is hours of audio.
const MAX_QUEUED_BYTES: usize = 256 * 1024 * 1024;

/// What a queued frame costs in memory besides its data, to count it against [`MAX_QUEUED_BYTES`].
const QUEUED_FRAME_OVERHEAD: usize = 64;

const KEYFRAME_FLAG: u8 = 0x80;
const INVISIBLE_FLAG: u8 = 0x08;

/// Largest time, about 292 years. Parsers, this one included, reject larger integers.
pub(crate) const MAX_TIME_NS: u64 = i64::MAX as u64;

const TIME_IS_TOO_LARGE: &str = "the time is too large";

const LATER_IS_NOT_SIGNED: &str = "the tags and chapters of a signed file must be in its header";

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
///
/// Matroska files can have codecs whose pictures need later ones, such as H.264 with B-frames. These pictures come in the order in
/// which they are decoded, and each has the time at which it is shown.
#[derive(Debug)]
pub struct Muxer<W> {
    segment: Segment<Target<W>>,
}

/// All that a [`Muxer`] does. Its functions are for [`AnySegment`], so that a program has one copy of them for all the types of
/// outputs.
#[derive(Debug)]
struct Segment<O: ?Sized> {
    /// Position of the first byte of the file in the output.
    origin: u64,
    /// Bytes written so far.
    position: u64,
    header: SegmentHeader,
    has_video: bool,
    /// Whether there are pictures that can come after later ones. The times are then only compared within the other tracks.
    is_reordered: bool,
    /// Whether the file can have frames that are not shown.
    is_matroska: bool,
    cues_track: TrackNumber,
    /// Whether the track of the cues is a video.
    is_video_indexed: bool,
    encoded_header: EncodedHeader,
    is_header_written: bool,
    cluster: Option<Cluster>,
    cues: Vec<CuePoint>,
    is_cue_pending: bool,
    /// Whether the keyframe of a video started the cluster.
    is_keyframe_cluster: bool,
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
    protection: Protection,
    signer: Option<Box<Signer>>,
    /// The track of the events, and their list.
    event_list: Option<(TrackNumber, EventListWriter)>,
    /// Whether a call failed after it changed the output or the state, which cannot be trusted anymore.
    has_failed: bool,
    output: O,
}

type AnySegment<'output> = Segment<dyn Output + 'output>;

/// Where a [`Segment`] goes.
trait Output {
    fn is_seekable(&self) -> bool;

    /// Writes several parts in one call, which is faster than one for each.
    fn write_parts(&mut self, parts: &[&[u8]]) -> io::Result<()>;

    /// Overwrites bytes at `offset`, then goes back to `end`. Does nothing when the output is live.
    fn patch(&mut self, offset: u64, bytes: &[u8], end: u64) -> io::Result<()>;

    fn flush(&mut self) -> io::Result<()>;
}

#[derive(Debug)]
struct Target<W> {
    writer: W,
    /// Overwrites bytes already written. Absent when the output is live.
    patch: Option<PatchFn<W>>,
}

type PatchFn<W> = fn(&mut W, u64, &[u8], u64) -> io::Result<()>;

impl<W: Write> Output for Target<W> {
    fn is_seekable(&self) -> bool {
        self.patch.is_some()
    }

    fn write_parts(&mut self, parts: &[&[u8]]) -> io::Result<()> {
        parts.iter().try_for_each(|part| self.writer.write_all(part))
    }

    fn patch(&mut self, offset: u64, bytes: &[u8], end: u64) -> io::Result<()> {
        match self.patch {
            Some(patch) => patch(&mut self.writer, offset, bytes, end),
            None => Ok(()),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        self.writer.flush()
    }
}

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
    /// From the start of the payload of the cluster.
    block_position: u64,
    /// In timecode units.
    duration: Option<u64>,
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
    additions: Vec<BlockAddition>,
    is_invisible: bool,
}

impl QueuedFrame {
    fn as_packet(&self) -> Packet<'_> {
        Packet {
            frame: Frame {
                track: self.track,
                timestamp_ns: self.timestamp_ns,
                is_keyframe: self.is_keyframe,
                discard_padding_ns: self.discard_padding_ns,
                data: &self.data,
            },
            duration_ns: self.duration_ns,
            additions: &self.additions,
            is_invisible: self.is_invisible,
        }
    }
}

/// Returns what a packet costs in memory when it is queued.
fn memory_size(packet: &Packet<'_>) -> usize {
    let additions = packet.additions.iter();
    let additions = additions.map(|addition| QUEUED_FRAME_OVERHEAD + addition.data.len());
    QUEUED_FRAME_OVERHEAD + packet.frame.data.len() + additions.sum::<usize>()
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

    fn new(writer: W, header: SegmentHeader, patch: Option<PatchFn<W>>, origin: u64) -> Result<Self, MuxError> {
        let segment = Segment::new(Target { writer, patch }, header, origin)?;
        Ok(Self { segment })
    }

    fn as_dyn(&mut self) -> &mut AnySegment<'_> {
        &mut self.segment
    }

    /// Returns the output, for instance to flush it.
    pub fn get_mut(&mut self) -> &mut W {
        &mut self.segment.output.writer
    }

    /// Encrypts the frames of the tracks that have an [`encryption`](Track::encryption). Without this, they are refused.
    ///
    /// Each frame gets its own IV: `first_iv` for the first one, then one more each time. **The same IV must never be used twice
    /// with a key**, or both frames can be read without it. When a key is for one file, any value is good. Otherwise, `first_iv`
    /// must be random.
    ///
    /// Titles, tags, chapters, and the times and sizes of the frames are not encrypted.
    ///
    /// # Errors
    ///
    /// Fails after the first frame, when no track is encrypted, or when the tracks have different keys.
    pub fn set_cipher(
        &mut self,
        cipher: impl FrameCipher + Send + Sync + 'static,
        first_iv: u64,
    ) -> Result<(), MuxError> {
        self.set_boxed_cipher(Cipher::new(cipher), first_iv)
    }

    pub(crate) fn set_boxed_cipher(&mut self, cipher: Cipher, first_iv: u64) -> Result<(), MuxError> {
        self.as_dyn().set_cipher(cipher, first_iv)
    }

    /// Signs the file. The last track must be the one for the [signatures](Track::signatures).
    ///
    /// There is a signature every 10 seconds, and one at the end from [`finalize`](Self::finalize). Each of them is for all that is
    /// before it: the frames as the file has them, thus encrypted if they are, with their times, and the tracks, title, date, tags
    /// and chapters of the header. [`check_signatures`](crate::check_signatures) checks them.
    ///
    /// # Errors
    ///
    /// Fails after the first frame, when the last track is not the one for the signatures, when there are
    /// [detailed cues](SegmentHeader::has_detailed_cues), which are not possible, or when the algorithm has no valid name.
    pub fn set_signer(&mut self, signer: impl FrameSigner + Send + Sync + 'static) -> Result<(), MuxError> {
        self.as_dyn().set_signer(Box::new(signer))
    }

    /// Writes the frames of the encrypted tracks as they are: they come from a file where they already are.
    pub(crate) fn copy_encrypted(&mut self) {
        self.segment.protection = Protection::Copy;
    }

    /// Replaces the duration written by [`finalize`](Self::finalize), in timecode units.
    pub(crate) fn set_duration(&mut self, duration: f64) {
        self.segment.duration = Some(duration);
    }

    /// Tells when the last frame ends. [`finalize`](Self::finalize) then writes this as the duration of the file, instead of
    /// the timestamp of the last frame, unless that one is later. It is at most 2^63 - 1, like all the times.
    pub fn set_end(&mut self, end_ns: u64) {
        self.segment.end_ns = end_ns.min(MAX_TIME_NS);
    }

    /// Adds a chapter after the last frame, for instance when an event happens during a recording.
    ///
    /// They are written in the order of their times by [`finalize`](Self::finalize), hence are lost without it. A live output
    /// has nothing that tells where they are.
    ///
    /// # Errors
    ///
    /// Fails when the times are invalid, when there are [chapters](SegmentHeader::chapters) at the start of the file, which can
    /// only have one list, or when the file is [signed](Self::set_signer).
    pub fn add_chapter(&mut self, chapter: Chapter) -> Result<(), MuxError> {
        self.as_dyn().add_chapter(chapter)
    }

    /// Adds a tag after the last frame, for what is not known at the start.
    ///
    /// As with [`add_chapter`](Self::add_chapter), it is written by [`finalize`](Self::finalize).
    ///
    /// # Errors
    ///
    /// Fails when the tag is about a track that does not exist, or when the file is [signed](Self::set_signer).
    pub fn add_tag(&mut self, tag: Tag) -> Result<(), MuxError> {
        self.as_dyn().add_tag(tag)
    }

    /// Writes a text of a [text track](Track::text).
    ///
    /// The order is the same as for [frames](Self::write_frame). Without a duration, players may not show the text. A duration
    /// that is not zero is stored as at least one timecode unit.
    ///
    /// # Errors
    ///
    /// Fails in the same cases as [`write_frame`](Self::write_frame), when the text ends after 2^63 ns, and when the identifier or
    /// the settings of the cue have several lines.
    pub fn write_text(
        &mut self,
        track: TrackNumber,
        timestamp_ns: u64,
        duration_ns: Option<u64>,
        cue: &TextCue<'_>,
    ) -> Result<(), MuxError> {
        self.as_dyn().write_text(track, timestamp_ns, duration_ns, cue)
    }

    /// Writes a frame with its [additional data](Packet::additions), for instance what a [`Reader`](crate::Reader) returned.
    ///
    /// The duration is only stored for text, like in most files, and in [detailed cues](SegmentHeader::has_detailed_cues). A frame
    /// with nothing to store is left out. To copy a file, the header must have the same tracks.
    ///
    /// # Errors
    ///
    /// Fails in the same cases as [`write_frame`](Self::write_frame), and when the frame ends after 2^63 ns.
    pub fn write_packet(&mut self, packet: Packet<'_>) -> Result<(), MuxError> {
        self.as_dyn().write_packet(packet)
    }

    /// Writes a frame.
    ///
    /// Frames must come in order of increasing timestamps, across all tracks. Equal timestamps are accepted. A video frame
    /// can also be older than the audio frames that are held. Those of 2^63 ns and more are refused.
    ///
    /// When a video is not in a codec of WebM, its frames come in the order in which they are decoded, and their timestamps can go
    /// back. The frames of the other tracks must then be in order within their track. They should come next to the video frames
    /// that are shown at the same time, since players do not look for them further than a second or so.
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
        self.as_dyn().write_frame(frame)
    }

    /// Writes a frame of any track. Returns `false` if there is nothing to store.
    ///
    /// Copies use it directly: a damaged duration does not stop them.
    pub(crate) fn write_unless_empty(&mut self, packet: Packet<'_>) -> Result<bool, MuxError> {
        self.as_dyn().write_unless_empty(packet)
    }

    /// Writes the header, and the start of the element for the attachments, whose content has this size.
    ///
    /// The muxer cannot be used until [`end_attachments`](Self::end_attachments).
    pub(crate) fn begin_attachments(&mut self, start: &[u8], size: u64) -> Result<(), MuxError> {
        self.as_dyn().begin_attachments(start, size)
    }

    /// Writes a part of the attachments.
    pub(crate) fn write_part(&mut self, bytes: &[u8]) -> Result<(), MuxError> {
        self.as_dyn().write(bytes)
    }

    pub(crate) fn end_attachments(&mut self) {
        self.segment.has_failed = false;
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
        self.as_dyn().finalize()?;
        Ok(self.segment.output.writer)
    }
}

impl<O: Output> Segment<O> {
    fn new(output: O, mut header: SegmentHeader, origin: u64) -> Result<Self, MuxError> {
        let kind = if output.is_seekable() {
            OutputKind::Seekable
        } else {
            OutputKind::Live
        };
        header.fill_uids();
        let encoded_header = EncodedHeader::new(&header, kind)?;
        // Nothing would tell where the list of a live output is.
        let has_event_list = header.has_event_list && output.is_seekable();
        let event_track = header.listed_track().filter(|_| has_event_list);
        Ok(Self {
            origin,
            position: 0,
            has_video: header.has_video(),
            is_reordered: header.tracks.iter().any(can_reorder),
            is_matroska: !header.is_webm(),
            cues_track: header.effective_cues_track(),
            is_video_indexed: {
                let indexed = header.tracks.get(header.effective_cues_track().index());
                indexed.is_some_and(Track::is_video)
            },
            last_track_timestamps_ns: vec![0; header.tracks.len()],
            header,
            encoded_header,
            is_header_written: false,
            cluster: None,
            cues: Vec::new(),
            is_cue_pending: false,
            is_keyframe_cluster: false,
            queue: VecDeque::new(),
            queued_bytes: 0,
            last_timestamp_ns: 0,
            duration: None,
            end_ns: 0,
            later_chapters: Vec::new(),
            later_tags: Vec::new(),
            protection: Protection::Missing,
            signer: None,
            event_list: event_track.map(|track| (track, EventListWriter::default())),
            has_failed: false,
            output,
        })
    }
}

impl AnySegment<'_> {
    fn set_cipher(&mut self, cipher: Cipher, first_iv: u64) -> Result<(), MuxError> {
        if self.is_header_written {
            return Err(MuxError::InvalidHeader("the cipher comes after the first frame"));
        }
        let mut encryptions = self.header.tracks.iter().filter_map(|track| track.encryption.as_ref());
        let first = encryptions
            .next()
            .ok_or(MuxError::InvalidHeader("no track is encrypted"))?;
        if encryptions.any(|other| other != first) {
            return Err(MuxError::InvalidHeader("the tracks have different keys"));
        }
        self.protection = Protection::Encrypt {
            cipher,
            next_iv: first_iv,
        };
        Ok(())
    }

    fn set_signer(&mut self, signer: Box<dyn FrameSigner + Send + Sync>) -> Result<(), MuxError> {
        if self.is_header_written {
            return Err(MuxError::InvalidHeader("the signer comes after the first frame"));
        }
        if !self.later_chapters.is_empty() || !self.later_tags.is_empty() {
            return Err(MuxError::InvalidHeader(LATER_IS_NOT_SIGNED));
        }
        let signer = Signer::new(signer, &self.header, &self.encoded_header.bytes)?;
        self.signer = Some(Box::new(signer));
        Ok(())
    }

    fn add_chapter(&mut self, mut chapter: Chapter) -> Result<(), MuxError> {
        if self.header.has_chapters() {
            return Err(MuxError::InvalidHeader("there are chapters at the start of the file"));
        }
        if self.signer.is_some() {
            return Err(MuxError::InvalidHeader(LATER_IS_NOT_SIGNED));
        }
        chapter.validate()?;
        chapter.uid.get_or_insert_with(random_uid);
        self.later_chapters.push(chapter);
        Ok(())
    }

    fn add_tag(&mut self, tag: Tag) -> Result<(), MuxError> {
        if self.signer.is_some() {
            return Err(MuxError::InvalidHeader(LATER_IS_NOT_SIGNED));
        }
        tag.validate(&self.header)?;
        self.later_tags.push(tag);
        Ok(())
    }

    fn write_text(
        &mut self,
        track: TrackNumber,
        timestamp_ns: u64,
        duration_ns: Option<u64>,
        cue: &TextCue<'_>,
    ) -> Result<(), MuxError> {
        let codec_id = &self.header.track(track).ok_or(MuxError::UnknownTrack(track))?.codec_id;
        if !matches!(codec_id, CodecId::WebVtt(_)) {
            return Err(MuxError::InvalidFrame("the track is not in WebVTT"));
        }
        let frame = Frame {
            track,
            timestamp_ns,
            is_keyframe: true,
            discard_padding_ns: None,
            data: &cue.encode()?,
        };
        self.write_packet(Packet {
            duration_ns,
            ..Packet::new(frame)
        })
    }

    fn write_packet(&mut self, packet: Packet<'_>) -> Result<(), MuxError> {
        let end_ns = packet.frame.timestamp_ns.checked_add(packet.duration_ns.unwrap_or(0));
        if !end_ns.is_some_and(|end_ns| end_ns <= MAX_TIME_NS) {
            return Err(MuxError::InvalidFrame(TIME_IS_TOO_LARGE));
        }
        self.write_unless_empty(packet).map(|_| ())
    }

    fn write_frame(&mut self, frame: Frame<'_>) -> Result<(), MuxError> {
        if self.header.track(frame.track).is_some_and(Track::is_text) {
            return Err(MuxError::InvalidFrame("text is written with another function"));
        }
        if self.write_unless_empty(Packet::new(frame))? {
            Ok(())
        } else {
            Err(MuxError::InvalidFrame("the frame is empty"))
        }
    }

    fn write_unless_empty(&mut self, packet: Packet<'_>) -> Result<bool, MuxError> {
        let frame = packet.frame;
        if self.has_failed {
            return Err(MuxError::AlreadyFailed);
        }
        let track = self
            .header
            .track(frame.track)
            .ok_or(MuxError::UnknownTrack(frame.track))?;
        if self.signer.as_ref().is_some_and(|signer| signer.track() == frame.track) {
            return Err(MuxError::InvalidFrame("only the muxer writes the signatures"));
        }
        let is_video = Track::is_video(track);
        let is_encrypted = track.encryption.is_some();
        let is_copied = match &self.protection {
            _ if !is_encrypted => false,
            Protection::Missing => return Err(MuxError::InvalidHeader("a track is encrypted, but there is no cipher")),
            Protection::Encrypt { .. } if !packet.additions.is_empty() => {
                return Err(MuxError::InvalidFrame("additional data cannot be encrypted"));
            }
            Protection::Encrypt { .. } => false,
            Protection::Copy => true,
        };
        let is_av1 = track.codec_id == CodecId::Av1 && !is_copied && !track.has_encodings();
        let block = Some(frame.data).filter(|_| is_av1).and_then(av1::block_data);
        let frame = match &block {
            Some(block) => Frame {
                data: &block.data,
                is_keyframe: frame.is_keyframe && block.is_keyframe,
                ..frame
            },
            None => frame,
        };
        let packet = Packet { frame, ..packet };

        if frame.data.is_empty() {
            return Ok(false);
        }
        let additions_len = packet.additions.iter().map(|addition| addition.data.len());
        let len = additions_len.fold(frame.data.len(), usize::saturating_add);
        let header_len = if is_encrypted { MAX_OVERHEAD } else { 0 };
        if len > MAX_FRAME_LEN - header_len {
            return Err(MuxError::InvalidFrame("the frame is too large"));
        }
        if packet.additions.iter().any(|addition| addition.id == 0) {
            return Err(MuxError::InvalidFrame("the ID of additional data is zero"));
        }
        if frame.timestamp_ns > MAX_TIME_NS {
            return Err(MuxError::InvalidFrame(TIME_IS_TOO_LARGE));
        }
        let previous_ns = if !self.is_reordered {
            self.last_timestamp_ns
        } else if can_reorder(track) {
            0
        } else {
            let last_ns = self.last_track_timestamps_ns.get(frame.track.index());
            last_ns.copied().unwrap_or(0)
        };
        if frame.timestamp_ns < previous_ns {
            return Err(MuxError::NonMonotonicTimestamp {
                previous_ns,
                timestamp_ns: frame.timestamp_ns,
            });
        }

        let is_out_of_reach = self.cluster.is_some() && self.relative_timecode(frame.timestamp_ns).is_none();
        let is_held = self.has_video && !is_video && !is_out_of_reach;
        if is_held {
            self.check_queueable(&packet)?;
        }

        // Stays set when one of the next steps fails.
        self.has_failed = true;
        self.write_header()?;
        if is_held {
            self.queue_frame(&packet);
        } else {
            self.write_now(packet, is_video)?;
        }
        self.has_failed = false;
        Ok(true)
    }

    fn write_header(&mut self) -> Result<(), MuxError> {
        if !self.is_header_written {
            let bytes = mem::take(&mut self.encoded_header.bytes);
            self.write(&bytes)?;
            self.is_header_written = true;
        }
        Ok(())
    }

    fn begin_attachments(&mut self, start: &[u8], size: u64) -> Result<(), MuxError> {
        if self.has_failed {
            return Err(MuxError::AlreadyFailed);
        }
        if !self.is_matroska {
            return Err(MuxError::InvalidHeader("a WebM file cannot have attached files"));
        }
        if self.is_header_written {
            return Err(MuxError::InvalidHeader("the attached files come after the first frame"));
        }
        if self.signer.is_some() {
            return Err(MuxError::InvalidHeader(
                "the attached files of a signed file would not be signed",
            ));
        }
        self.has_failed = true;
        self.write_header()?;
        let position = self.segment_position();
        let entries = &mut self.encoded_header.seek_entries;
        // The last one is for the first cluster, which comes after them.
        if let Some(cluster) = entries.iter_mut().find(|entry| entry.id == id::CLUSTER) {
            *cluster = SeekEntry {
                id: id::ATTACHMENTS,
                position,
            };
        }
        entries.push(SeekEntry {
            id: id::CLUSTER,
            position: position + start.len() as u64 + size,
        });
        self.write(start)
    }

    /// Writes a frame, after the ones that were held.
    fn write_now(&mut self, packet: Packet<'_>, is_video: bool) -> Result<(), MuxError> {
        let frame = packet.frame;
        let needs_cluster = match self.relative_timecode(frame.timestamp_ns) {
            None => true,
            Some(relative) => {
                let age = u64::try_from(relative).unwrap_or(0);
                (frame.is_keyframe && is_video)
                    || age.saturating_mul(self.header.timecode_scale_ns) >= MAX_CLUSTER_DURATION_NS
            }
        };
        if needs_cluster {
            self.start_cluster(frame.timestamp_ns)?;
            self.is_keyframe_cluster = frame.is_keyframe && is_video;
        }
        let limit_ns = if self.header.has_sorted_blocks {
            frame.timestamp_ns
        } else {
            u64::MAX
        };
        self.write_queued_until(limit_ns)?;

        self.write_block(packet)?;
        self.set_last_timestamp(frame.track, frame.timestamp_ns);
        Ok(())
    }

    fn finalize(&mut self) -> Result<(), MuxError> {
        if self.has_failed {
            return Err(MuxError::AlreadyFailed);
        }
        if self.cluster.is_none() {
            return Err(MuxError::NoFrames);
        }
        self.write_all_queued()?;
        if self.signer.is_some() {
            self.write_signature(Some(self.last_timestamp_ns.max(self.end_ns)))?;
        }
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
        // Just before the index: Chromium would download it with the index if it was after.
        if let Some((track, events)) = self.event_list.take() {
            events.write(self.segment_position(), track.get(), |bytes| self.write(bytes))?;
        }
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

        self.output.flush()?;
        Ok(())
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
            put_master(&mut bytes, id::CHAPTERS, |out| {
                put_chapters(out, &Edition::default(), &chapters, !self.is_matroska);
            });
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

    fn check_queueable(&self, packet: &Packet<'_>) -> Result<(), MuxError> {
        let frame = packet.frame;
        if self.queued_bytes.saturating_add(memory_size(packet)) > MAX_QUEUED_BYTES {
            return Err(MuxError::TooMuchQueuedAudio);
        }
        // Same limitation as libwebm, which forgets the reference of the frames that it holds.
        if !frame.is_keyframe && frame.has_padding() {
            return Err(MuxError::InvalidFrame("held audio with padding is not a keyframe"));
        }
        Ok(())
    }

    fn queue_frame(&mut self, packet: &Packet<'_>) {
        let frame = packet.frame;
        self.queued_bytes += memory_size(packet);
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
                duration_ns: packet.duration_ns,
                data: frame.data.to_vec(),
                additions: packet.additions.to_vec(),
                is_invisible: packet.is_invisible,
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
        self.relative_timecode(frame.timestamp_ns).is_some()
    }

    /// Returns a time in the current cluster, in timecode units, or `None` when it cannot hold it.
    ///
    /// It is only negative next to pictures that come after later ones.
    fn relative_timecode(&self, timestamp_ns: u64) -> Option<i16> {
        let cluster = self.cluster.as_ref()?;
        let relative = relative(self.timecode(timestamp_ns), cluster.timecode);
        let first = if self.is_reordered { MIN_BLOCK_TIMECODE } else { 0 };
        i16::try_from(relative)
            .ok()
            .filter(|relative| i64::from(*relative) >= first)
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
        let packet = frame.as_packet();
        self.queued_bytes -= memory_size(&packet);
        self.write_block(packet)?;
        if frame.timestamp_ns > self.last_timestamp_ns || self.is_reordered {
            self.set_last_timestamp(frame.track, frame.timestamp_ns);
        }
        Ok(())
    }

    fn set_last_timestamp(&mut self, track: TrackNumber, timestamp_ns: u64) {
        self.last_timestamp_ns = if self.is_reordered {
            timestamp_ns.max(self.last_timestamp_ns)
        } else {
            timestamp_ns
        };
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
        self.is_keyframe_cluster = false;
        let position = self.segment_position();
        let previous = self.cluster.as_ref().filter(|_| self.header.has_previous_sizes);
        let previous_size = previous.map(|cluster| position - cluster.position);

        let mut bytes = Vec::new();
        put_id(&mut bytes, id::CLUSTER);
        let size_offset = self.position + bytes.len() as u64;
        bytes.extend_from_slice(&UNKNOWN_SIZE);
        let payload_start = bytes.len();
        put_uint(&mut bytes, id::TIMECODE, timecode);
        if let Some(size) = previous_size {
            put_uint(&mut bytes, id::PREV_SIZE, size);
        }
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

    /// Writes a frame in the current cluster, and a signature when it is time for one.
    ///
    /// A frame that is not a keyframe depends on the last one of its track.
    fn write_block(&mut self, packet: Packet<'_>) -> Result<(), MuxError> {
        if self.put_block(packet)? {
            self.write_signature(None)?;
        }
        Ok(())
    }

    /// Writes a signature after the last frame. `end_ns` is the end of the recording, if this is it.
    fn write_signature(&mut self, end_ns: Option<u64>) -> Result<(), MuxError> {
        let Some(signer) = &mut self.signer else {
            return Ok(());
        };
        let (data, duration_ns) = signer.sign(end_ns)?;
        let frame = Frame {
            track: signer.track(),
            timestamp_ns: signer.time_ns(),
            is_keyframe: true,
            discard_padding_ns: None,
            data: &data,
        };
        self.put_block(Packet {
            duration_ns: Some(duration_ns),
            ..Packet::new(frame)
        })?;
        Ok(())
    }

    /// Writes a block in the current cluster, and its cue point when it is the first one of the indexed track. Returns whether it is
    /// time to sign.
    fn put_block(&mut self, packet: Packet<'_>) -> Result<bool, MuxError> {
        let mut frame = packet.frame;
        let encrypted = self
            .header
            .track(frame.track)
            .filter(|track| track.encryption.is_some())
            .and_then(|track| self.protection.encrypt(track, frame.data));
        if let Some(data) = &encrypted {
            frame.data = data;
        }
        let timecode = self.timecode(frame.timestamp_ns);
        let track = self.header.track(frame.track);
        let is_text = track.is_some_and(Track::is_extra);
        let timecode_scale_ns = self.header.timecode_scale_ns;
        let to_duration = |duration_ns: u64| {
            let end = frame.timestamp_ns.saturating_add(duration_ns) / timecode_scale_ns;
            (end - timecode).max(duration_ns.min(1))
        };
        let reference_ns = self.last_track_timestamps_ns.get(frame.track.index()).copied();
        let reference = self.timecode(reference_ns.unwrap_or_default());
        let relative_timecode = self
            .relative_timecode(frame.timestamp_ns)
            .ok_or(MuxError::TimestampOutOfRange)?;
        // A signed file cannot have such a frame, which some players would show.
        let is_invisible = packet.is_invisible && self.is_matroska && self.signer.is_none();
        let other_flags = if is_invisible { INVISIBLE_FLAG } else { 0 };
        let [timecode_high, timecode_low] = relative_timecode.to_be_bytes();
        let block_header = |flags: u8| {
            [
                0x80 | frame.track.get(), // One byte variable-length integer.
                timecode_high,
                timecode_low,
                flags | other_flags,
            ]
        };
        let block_len = BLOCK_HEADER_LEN + frame.data.len();

        let mut before = Vec::with_capacity(32);
        let mut after = Vec::new();
        match frame.discard_padding_ns.filter(|padding| *padding != 0) {
            padding if is_text || !packet.additions.is_empty() => {
                put_additions(&mut after, packet.additions);
                if let Some(duration_ns) = packet.duration_ns.filter(|_| is_text) {
                    put_uint(&mut after, id::BLOCK_DURATION, to_duration(duration_ns));
                }
                if let Some(padding) = padding {
                    put_int(&mut after, id::DISCARD_PADDING, padding);
                }
                if !frame.is_keyframe && !is_text {
                    put_int(&mut after, id::REFERENCE_BLOCK, relative(reference, timecode));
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
                    put_uint(&mut after, id::REFERENCE_BLOCK, reference);
                }
                put_block_group(&mut before, &block_header(0), frame.data.len(), after.len());
            }
        }

        let default_duration_ns = track.and_then(|track| track.default_duration_ns);
        let duration = packet.duration_ns.or(default_duration_ns).map(to_duration);

        let must_sign = match &mut self.signer {
            Some(signer) => {
                let stored = Packet {
                    frame: Frame {
                        // A text always looks like one.
                        is_keyframe: frame.is_keyframe || is_text,
                        ..frame
                    },
                    ..packet
                };
                let duration = packet.duration_ns.filter(|_| is_text).map(to_duration);
                // The time of a signature never goes back.
                let time_ns = if self.is_reordered {
                    frame.timestamp_ns.max(signer.time_ns())
                } else {
                    frame.timestamp_ns
                };
                signer.add(&stored, timecode, duration, time_ns)
            }
            None => false,
        };

        if let Some((_, events)) = self.event_list.as_mut().filter(|(events, _)| *events == frame.track) {
            let has_padding = frame.discard_padding_ns.is_some_and(|padding| padding != 0);
            if packet.additions.is_empty() && !has_padding {
                events.push(timecode, packet.duration_ns.map(to_duration), frame.data);
            } else {
                events.give_up();
            }
        }

        self.write_parts(&[&before, frame.data, &after])?;

        if let Some(cluster) = &mut self.cluster {
            let block_position = cluster.payload_size;
            cluster.payload_size += (before.len() + frame.data.len() + after.len()) as u64;
            cluster.block_count += 1;
            if self.is_cue_pending && frame.track == self.cues_track {
                self.is_cue_pending = false;
                // The keyframe of another video started the cluster, and this picture needs the ones before it.
                let is_between_keyframes = self.is_keyframe_cluster && self.is_video_indexed;
                if !frame.is_keyframe && (self.header.has_only_keyframe_cues || is_between_keyframes) {
                    return Ok(must_sign);
                }
                self.cues.push(CuePoint {
                    timecode,
                    cluster_position: cluster.position,
                    block_number: cluster.block_count,
                    block_position,
                    duration: duration.filter(|duration| *duration > 0),
                });
            }
        }
        Ok(must_sign)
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
                    if self.header.has_detailed_cues {
                        put_uint(out, id::CUE_RELATIVE_POSITION, cue.block_position);
                        if let Some(duration) = cue.duration {
                            put_uint(out, id::CUE_DURATION, duration);
                        }
                    }
                    if cue.block_number > 1 {
                        put_uint(out, id::CUE_BLOCK_NUMBER, cue.block_number);
                    }
                });
            });
        }
        points
    }

    fn write(&mut self, bytes: &[u8]) -> Result<(), MuxError> {
        self.write_parts(&[bytes])
    }

    fn write_parts(&mut self, parts: &[&[u8]]) -> Result<(), MuxError> {
        self.output.write_parts(parts)?;
        self.position += parts.iter().map(|part| part.len() as u64).sum::<u64>();
        Ok(())
    }

    /// Overwrites bytes at an offset from the start of the file. Does nothing when the output is live.
    fn patch(&mut self, offset: u64, bytes: &[u8]) -> Result<(), MuxError> {
        let end = self.origin + self.position;
        self.output.patch(self.origin + offset, bytes, end)?;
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

fn put_additions(out: &mut Vec<u8>, additions: &[BlockAddition]) {
    if additions.is_empty() {
        return;
    }
    put_master(out, id::BLOCK_ADDITIONS, |out| {
        for addition in additions {
            put_master(out, id::BLOCK_MORE, |out| {
                put_uint(out, id::BLOCK_ADD_ID, addition.id);
                put_bytes(out, id::BLOCK_ADDITIONAL, &addition.data);
            });
        }
    });
}

/// Returns a timecode as a difference from `origin`.
fn relative(timecode: u64, origin: u64) -> i64 {
    let difference = i64::try_from(timecode.abs_diff(origin)).unwrap_or(i64::MAX);
    if timecode < origin {
        -difference
    } else {
        difference
    }
}

#[allow(clippy::cast_precision_loss)] // The result is stored as a 32-bit float anyway.
pub(crate) fn ratio(value: u64, divisor: u64) -> f64 {
    value as f64 / divisor as f64
}

#[allow(clippy::cast_possible_truncation)] // The file format of libwebm has 32-bit floats.
pub(crate) fn to_f32(value: f64) -> f32 {
    value as f32
}
