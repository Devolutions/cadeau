//! Reads the frames of a file, and seeks in it.
//!
//! The cues only tell where to start looking: what [`Reader::seek`] returns always comes from the blocks. It thus finds the
//! same frames in files that have no cues, or wrong ones.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Seek, Write};
use std::ops::Range;
use std::{mem, vec};

use crate::attachment::{copy_attachments, Attachment};
use crate::ebml::id;
use crate::encoding::{Storage, TrackEncoding, Zlib, ZlibDecoder};
use crate::encryption::{Cipher, EncryptedFrame, FrameCipher, Keys};
use crate::event_list::{self, EventList, FoundList};
use crate::header::{BlockAddition, CodecId, SegmentHeader, Track, TrackNumber};
use crate::metadata::resolve_tags;
use crate::mux::{Frame, Muxer, MAX_TIME_NS};
use crate::opus;
use crate::order::can_reorder;
use crate::parse::{
    read_block, read_block_group, read_cues, read_header, valid, AdditionRange, AnySource, Block, Cue, Detail, Element,
    FrameRange, Input, InputHeader, ParseError, Result, Source,
};
use crate::remux::{map_all_tracks, LeftOutTrack, RemuxError, TrackMapping};
#[cfg(feature = "matroska")]
use crate::sound::SoundFormat;
use crate::text::TextCue;
use crate::{vorbis, webvtt};

/// Reads the frames of a WebM file in order, from the start or from any time.
///
/// The file may be cut short, or still be growing: the frames that are complete can be read, and
/// [`refresh`](Self::refresh) looks for more. A live recording, without cues, can also be sought: the reader looks through
/// the headers of its clusters or blocks, and remembers where they are.
///
/// # Examples
///
/// ```no_run
/// use std::fs::File;
///
/// use xmf_webm::Reader;
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let mut reader = Reader::new(File::open("recording.webm")?)?;
/// for track in &reader.header().tracks {
///     println!("{:?}", track.codec_id);
/// }
/// // Decoding can start from the last keyframe before 60 seconds.
/// reader.seek(60_000_000_000)?;
/// while let Some(packet) = reader.next_frame()? {
///     println!("{} ns: {} bytes", packet.frame.timestamp_ns, packet.frame.data.len());
/// }
/// # Ok(())
/// # }
/// ```
#[derive(Debug)]
pub struct Reader<R: ?Sized> {
    header: SegmentHeader,
    attachments: Vec<Attachment>,
    tracks: Vec<TrackMapping>,
    segment: Segment,
    index: Index,
    cursor: Cursor,
    block: Option<OpenBlock>,
    /// The last frame.
    data: Vec<u8>,
    /// Where it is in the file, if it is there as it is.
    data_range: Option<Range<u64>>,
    /// What goes with the last frame.
    additions: Vec<BlockAddition>,
    clock: PacketClock,
    /// Tracks whose frames are skipped.
    disabled: BTreeSet<TrackNumber>,
    keys: Keys,
    zlib: Option<Zlib>,
    is_matroska: bool,
    /// Whether the header has all that the file has, also how the frames are compressed.
    is_complete: bool,
    /// Whether to return the frames of the encrypted tracks as they are in the file.
    is_raw: bool,
    /// Whether an error prevents from going further.
    is_stopped: bool,
    // The last one, for `AnyReader`.
    source: Source<R>,
}

/// Reader of any type. See [`AnySource`].
pub(crate) type AnyReader<'input> = Reader<dyn Input + 'input>;

/// Frame with what goes with it, returned by [`Reader::next_frame`] or for [`Muxer::write_packet`](crate::Muxer::write_packet).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Packet<'a> {
    /// The frame, ready for a [`Muxer`](crate::Muxer) that has the same [header](Reader::header).
    pub frame: Frame<'a>,
    /// How long the frame lasts, when the file tells it.
    pub duration_ns: Option<u64>,
    /// Additional data, such as the transparency of the picture.
    pub additions: &'a [BlockAddition],
    /// Whether the frame is only there for the next ones, and must not be shown. WebM does not have this, and a muxer only keeps it
    /// in Matroska files that are not signed.
    pub is_invisible: bool,
}

impl<'a> Packet<'a> {
    /// Creates a packet that has only a frame.
    #[must_use]
    pub const fn new(frame: Frame<'a>) -> Self {
        Self {
            frame,
            duration_ns: None,
            additions: &[],
            is_invisible: false,
        }
    }
}

/// What may change in the header of a file that is still being written.
#[derive(Debug)]
struct Segment {
    start: u64,
    duration_ns: Option<u64>,
    /// End of the segment, when it is known and within the file.
    stop: Option<u64>,
    cues_position: Option<u64>,
}

impl Segment {
    fn new(input: &InputHeader) -> Self {
        let info = &input.info;
        // Checked by the parser: it fits in 63 bits.
        #[allow(
            clippy::cast_precision_loss,
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss
        )]
        let to_ns = |duration: f64| (duration * info.timecode_scale_ns as f64).round() as u64;
        Self {
            duration_ns: input.duration().filter(|duration| *duration > 0.0).map(to_ns),
            start: input.segment_start,
            stop: input.segment_stop(),
            cues_position: input.cues_position,
        }
    }
}

/// How many cues can lead nowhere. With more of them, the cues belong to another file, or to one that was changed.
const MAX_WRONG_CUES: usize = 100;

/// Where clusters are.
#[derive(Debug, Default)]
struct Index {
    /// Position of the first element that may be a cluster.
    start: u64,
    /// Clusters found so far, by position.
    clusters: BTreeMap<u64, KnownCluster>,
    /// Sorted by position, with one per cluster. Absent when they were not read yet.
    cues: Option<Vec<Cue>>,
    /// Number of cues that were removed since they are wrong.
    wrong_cues: usize,
    /// Positions of blocks from the cues, from the start of the payload of their cluster. The key is the position of the
    /// cluster and the timecode of the block.
    blocks: BTreeMap<(u64, i64), u64>,
    /// Whether the cues have such positions, or durations.
    are_cues_detailed: bool,
}

impl Index {
    /// Adds a cluster, if its timecode is known.
    fn add(&mut self, cluster: OpenCluster) -> Option<KnownCluster> {
        let known = KnownCluster {
            timecode: i64::try_from(cluster.timecode?).ok()?,
            next: cluster.stop,
        };
        self.clusters.insert(cluster.start, known);
        Some(known)
    }
}

#[derive(Debug, Clone, Copy)]
struct KnownCluster {
    timecode: i64,
    /// Where to look for the next one, once it is known.
    next: Option<u64>,
}

/// Block whose first frames may have been read.
#[derive(Debug)]
struct OpenBlock {
    track: TrackNumber,
    /// Timestamp of the next frame.
    timestamp_ns: u64,
    /// Duration of each frame.
    duration_ns: Option<u64>,
    /// Whether the duration of each frame comes from its data.
    are_packets_timed: bool,
    is_keyframe: bool,
    is_invisible: bool,
    discard_padding_ns: Option<i64>,
    /// Given with the first frame.
    additions: Vec<AdditionRange>,
    frames: vec::IntoIter<FrameRange>,
}

/// Tells the duration of the packets of the blocks that do not have one.
#[derive(Debug, Default)]
pub(crate) struct PacketClock {
    /// Tracks of Vorbis with valid headers.
    vorbis: BTreeMap<TrackNumber, VorbisClock>,
    /// Tracks that only Matroska files have, and that are copied as such.
    #[cfg(feature = "matroska")]
    others: BTreeMap<TrackNumber, SoundFormat>,
}

#[derive(Debug)]
struct VorbisClock {
    modes: vorbis::Modes,
    /// The first byte of the previous packet, when it is known.
    previous: Option<u8>,
}

impl PacketClock {
    pub(crate) fn new(header: &SegmentHeader) -> Self {
        let to_clock = |(index, track): (usize, &Track)| {
            let private_data = track
                .codec_private
                .as_deref()
                .filter(|_| track.codec_id == CodecId::Vorbis)?;
            let clock = VorbisClock {
                modes: vorbis::Modes::parse(private_data)?,
                previous: None,
            };
            Some((header.track_number(index)?, clock))
        };
        #[cfg(feature = "matroska")]
        let to_format = |(index, track)| Some((header.track_number(index)?, SoundFormat::new(track)?));
        Self {
            vorbis: header.tracks.iter().enumerate().filter_map(to_clock).collect(),
            #[cfg(feature = "matroska")]
            others: header
                .tracks
                .iter()
                .enumerate()
                .filter(|_| header.is_matroska)
                .filter_map(to_format)
                .collect(),
        }
    }

    /// Forgets the previous packets, since the next ones do not follow them.
    fn reset(&mut self) {
        self.vorbis.values_mut().for_each(|clock| clock.previous = None);
    }

    /// Forgets the previous packet of a track.
    fn reset_track(&mut self, track: TrackNumber) {
        if let Some(clock) = self.vorbis.get_mut(&track) {
            clock.previous = None;
        }
    }

    /// Returns the duration of the next packet of a track, or 0 if it does not tell it.
    pub(crate) fn next_ns(&mut self, track: TrackNumber, codec_id: Option<&CodecId>, packet: &[u8]) -> u64 {
        let duration_ns = match (codec_id, self.vorbis.get_mut(&track)) {
            (Some(CodecId::Opus), _) => opus::packet_duration_ns(packet),
            (_, Some(VorbisClock { modes, previous })) => {
                let duration_ns = modes.packet_duration_ns(previous.as_ref().map(std::slice::from_ref), packet);
                *previous = packet.first().copied();
                duration_ns
            }
            #[cfg(feature = "matroska")]
            _ => self.others.get(&track).and_then(|format| format.duration_ns(packet)),
            #[cfg(not(feature = "matroska"))]
            _ => None,
        };
        duration_ns.unwrap_or(0)
    }
}

/// What a file tells about a block, without the data of its frames.
#[derive(Debug)]
pub(crate) struct BlockInfo {
    pub(crate) track: TrackNumber,
    /// Timestamp of the first frame.
    pub(crate) timestamp_ns: u64,
    /// Duration of each frame.
    pub(crate) duration_ns: Option<u64>,
    pub(crate) is_keyframe: bool,
    pub(crate) is_invisible: bool,
    pub(crate) discard_padding_ns: Option<i64>,
    pub(crate) additions: Vec<AdditionRange>,
    pub(crate) frames: Vec<FrameRange>,
}

/// Position in the elements of the segment and of its clusters.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Cursor {
    position: u64,
    cluster: Option<OpenCluster>,
}

#[derive(Debug, Clone, Copy)]
struct OpenCluster {
    start: u64,
    timecode: Option<u64>,
    /// Absent when the size of the cluster is unknown, as in live recordings.
    stop: Option<u64>,
}

/// What a cursor moved over.
#[derive(Debug)]
pub(crate) enum Step {
    /// The header of a cluster. The cursor is now inside.
    Cluster,
    Block(Block),
    Other(Element),
    /// Nothing: the next element is absent or incomplete.
    End,
}

impl<R: Read + Seek> Reader<R> {
    /// Reads the headers of a file.
    ///
    /// # Errors
    ///
    /// Fails when the input fails, or when it is not a WebM file. With [`ParseError::Truncated`], the headers are not
    /// complete: if the file is still being written, this can be tried again later.
    pub fn new(input: R) -> Result<Self> {
        let mut source = Source::new(input)?;
        let input = read_whole_header(&mut source, Detail::All)?;
        Ok(Self::with_input(source, input))
    }

    /// Does the same as [`new`](Self::new), and also gives the texts that only Matroska files have.
    ///
    /// - Tracks of [SRT](crate::CodecId::Srt), which WebM does not allow.
    /// - WebVTT that is not stored as in WebM files (`S_TEXT/WEBVTT`). The reader gives it as if it was: these tracks have
    ///   [`CodecId::WebVtt`], and [`TextCue::parse`](crate::TextCue::parse) reads their frames. Their styles are in
    ///   [`Track::codec_private`]. They are left out when they are encrypted.
    ///
    /// The other functions of this crate leave these tracks out, unless they get such a reader. Their copy is then a Matroska file if there is
    /// SRT.
    ///
    /// # Errors
    ///
    /// Fails in the same cases as [`new`](Self::new).
    pub fn new_matroska(input: R) -> Result<Self> {
        let mut source = Source::new(input)?;
        let input = read_whole_header(&mut source, Detail::All)?;
        Ok(Self::with_all_tracks(source, input))
    }

    /// Does the same as [`new`](Self::new), and gives all that a Matroska file has, so that its copies lose nothing.
    ///
    /// - All the tracks: subtitles of any codec, buttons and so on, with the settings that WebM does not have
    ///   ([`Track::purpose`], [`Track::other_elements`] and the ones of the video and of the sound).
    /// - Chapters [inside others](crate::Chapter::chapters), hidden ones, and [other lists](SegmentHeader::other_chapters) of chapters.
    ///   Otherwise, the header has the chapters of the first list one after the other.
    /// - Tags about a list of chapters or an [attachment](Self::attachments), and the [IDs](SegmentHeader::ids) of the file.
    /// - WebVTT that is not stored as in WebM files has the codec `S_TEXT/WEBVTT`, and its frames are as they are.
    /// - The functions that copy files keep the frames that are [compressed](Self::track_encoding) as they are.
    ///   [`next_frame`](Self::next_frame) still needs a [decoder](Self::set_zlib_decoder) for them.
    ///
    /// The copies are then [Matroska](SegmentHeader::is_matroska) files if this one is. With a WebM file, this is [`new`](Self::new).
    ///
    /// # Errors
    ///
    /// Fails in the same cases as [`new`](Self::new).
    pub fn new_complete(input: R) -> Result<Self> {
        let mut source = Source::new(input)?;
        let input = read_whole_header(&mut source, Detail::Complete)?;
        Ok(Self::with_input(source, input))
    }

    /// Reads a file whose headers were read, without the texts that WebM does not have, unless the headers are complete.
    pub(crate) fn with_input(source: Source<R>, mut input: InputHeader) -> Self {
        if !input.is_complete {
            input.leave_out_matroska_texts();
        }
        Self::with_all_tracks(source, input)
    }

    fn with_all_tracks(source: Source<R>, input: InputHeader) -> Self {
        let segment = Segment::new(&input);
        let start = input.clusters_position();

        let mut header = SegmentHeader::new("Devolutions Cadeau");
        header.timecode_scale_ns = input.info.timecode_scale_ns;
        header.title = input.info.title;
        header.date_utc_ns = input.info.date_utc_ns;
        header.set_chapter_lists(input.chapters);
        header.ids = input.info.ids;
        header.other_elements = input.info.other_elements;
        header.is_matroska = input.is_complete;
        let tracks = map_all_tracks(input.tracks, &mut header);
        header.tags = resolve_tags(input.tags, &header);
        Self {
            clock: PacketClock::new(&header),
            header,
            attachments: input.attachments,
            tracks,
            segment,
            index: Index {
                start,
                ..Index::default()
            },
            cursor: Cursor::at(start),
            block: None,
            data: Vec::new(),
            data_range: None,
            additions: Vec::new(),
            disabled: BTreeSet::new(),
            keys: Keys::default(),
            zlib: None,
            is_matroska: input.is_matroska,
            is_complete: input.is_complete,
            is_raw: false,
            is_stopped: false,
            source,
        }
    }

    /// Forgets the type of the input.
    pub(crate) fn as_dyn(&mut self) -> &mut AnyReader<'_> {
        self
    }

    /// Reads a part of the file at a position in [`attachments`](Self::attachments), from `offset`.
    ///
    /// Returns how many bytes of `buffer` were filled. This is less than its size only at the end of the content, and 0 after it.
    /// The position in the frames does not change.
    ///
    /// # Errors
    ///
    /// Fails when the input fails, or when the file became shorter.
    pub fn read_attachment(&mut self, index: usize, offset: u64, buffer: &mut [u8]) -> Result<usize> {
        self.as_dyn().read_attachment(index, offset, buffer)
    }

    /// Returns the next frame, or `None` at the end. It is also the end where the file is cut short.
    ///
    /// Frames are in the order of the file. Those of different tracks may thus not be in the order of their timestamps. A
    /// negative timestamp is changed to 0.
    ///
    /// # Errors
    ///
    /// Fails when the file is damaged. After a damaged cluster whose size is known, this continues with the next cluster.
    /// Otherwise, there are no more frames until the next [`seek`](Self::seek) or [`refresh`](Self::refresh).
    ///
    /// Also fails when the input does, with [`ParseError::Io`]. The next call tries to read the same frame again, so a program
    /// that ignores this error may never end.
    ///
    /// Also fails with [`ParseError::Encoded`] at each block whose frames are [compressed or encrypted](Self::track_encoding),
    /// then continues with the next one. To ignore them, [disable](Self::set_track_enabled) their track. With a
    /// [wrong key](Self::add_cipher), each frame gives [`ParseError::WrongKey`] in the same way. This is also the case with the
    /// right key when the first key frame is damaged, up to the next one.
    pub fn next_frame(&mut self) -> Result<Option<Packet<'_>>> {
        self.as_dyn().next_frame()
    }

    /// Returns where the list of the events is in the file, if it has [one](SegmentHeader::has_event_list).
    ///
    /// This only reads a few bytes near the end of the file. A player that downloads the file can then get the list at once. The
    /// events themselves are not checked: [`event_list`](Self::event_list) can still return `None`.
    ///
    /// # Errors
    ///
    /// Fails when the input fails.
    pub fn event_list_range(&mut self) -> Result<Option<Range<u64>>> {
        Ok(self.as_dyn().find_event_list()?.map(|(list, _)| list.range))
    }

    /// Reads the list of the events, or returns `None` if the file has no [list](SegmentHeader::has_event_list), or a damaged one.
    ///
    /// There can be events without a list: [`next_frame`](Self::next_frame) finds them. The position in the frames does not change.
    ///
    /// The list is not compared with the events, which [`check_event_list`](crate::check_event_list) does, and also
    /// [`check_signatures`](crate::check_signatures) for a signed file. To copy a file, take
    /// its frames, and not what the list has.
    ///
    /// # Errors
    ///
    /// Fails when the input fails.
    pub fn event_list(&mut self) -> Result<Option<EventList>> {
        self.as_dyn().event_list()
    }

    /// Moves to the last keyframe at or before `time_ns`, and returns its timestamp.
    ///
    /// It is a keyframe of the first video track, or of the first audio track when there is no video. The next frames are
    /// this one and those that follow it in the file, of all the tracks. A text that started before is not among them. If all
    /// keyframes are later, this moves to the first one. Without any keyframe, this moves to the start and returns `None`.
    ///
    /// The first time, this can take as long as reading the headers of all the blocks, when the file has no cues.
    ///
    /// # Errors
    ///
    /// Fails when the input fails. The position does not change then, and this can be tried again: what was found is kept. Where
    /// the file is damaged, this ignores what cannot be read.
    pub fn seek(&mut self, time_ns: u64) -> Result<Option<u64>> {
        self.as_dyn().seek(time_ns)
    }

    /// Looks for what was added to a file that is still being written. The position does not change.
    ///
    /// After the last frame, this allows [`next_frame`](Self::next_frame) to return the next ones. The duration, chapters, tags
    /// and attachments can also become known.
    ///
    /// # Errors
    ///
    /// Fails when the input fails.
    pub fn refresh(&mut self) -> Result<()> {
        self.as_dyn().refresh()
    }
}

impl<R: ?Sized> Reader<R> {
    /// Returns the data of the last frame of [`next_frame`](Self::next_frame) again, and where it is in the file.
    ///
    /// The place is `None` if the data is not in the file as it was returned: encrypted, compressed, or without its first bytes. Programs can use it to
    /// refer to the frames without keeping them in memory.
    #[must_use]
    pub fn last_frame(&self) -> (&[u8], Option<Range<u64>>) {
        (&self.data, self.data_range.clone())
    }

    /// Returns the number that a track has in the file, which other programs show. It can be different from the one in the header.
    #[must_use]
    pub fn input_number(&self, track: TrackNumber) -> Option<u64> {
        let mapping = self.tracks.iter().find(|mapping| mapping.output == Some(track));
        mapping.map(|mapping| mapping.input_number)
    }

    /// Lists the tracks that are not copied, including those that are not in the header, since this crate does not know them.
    #[must_use]
    pub fn tracks_without(&self, is_copied: impl Fn(TrackNumber) -> bool) -> Vec<LeftOutTrack> {
        let is_left_out = |mapping: &&TrackMapping| !mapping.output.is_some_and(&is_copied);
        let to_track = |mapping: &TrackMapping| LeftOutTrack {
            number: mapping.input_number,
            kind: mapping.kind,
            codec_id: mapping.codec_id.clone(),
        };
        self.tracks.iter().filter(is_left_out).map(to_track).collect()
    }

    /// Returns the tracks and the general information of the file.
    ///
    /// This has only video, audio and WebVTT tracks, and other texts with [`new_matroska`](Self::new_matroska). The frames refer to them by their position here, which is not always
    /// their number in the file. The name of the application that wrote the file is not kept.
    ///
    /// Chapters and tags can be after the frames. This has them if the start of the file tells where they are, which is not
    /// the case for a live recording.
    pub fn header(&self) -> &SegmentHeader {
        &self.header
    }

    /// Returns whether the file says that it is a Matroska one, and not a WebM one.
    ///
    /// It can still have only what WebM allows. On the other hand, it can have tracks that are not in the
    /// [header](Self::header).
    pub fn is_matroska(&self) -> bool {
        self.is_matroska
    }

    /// Returns where the next frame, or what is before it, starts in the file.
    ///
    /// After [`seek`](Self::seek), this tells two keyframes with the same time apart, which damaged files can have.
    #[must_use]
    pub fn position(&self) -> u64 {
        self.cursor.position
    }

    /// Returns the files that are inside this one. WebM files have none, but other Matroska files can.
    ///
    /// Those that are after the frames are only known if the start of the file tells where they are.
    pub fn attachments(&self) -> &[Attachment] {
        &self.attachments
    }

    /// Returns the duration, or `None` if the file does not tell it, like a recording that is not finished.
    ///
    /// [Seeking](Self::seek) to `u64::MAX` gives the time of the last keyframe, which is close to it.
    pub fn duration_ns(&self) -> Option<u64> {
        self.segment.duration_ns
    }

    /// Returns the next event of a list, as [`next_frame`](Self::next_frame) gives it, or `None` at the end.
    ///
    /// [`TextCue::parse`](crate::TextCue::parse) reads its data. The position in the frames does not change.
    ///
    /// # Errors
    ///
    /// Fails in the same cases as [`next_frame`](Self::next_frame) for an event that is encrypted, then continues with the next
    /// one. Without the key, each event gives [`ParseError::Encoded`]. With a wrong key, each one gives [`ParseError::WrongKey`], also
    /// when no key frame of the video was read yet.
    pub fn next_event(&mut self, list: &mut EventList) -> Result<Option<Packet<'_>>> {
        let Some(event) = list.next_event(&mut self.data) else {
            return Ok(None);
        };
        let mapping = self.tracks.iter().find(|mapping| mapping.output == Some(list.track));
        if let Some(encoding) = mapping.and_then(|mapping| self.unread_encoding(mapping)) {
            return Err(ParseError::Encoded {
                track: list.track,
                encoding,
            });
        }
        let encryption = mapping.and_then(|mapping| mapping.storage.encryption());
        if let (Some(encryption), Some(track)) = (encryption.filter(|_| !self.is_raw), self.header.track(list.track)) {
            let frame = EncryptedFrame {
                track: list.track,
                codec: &track.codec_id,
                is_keyframe: true,
                offset: list.offset,
            };
            self.keys.decrypt(encryption, frame, &mut self.data)?;
            // A list can be read before any key frame, which would tell whether the key is right.
            if !self.keys.is_checked(encryption) && TextCue::parse(&self.data).is_none() {
                return Err(ParseError::WrongKey { track: list.track });
            }
        }
        let to_ns = |timecode: u64| i64::try_from(timecode).ok().and_then(|timecode| self.to_ns(timecode));
        let duration_ns = event.duration.map(|duration| to_ns(duration).unwrap_or(MAX_TIME_NS));
        let default_duration_ns = self
            .header
            .track(list.track)
            .and_then(|track| track.default_duration_ns);
        Ok(Some(Packet {
            frame: Frame {
                track: list.track,
                timestamp_ns: to_ns(event.timecode).unwrap_or(MAX_TIME_NS),
                is_keyframe: true,
                discard_padding_ns: None,
                data: &self.data,
            },
            duration_ns: duration_ns.or(default_duration_ns),
            additions: &[],
            is_invisible: false,
        }))
    }

    /// Decrypts the frames of the tracks that are [encrypted](crate::Track::encryption) with the key that has this ID.
    ///
    /// Call it once for each key of the file. A second key with the same ID replaces the first one. Nothing in the file tells
    /// whether a key is the right one, but the first key frame of a video does. In a file without video, a wrong key gives noise.
    pub fn add_cipher(&mut self, key_id: &[u8], cipher: impl FrameCipher + Send + Sync + 'static) {
        self.keys.add(key_id, Cipher::new(cipher));
    }

    /// Allows to read the frames that are compressed with zlib. Only old Matroska files, or unusual ones, have some.
    ///
    /// Frames of more than 256 MiB are refused. The functions that copy files still refuse such tracks.
    pub fn set_zlib_decoder(&mut self, decoder: impl ZlibDecoder + Send + Sync + 'static) {
        let decoder = Zlib::new(decoder);
        for mapping in &mut self.tracks {
            let Storage::Zlib { codec_private, .. } = &mut mapping.storage else {
                continue;
            };
            let track = mapping
                .output
                .and_then(|track| self.header.tracks.get_mut(track.index()));
            if let (Some(data), Some(track)) = (codec_private.take(), track) {
                match decoder.decompress_private(&data) {
                    Some(content) => track.codec_private = Some(content),
                    None => mapping.storage = Storage::Unreadable(TrackEncoding::Compressed),
                }
            }
        }
        self.zlib = Some(decoder);
        self.forget_compression();
        // The headers of Vorbis are now known.
        self.clock = PacketClock::new(&self.header);
    }

    /// Makes the header tell that the frames of the tracks that use zlib are not compressed, since the reader decompresses them.
    fn forget_compression(&mut self) {
        for mapping in &self.tracks {
            let track = mapping
                .output
                .and_then(|track| self.header.tracks.get_mut(track.index()));
            if let (Storage::Zlib { .. }, Some(track)) = (&mapping.storage, track) {
                track
                    .other_elements
                    .retain(|element| element.id != id::CONTENT_ENCODINGS);
            }
        }
    }

    /// Tells whether the frames of a track are compressed or encrypted. They cannot be read then.
    ///
    /// It is `None` once the reader has the [key](Self::add_cipher) of the track, or what
    /// [decompresses it](Self::set_zlib_decoder).
    ///
    /// Frames that only lost their first bytes ("header stripping") are complete when this returns `None`: the reader puts
    /// these bytes back.
    pub fn track_encoding(&self, track: TrackNumber) -> Option<TrackEncoding> {
        let mapping = self.tracks.iter().find(|mapping| mapping.output == Some(track));
        mapping.and_then(|mapping| self.unread_encoding(mapping))
    }

    /// Returns how the frames are stored, if they cannot be read.
    fn unread_encoding(&self, mapping: &TrackMapping) -> Option<TrackEncoding> {
        let encryption = mapping.storage.encryption();
        let is_zlib = matches!(mapping.storage, Storage::Zlib { .. });
        let is_read = encryption.is_some_and(|key| self.is_raw || self.keys.has(key))
            || (is_zlib && self.zlib.is_some())
            || (encryption.is_none() && self.is_raw && self.is_complete);
        mapping.storage.prefix().err().filter(|_| !is_read)
    }

    /// Chooses whether to return the frames of the encrypted tracks as they are in the file, to copy them.
    pub(crate) fn set_raw(&mut self, is_raw: bool) {
        self.is_raw = is_raw;
    }

    /// Returns the compressed frames as they are in the file, so that a copy with the same [header](crate::copy_header) keeps them.
    ///
    /// This is only for a [complete](Self::new_complete) reader without a [decoder](Self::set_zlib_decoder), and changes nothing for
    /// another one. The [encoding](Self::track_encoding) of a compressed track is then `None`. Frames that are encrypted stay unreadable
    /// without their key.
    pub fn keep_compressed_frames(&mut self) {
        let is_encrypted = self.tracks.iter().any(|mapping| mapping.storage.encryption().is_some());
        if self.is_complete && self.zlib.is_none() && !is_encrypted {
            self.set_raw(true);
        }
    }

    /// Skips the frames of a track, or returns them again.
    ///
    /// This is a fast way to read only the text of a file: the reader does not read the data of the frames that it skips.
    /// [Seeking](Self::seek) uses the same track in both cases.
    pub fn set_track_enabled(&mut self, track: TrackNumber, is_enabled: bool) {
        self.clock.reset_track(track);
        if is_enabled {
            self.disabled.remove(&track);
        } else {
            self.disabled.insert(track);
        }
    }

    /// Goes back to a position returned by [`cursor`](Self::cursor).
    pub(crate) fn set_cursor(&mut self, cursor: Cursor) {
        self.cursor = cursor;
        self.block = None;
        self.clock.reset();
        self.is_stopped = false;
    }

    /// Goes back to the start of the file.
    pub fn rewind(&mut self) {
        self.set_cursor(Cursor::at(self.index.start));
    }

    /// Converts a time, or returns `None` if it is too large.
    fn to_ns(&self, timecode: i64) -> Option<u64> {
        u64::try_from(timecode)
            .unwrap_or(0)
            .checked_mul(self.header.timecode_scale_ns)
            .filter(|timestamp| i64::try_from(*timestamp).is_ok())
    }
}

impl AnyReader<'_> {
    /// Returns whether the content of an attachment is not cut short.
    pub(crate) fn has_whole_attachment(&self, index: usize) -> bool {
        let attachment = self.attachments.get(index);
        attachment.is_some_and(|attachment| attachment.is_before(self.source.len()))
    }

    /// Copies the files that are inside this one, if the copy has all that this one has.
    pub(crate) fn copy_attachments<W: Write>(&mut self, muxer: &mut Muxer<W>) -> Result<(), RemuxError> {
        if self.is_complete {
            copy_attachments(&mut self.source, &self.attachments, muxer)?;
        }
        Ok(())
    }

    pub(crate) fn read_attachment(&mut self, index: usize, offset: u64, buffer: &mut [u8]) -> Result<usize> {
        let Some(attachment) = self.attachments.get(index) else {
            return Ok(0);
        };
        let left = attachment.size.saturating_sub(offset);
        let len = usize::try_from(left).map_or(buffer.len(), |left| left.min(buffer.len()));
        if len > 0 {
            self.source.read_at(attachment.offset + offset, &mut buffer[..len])?;
        }
        Ok(len)
    }

    pub(crate) fn next_frame(&mut self) -> Result<Option<Packet<'_>>> {
        if self.is_stopped {
            return Ok(None);
        }
        // Unless there is a frame, or the end.
        self.is_stopped = true;
        let (block, range) = loop {
            if let Some(block) = &mut self.block {
                if let Some(range) = block.frames.as_slice().first().copied() {
                    break (block, range);
                }
                self.block = None;
            }
            if !self.advance()? {
                self.is_stopped = false;
                return Ok(None);
            }
        };
        let mapping = self.tracks.iter().find(|mapping| mapping.output == Some(block.track));
        let prefix = mapping.and_then(|mapping| mapping.storage.prefix().ok());
        let read = self
            .source
            .read_frame(range, prefix.unwrap_or_default(), &mut self.data)
            .and_then(|()| self.source.read_additions(&block.additions, &mut self.additions));
        if matches!(read, Err(ParseError::Io(_))) {
            // The frame is still the next one.
            self.is_stopped = false;
        }
        read?;
        block.frames.next();
        block.additions.clear();
        let is_stored = |mapping: &TrackMapping| {
            mapping.storage.prefix().is_ok_and(<[u8]>::is_empty) && !mapping.is_matroska_webvtt
        };
        self.data_range = mapping
            .filter(|mapping| is_stored(mapping))
            .map(|_| range.offset..range.offset + self.data.len() as u64);
        let encryption = mapping.and_then(|mapping| mapping.storage.encryption());
        if let Some(encryption) = encryption.filter(|_| !self.is_raw) {
            if let Some(track) = self.header.track(block.track) {
                let frame = EncryptedFrame {
                    track: block.track,
                    codec: &track.codec_id,
                    is_keyframe: block.is_keyframe,
                    offset: range.offset,
                };
                if let Err(error) = self.keys.decrypt(encryption, frame, &mut self.data) {
                    // Only this frame is lost.
                    self.is_stopped = false;
                    return Err(error);
                }
            }
        }
        if let (Some(Storage::Zlib { are_frames: true, .. }), Some(zlib)) =
            (mapping.map(|mapping| &mapping.storage), &self.zlib)
        {
            match zlib.decompress_frame(&self.data) {
                Some(content) => self.data = content,
                None => {
                    // Only this frame is lost.
                    self.is_stopped = false;
                    return Err(ParseError::invalid(
                        range.offset,
                        "a compressed frame is damaged or too large",
                    ));
                }
            }
        }
        let timestamp_ns = block.timestamp_ns;
        if mapping.is_some_and(|mapping| mapping.is_matroska_webvtt) {
            self.data = webvtt::to_webm(&self.data, &self.additions, timestamp_ns);
            self.additions.clear();
        }
        let duration_ns = if block.are_packets_timed {
            let codec_id = self.header.track(block.track).map(|track| &track.codec_id);
            self.clock.next_ns(block.track, codec_id, &self.data)
        } else {
            block.duration_ns.unwrap_or(0)
        };
        block.timestamp_ns = timestamp_ns.saturating_add(duration_ns);
        self.is_stopped = false;
        Ok(Some(Packet {
            frame: Frame {
                track: block.track,
                timestamp_ns,
                is_keyframe: block.is_keyframe,
                discard_padding_ns: block.discard_padding_ns,
                data: &self.data,
            },
            duration_ns: block.duration_ns,
            additions: &self.additions,
            is_invisible: block.is_invisible,
        }))
    }

    pub(crate) fn event_list(&mut self) -> Result<Option<EventList>> {
        match self.find_event_list()? {
            Some((list, track)) => list.read(&mut self.source, track),
            None => Ok(None),
        }
    }

    fn find_event_list(&mut self) -> Result<Option<(FoundList, TrackNumber)>> {
        let Segment {
            start,
            stop,
            cues_position,
            ..
        } = self.segment;
        let Some(list) = event_list::find(&mut self.source, cues_position, stop, start)? else {
            return Ok(None);
        };
        let mut tracks = self.tracks.iter();
        // The muxer does not compress.
        let is_stored =
            |storage: &Storage| storage.encryption().is_some() || storage.prefix().is_ok_and(<[u8]>::is_empty);
        let mapping = tracks.find(|mapping| mapping.input_number == list.track && is_stored(&mapping.storage));
        let track = mapping.and_then(|mapping| mapping.output);
        Ok(track
            .filter(|track| self.header.listed_track() == Some(*track))
            .map(|track| (list, track)))
    }

    /// Returns whether a track is compressed with zlib, even if the reader can decompress it.
    pub(crate) fn is_decompressed(&self, track: TrackNumber) -> bool {
        let mapping = self.tracks.iter().find(|mapping| mapping.output == Some(track));
        mapping.is_some_and(|mapping| matches!(mapping.storage, Storage::Zlib { .. })) && self.zlib.is_some()
    }

    /// Moves over the next element, and opens it if it is a block. Returns `false` at the end.
    fn advance(&mut self) -> Result<bool> {
        let mut cursor = self.cursor;
        let result = cursor.step(&mut self.source, self.segment.stop).and_then(|step| {
            if let Step::Block(block) = step {
                self.block = self.open_block(block, cursor.position)?;
                if let Some(block) = self.block.as_ref().filter(|block| !block.are_packets_timed) {
                    self.clock.reset_track(block.track);
                }
                return Ok(true);
            }
            Ok(!matches!(step, Step::End))
        });
        match (&result, cursor.cluster_stop()) {
            (Ok(_), _) => self.cursor = cursor,
            (Err(ParseError::Invalid { .. }), Some(stop)) => {
                self.cursor = Cursor::at(stop);
                self.clock.reset();
                self.is_stopped = false;
            }
            // The block is valid, and the next ones can be of other tracks.
            (Err(ParseError::Encoded { .. }), _) => {
                self.cursor = cursor;
                self.is_stopped = false;
            }
            // Stays at the element, to read it again.
            (Err(ParseError::Io(_)), _) => self.is_stopped = false,
            (Err(_), _) => {}
        }
        result
    }

    pub(crate) fn seek(&mut self, time_ns: u64) -> Result<Option<u64>> {
        self.load_cues()?;
        let timecode = i64::try_from(time_ns / self.header.timecode_scale_ns).unwrap_or(i64::MAX);
        let keyframe = match self.last_keyframe(timecode)? {
            Some(keyframe) => Some(keyframe),
            None => self.first_keyframe()?,
        };
        self.cursor = keyframe.map_or_else(|| Cursor::at(self.index.start), |(cursor, _)| cursor);
        self.block = None;
        self.clock.reset();
        self.is_stopped = false;
        Ok(keyframe.map(|(_, timecode)| self.to_ns(timecode).unwrap_or(u64::MAX)))
    }

    pub(crate) fn refresh(&mut self) -> Result<()> {
        self.source.refresh()?;
        // The header may be read while it is changed. Its tracks never change.
        let detail = if self.is_complete {
            Detail::Complete
        } else {
            Detail::All
        };
        if let Some(input) = valid(read_whole_header(&mut self.source, detail))? {
            let segment = Segment::new(&input);
            self.header.set_chapter_lists(input.chapters);
            self.attachments = input.attachments;
            self.header.tags = resolve_tags(input.tags, &self.header);
            if segment.cues_position != self.segment.cues_position {
                self.index.cues = None;
            }
            self.segment = segment;
        }
        self.is_stopped = false;
        Ok(())
    }

    /// Returns the next block without reading its frames, or `None` at the end. Errors are those of `next_frame`.
    pub(crate) fn next_block(&mut self) -> Result<Option<BlockInfo>> {
        self.block = None;
        while !self.is_stopped {
            // Unless there is a block, the end, or an error that `advance` can go over.
            self.is_stopped = true;
            let has_more = self.advance()?;
            self.is_stopped = false;
            if let Some(block) = self.block.take() {
                return Ok(Some(BlockInfo {
                    track: block.track,
                    timestamp_ns: block.timestamp_ns,
                    duration_ns: block.duration_ns,
                    is_keyframe: block.is_keyframe,
                    is_invisible: block.is_invisible,
                    discard_padding_ns: block.discard_padding_ns,
                    additions: block.additions,
                    frames: block.frames.collect(),
                }));
            }
            if !has_more {
                break;
            }
        }
        Ok(None)
    }

    /// Returns the time of each frame of a block.
    pub(crate) fn frame_times(&mut self, block: &BlockInfo) -> Result<Vec<u64>> {
        let track = self.header.track(block.track);
        let codec_id = track
            .filter(|track| track.has_plain_frames())
            .map(|track| track.codec_id.clone())
            .filter(|_| block.duration_ns.is_none() && block.frames.len() > 1);
        let mut time_ns = block.timestamp_ns;
        // The other codecs of Matroska files need more than Opus and Vorbis.
        let start_len = if cfg!(feature = "matroska") && self.header.is_matroska {
            usize::MAX
        } else {
            opus::START_LEN
        };
        let mut times = Vec::with_capacity(block.frames.len());
        for frame in &block.frames {
            times.push(time_ns);
            let step_ns = if codec_id.is_some() {
                self.read_start(block.track, *frame, start_len)?;
                self.clock.next_ns(block.track, codec_id.as_ref(), &self.data)
            } else {
                block.duration_ns.unwrap_or(0)
            };
            time_ns = time_ns.saturating_add(step_ns);
        }
        Ok(times)
    }

    /// Reads the first bytes of a frame, at most `len`.
    pub(crate) fn read_start(&mut self, track: TrackNumber, frame: FrameRange, len: usize) -> Result<&[u8]> {
        let mapping = self.tracks.iter().find(|mapping| mapping.output == Some(track));
        let prefix = mapping.and_then(|mapping| mapping.storage.prefix().ok());
        let start = FrameRange {
            len: frame.len.min(len),
            ..frame
        };
        self.source
            .read_frame(start, prefix.unwrap_or_default(), &mut self.data)?;
        Ok(&self.data)
    }

    /// Reads a frame of a block, and its additional data in `additions`, which is replaced.
    pub(crate) fn read_packet(
        &mut self,
        block: &BlockInfo,
        frame: FrameRange,
        additions: &mut Vec<BlockAddition>,
    ) -> Result<&[u8]> {
        self.read_start(block.track, frame, usize::MAX)?;
        let is_first = block.frames.first().is_some_and(|first| first.offset == frame.offset);
        self.source
            .read_additions(if is_first { &block.additions } else { &[] }, additions)?;
        let mapping = self.tracks.iter().find(|mapping| mapping.output == Some(block.track));
        if mapping.is_some_and(|mapping| mapping.is_matroska_webvtt) {
            self.data = webvtt::to_webm(&self.data, additions, block.timestamp_ns);
            additions.clear();
        }
        Ok(&self.data)
    }

    /// Reads the additional data of a block in `additions`, which is replaced.
    pub(crate) fn read_additions(
        &mut self,
        ranges: &[AdditionRange],
        additions: &mut Vec<BlockAddition>,
    ) -> Result<()> {
        self.source.read_additions(ranges, additions)
    }

    /// Returns where the next frame is looked for.
    pub(crate) fn cursor(&self) -> Cursor {
        self.cursor
    }

    /// Returns `None` if the track is not in the header, or is disabled.
    fn open_block(&self, block: Block, offset: u64) -> Result<Option<OpenBlock>> {
        let Some(mapping) = self.tracks.iter().find(|track| track.input_number == block.track) else {
            return Ok(None);
        };
        let Some(track) = mapping.output.filter(|track| !self.disabled.contains(track)) else {
            return Ok(None);
        };
        if let Some(encoding) = self.unread_encoding(mapping) {
            return Err(ParseError::Encoded { track, encoding });
        }
        let too_large = || ParseError::invalid(offset, "a timestamp is too large");
        let timestamp_ns = self.to_ns(block.timecode).ok_or_else(too_large)?;
        let block_duration_ns = match block.duration {
            Some(duration) => {
                let count = block.frames.len().max(1) as u64;
                let duration = i64::try_from(duration).ok().and_then(|duration| self.to_ns(duration));
                Some(duration.ok_or_else(too_large)? / count)
            }
            None => None,
        };
        let settings = self.header.track(track);
        let default_duration_ns = settings.and_then(|track| track.default_duration_ns);
        let duration_ns = block_duration_ns.or(default_duration_ns);
        // A block with several packets often has no duration, but each packet tells its own, if it is not encrypted.
        let is_clear = |track: &Track| track.has_plain_frames() || !self.is_raw;
        let are_packets_timed = duration_ns.is_none() && block.frames.len() > 1 && settings.is_some_and(is_clear);
        Ok(Some(OpenBlock {
            track,
            timestamp_ns,
            duration_ns,
            are_packets_timed,
            is_keyframe: block.is_keyframe,
            is_invisible: block.is_invisible && self.is_matroska,
            discard_padding_ns: block.discard_padding_ns,
            additions: block.additions,
            frames: block.frames.into_iter(),
        }))
    }

    fn load_cues(&mut self) -> Result<()> {
        if self.index.cues.is_none() {
            let main_track = self.main_track();
            let cues = match self.segment.cues_position {
                Some(position) => valid(read_cues(&mut self.source, position, self.segment.start, main_track))?,
                None => None,
            };
            let cues = cues.unwrap_or_default();
            self.index.are_cues_detailed = cues.are_detailed;
            let start = self.index.start;
            let mut cues = cues.points;
            cues.retain(|cue| cue.cluster_position >= start);
            let to_block = |cue: &Cue| Some(((cue.cluster_position, cue.timecode), cue.block_position?));
            self.index.blocks = cues.iter().filter_map(to_block).collect();
            cues.sort_unstable_by_key(|cue| (cue.cluster_position, cue.timecode));
            cues.dedup_by_key(|cue| cue.cluster_position);
            self.index.cues = Some(cues);
            self.index.wrong_cues = 0;
        }
        Ok(())
    }

    /// Number in the file of the track whose keyframes are sought.
    fn main_track(&self) -> Option<u64> {
        let main = self.header.effective_cues_track();
        let is_main = |track: &&TrackMapping| track.output == Some(main);
        self.tracks.iter().find(is_main).map(|track| track.input_number)
    }

    /// Finds the last keyframe at or before `timecode`.
    ///
    /// This goes back by steps that double, and reads forward in each of them, since reading backward is slow.
    fn last_keyframe(&mut self, timecode: i64) -> Result<Option<(Cursor, i64)>> {
        let Some((first, _)) = self.next_cluster(Cursor::at(self.index.start), None)? else {
            return Ok(None);
        };
        // The clusters from there on were searched.
        let mut limit = u64::MAX;
        let mut cue_count = self.index.cues.as_ref().map_or(0, Vec::len);
        let mut skipped = 0;
        loop {
            let start = self
                .nearest_cluster(timecode, limit, skipped, &mut cue_count)?
                .unwrap_or(first);
            let mut positions = vec![start];
            let mut last = start;
            while let Some((position, cluster)) = self.cluster_after(last)? {
                if position >= limit {
                    break;
                }
                positions.push(position);
                last = position;
                // This one can still have a keyframe that is older than itself: FFmpeg starts clusters with sound that is a
                // little later than the keyframe.
                if cluster.timecode > timecode {
                    break;
                }
            }
            let mut step = 1;
            while !positions.is_empty() {
                let mut keyframe = None;
                for position in positions.split_off(positions.len().saturating_sub(step)) {
                    keyframe = self.keyframe_in(position, Some(timecode))?.or(keyframe);
                }
                if keyframe.is_some() {
                    return Ok(keyframe);
                }
                step *= 2;
            }
            if start <= first {
                return Ok(None);
            }
            limit = start;
            skipped = 2 * skipped + 1;
        }
    }

    fn first_keyframe(&mut self) -> Result<Option<(Cursor, i64)>> {
        let mut cluster = self.next_cluster(Cursor::at(self.index.start), None)?;
        while let Some((position, _)) = cluster {
            if let Some(keyframe) = self.keyframe_in(position, None)? {
                return Ok(Some(keyframe));
            }
            cluster = self.cluster_after(position)?;
        }
        Ok(None)
    }

    /// Finds the last cluster that is known, or that has a cue, among those that start before `limit` and at or before
    /// `timecode`. The last `skipped` ones are ignored.
    ///
    /// Later calls must have a lower limit, and only use the first `cue_count` cues, which this updates.
    fn nearest_cluster(
        &mut self,
        timecode: i64,
        limit: u64,
        skipped: usize,
        cue_count: &mut usize,
    ) -> Result<Option<u64>> {
        let known = self.index.clusters.range(..limit).rev();
        let mut known = known.filter(|(_, cluster)| cluster.timecode <= timecode);
        let known = known.nth(skipped).map(|(position, _)| *position);

        *cue_count = cue_count.saturating_sub(skipped);
        while let Some(last) = cue_count.checked_sub(1) {
            let Some(cue) = self.index.cues.as_ref().and_then(|cues| cues.get(last)).copied() else {
                break;
            };
            if known.is_some_and(|known| known >= cue.cluster_position) {
                break;
            }
            if cue.cluster_position < limit && cue.timecode <= timecode {
                match self.cluster_at(cue.cluster_position)? {
                    Some(cluster) if cluster.timecode <= timecode => return Ok(Some(cue.cluster_position)),
                    Some(_) => {}
                    None if self.index.wrong_cues < MAX_WRONG_CUES => {
                        self.index.wrong_cues += 1;
                        if let Some(cues) = &mut self.index.cues {
                            cues.remove(last);
                        }
                    }
                    None => {
                        self.index.cues = Some(Vec::new());
                        self.index.blocks.clear();
                        // Some may be after damage, where only the cues lead. The next search must give the same result.
                        self.index.clusters.clear();
                        let first = self.next_cluster(Cursor::at(self.index.start), None)?;
                        return Ok(first.map(|(position, _)| position));
                    }
                }
            }
            *cue_count = last;
        }
        Ok(known)
    }

    /// Finds the cluster that follows a known one.
    fn cluster_after(&mut self, position: u64) -> Result<Option<(u64, KnownCluster)>> {
        let next = self.index.clusters.get(&position).and_then(|cluster| cluster.next);
        let next_cluster = self.next_cluster(Cursor::at(next.unwrap_or(position)), Some(position))?;
        if let (Some((next, _)), Some(cluster)) = (next_cluster, self.index.clusters.get_mut(&position)) {
            cluster.next = Some(next);
        }
        Ok(next_cluster)
    }

    /// Returns the cluster at a position, or `None` if there is none.
    ///
    /// The ones after it are not kept: they may be after damage, where a search that does not start here would not go.
    fn cluster_at(&mut self, position: u64) -> Result<Option<KnownCluster>> {
        if let Some(cluster) = self.index.clusters.get(&position) {
            return Ok(Some(*cluster));
        }
        let mut cursor = Cursor::at(position);
        loop {
            let step = valid(cursor.step(&mut self.source, self.segment.stop))?;
            let cluster = cursor.cluster.filter(|cluster| cluster.start == position);
            let (Some(Step::Cluster | Step::Other(_)), Some(cluster)) = (step, cluster) else {
                return Ok(None);
            };
            if cluster.timecode.is_some() {
                return Ok(self.index.add(cluster));
            }
        }
    }

    /// Finds the next cluster that has a timecode, except the one at `skipped`. The end of the search is the end of the
    /// file, or where it is damaged.
    fn next_cluster(&mut self, mut cursor: Cursor, skipped: Option<u64>) -> Result<Option<(u64, KnownCluster)>> {
        loop {
            if let Some(cluster) = self.index.clusters.get(&cursor.position).copied() {
                if cursor.cluster.is_none() && Some(cursor.position) != skipped {
                    return Ok(Some((cursor.position, cluster)));
                }
            }
            match valid(cursor.step(&mut self.source, self.segment.stop))? {
                Some(Step::End) | None => return Ok(None),
                Some(_) => {}
            }
            let Some(cluster) = cursor.cluster.filter(|cluster| Some(cluster.start) != skipped) else {
                continue;
            };
            if let Some(known) = self.index.add(cluster) {
                return Ok(Some((cluster.start, known)));
            }
        }
    }

    /// Finds the last keyframe of a cluster at or before `timecode`, or its first one when there is no timecode.
    ///
    /// Returns its timecode, and the cursor to read it.
    fn keyframe_in(&mut self, position: u64, timecode: Option<i64>) -> Result<Option<(Cursor, i64)>> {
        let Some(track) = self.main_track() else {
            return Ok(None);
        };
        let is_reordered = self
            .header
            .track(self.header.effective_cues_track())
            .is_some_and(can_reorder);
        let mut keyframe = None;
        let from_cue = match timecode {
            Some(timecode) => self.keyframe_from_cue(position, timecode)?,
            None => None,
        };
        let mut next = from_cue.unwrap_or_else(|| Cursor::at(position));
        loop {
            let cursor = next;
            match valid(next.step(&mut self.source, self.segment.stop))? {
                Some(Step::Cluster) if next.cluster.is_some_and(|cluster| cluster.start != position) => break,
                Some(Step::Block(block)) if block.track == track => {
                    let is_later = timecode.is_some_and(|timecode| block.timecode > timecode);
                    // The frames are in order. With pictures that come after later ones, only the keyframes are.
                    if is_later && (block.is_keyframe || !is_reordered) {
                        break;
                    }
                    if block.is_keyframe {
                        keyframe = Some((cursor, block.timecode));
                        if timecode.is_none() {
                            break;
                        }
                    }
                }
                Some(Step::End) | None => break,
                Some(_) => {}
            }
        }
        Ok(keyframe)
    }

    /// Returns the cursor to read the last keyframe of a cluster at or before `timecode` that has a cue, if the cue is right.
    fn keyframe_from_cue(&mut self, position: u64, timecode: i64) -> Result<Option<Cursor>> {
        let mut blocks = self.index.blocks.range((position, i64::MIN)..=(position, timecode));
        let Some((&(_, timecode), &block_position)) = blocks.next_back() else {
            return Ok(None);
        };
        let mut cursor = Cursor::at(position);
        let mut payload = None;
        while cursor.cluster.map_or(true, |cluster| cluster.timecode.is_none()) {
            match valid(cursor.step(&mut self.source, self.segment.stop))? {
                Some(Step::Cluster) if payload.is_none() => payload = Some(cursor.position),
                Some(Step::Other(_)) if payload.is_some() => {}
                _ => return Ok(None),
            }
        }
        cursor.position = payload.unwrap_or(position).saturating_add(block_position);
        let mut next = cursor;
        let is_right = match valid(next.step(&mut self.source, self.segment.stop))? {
            Some(Step::Block(block)) => {
                Some(block.track) == self.main_track() && block.is_keyframe && block.timecode == timecode
            }
            _ => false,
        };
        Ok(is_right.then_some(cursor))
    }

    /// Tells what a copy needs to have the same index.
    pub(crate) fn index_style(&mut self) -> Result<IndexStyle> {
        self.load_cues()?;
        Ok(IndexStyle {
            has_detailed_cues: self.index.are_cues_detailed,
            has_previous_sizes: self.has_previous_size()?,
        })
    }

    /// Returns whether the second cluster tells the size of the first one.
    fn has_previous_size(&mut self) -> Result<bool> {
        let Some((first, _)) = self.next_cluster(Cursor::at(self.index.start), None)? else {
            return Ok(false);
        };
        let Some((second, _)) = self.cluster_after(first)? else {
            return Ok(false);
        };
        let mut cursor = Cursor::at(second);
        loop {
            match valid(cursor.step(&mut self.source, self.segment.stop))? {
                Some(Step::Other(element)) if element.id == id::PREV_SIZE => return Ok(true),
                Some(Step::Cluster) if cursor.cluster.is_some_and(|cluster| cluster.start == second) => {}
                Some(Step::Other(_)) if cursor.cluster.is_some() => {}
                _ => return Ok(false),
            }
        }
    }
}

/// What the index of a file has besides the positions of the clusters.
#[derive(Debug, Clone, Copy)]
pub(crate) struct IndexStyle {
    pub(crate) has_detailed_cues: bool,
    pub(crate) has_previous_sizes: bool,
}

/// Reads the header, and the tags, chapters and attachments that it places after the first cluster.
fn read_whole_header(source: &mut AnySource<'_>, detail: Detail) -> Result<InputHeader> {
    let mut input = read_header(source, detail)?;
    for position in mem::take(&mut input.later_positions) {
        input.read_later(source, position)?;
    }
    Ok(input)
}

/// Returns the positions of the tags and chapters after the first cluster, by going through the whole file.
pub(crate) fn find_later_metadata(source: &mut AnySource<'_>, input: &InputHeader) -> Result<Vec<u64>> {
    let mut positions = Vec::new();
    let mut cursor = Cursor::at(input.clusters_position());
    loop {
        let start = cursor.position;
        match valid(cursor.step(source, input.segment_stop()))? {
            Some(Step::Other(element)) if matches!(element.id, id::TAGS | id::CHAPTERS | id::ATTACHMENTS) => {
                positions.push(start)
            }
            Some(Step::End) | None => return Ok(positions),
            Some(_) => {}
        }
        if let Some(stop) = cursor.cluster_stop() {
            cursor = Cursor::at(stop);
        }
    }
}

impl Cursor {
    pub(crate) fn at(position: u64) -> Self {
        Self {
            position,
            cluster: None,
        }
    }

    /// Goes to `position`, after the timecode of the cluster that starts at `start`. The size of this cluster is ignored.
    pub(crate) fn in_cluster(start: u64, position: u64, timecode: u64) -> Self {
        Self {
            position,
            cluster: Some(OpenCluster {
                start,
                timecode: Some(timecode),
                stop: None,
            }),
        }
    }

    /// Moves over the next element, which must be complete. A cluster only has to have a complete header.
    ///
    /// After an error, the cursor cannot be used.
    pub(crate) fn step(&mut self, source: &mut AnySource<'_>, segment_stop: Option<u64>) -> Result<Step> {
        if self.cluster_stop().is_some_and(|stop| self.position >= stop) {
            self.cluster = None;
        }
        let start = self.position;
        let stop = self.cluster_stop().or(segment_stop);
        if start >= stop.unwrap_or(u64::MAX).min(source.len()) {
            return Ok(Step::End);
        }
        let header = source
            .read_id(start, stop)
            .and_then(|(id, offset)| Ok((id, source.read_size(offset, stop)?)));
        let (id, size) = match header {
            Ok(header) => header,
            Err(ParseError::Truncated { .. }) => return Ok(Step::End),
            Err(error) => return Err(error),
        };

        // These elements are never in a cluster, hence they end one whose size is unknown.
        let is_top_level = matches!(
            id,
            id::CLUSTER | id::CUES | id::SEEK_HEAD | id::INFO | id::TRACKS | id::TAGS | id::CHAPTERS | id::ATTACHMENTS
        );
        if is_top_level && self.cluster_stop().is_none() {
            self.cluster = None;
        }
        let end = size.payload + size.value;
        if id == id::CLUSTER && self.cluster.is_none() {
            let cluster_stop = (!size.is_unknown).then_some(end);
            if segment_stop.is_some_and(|stop| cluster_stop > Some(stop)) {
                return Err(ParseError::invalid(start, "a cluster overlaps the end of the segment"));
            }
            self.cluster = Some(OpenCluster {
                start,
                timecode: None,
                stop: cluster_stop,
            });
            self.position = size.payload;
            return Ok(Step::Cluster);
        }

        if size.is_unknown {
            return Err(ParseError::invalid(start, "an element has an unknown size"));
        }
        if stop.is_some_and(|stop| end > stop) {
            return Err(ParseError::invalid(start, "an element overlaps the end of its parent"));
        }
        if end > source.len() {
            return Ok(Step::End);
        }
        self.position = end;
        let element = Element {
            id,
            start: size.payload,
            end,
        };
        let Some(cluster) = self.cluster.as_mut().filter(|_| size.value > 0) else {
            return Ok(Step::Other(element));
        };
        let timecode = cluster
            .timecode
            .ok_or_else(|| ParseError::invalid(start, "a cluster has no timecode"));
        match id {
            id::TIMECODE => {
                cluster.timecode = Some(source.uint(element)?);
                Ok(Step::Other(element))
            }
            id::SIMPLE_BLOCK => read_block(source, element, timecode?).map(Step::Block),
            id::BLOCK_GROUP => read_block_group(source, element, timecode?).map(Step::Block),
            _ => Ok(Step::Other(element)),
        }
    }

    pub(crate) fn position(&self) -> u64 {
        self.position
    }

    fn cluster_stop(&self) -> Option<u64> {
        self.cluster.and_then(|cluster| cluster.stop)
    }
}
