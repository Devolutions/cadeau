//! Rewrites recordings as seekable files.

use std::fs::File;
use std::io::{self, BufWriter, Read, Seek, Write};
use std::path::Path;
use std::{error, fmt, mem, vec};

use crate::attachment::{copy_attachments, Attachment};
use crate::ebml::{uint_len, SMALLEST_VOID};
use crate::encoding::{Storage, TrackEncoding};
use crate::encryption::{Cipher, EncryptedFrame, Encryption, FrameCipher, Keys};
use crate::header::{BlockAddition, SegmentHeader, Track, TrackNumber, MAX_CUES_ROOM};
use crate::metadata::resolve_tags;
use crate::mux::{ratio, Frame, MuxError, Muxer, MAX_BLOCK_TIMECODE, MAX_CLUSTER_DURATION_NS};
use crate::parse::{
    read_cues, read_header, valid, AdditionRange, AnySource, Block, Cluster, ClusterScanner, Detail, FrameRange, Input,
    InputHeader, InputTrack, ParseError, Source,
};
use crate::reader::{find_later_metadata, Packet, PacketClock};

/// How many key frames in a row must look wrong before the key is.
const MAX_WRONG_KEYFRAMES: usize = 10;

/// Error returned when a recording cannot be rewritten.
#[derive(Debug)]
#[non_exhaustive]
pub enum RemuxError {
    /// The input or the output file could not be opened.
    Open(io::Error),
    /// The recording cannot be read.
    Parse(ParseError),
    /// The output cannot be written.
    Mux(MuxError),
    /// There is no frame between the times.
    NothingToCopy,
    /// A WebM file cannot have one of the video or audio tracks.
    Unsupported {
        /// The tracks that would have to be left out, with those of text.
        left_out: Vec<LeftOutTrack>,
    },
    /// A recording cannot follow the previous ones in the same file.
    Mismatch(Mismatch),
    /// The header of the other recording cannot be used for this one.
    WrongHeader(Mismatch),
}

/// Track that a copy does not have.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct LeftOutTrack {
    /// Its number in the input. Other programs show this one, but [`TrackNumber`](crate::TrackNumber) can be different.
    pub number: u64,
    /// What it contains.
    pub kind: TrackKind,
    /// Its codec, such as `S_HDMV/PGS`. It is empty if the file does not tell it.
    pub codec_id: Vec<u8>,
}

/// What a track of a Matroska file contains.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum TrackKind {
    /// Pictures.
    Video,
    /// Sound.
    Audio,
    /// Subtitles, which can also be pictures.
    Text,
    /// Something else, such as the buttons of a menu.
    Other,
}

/// What prevents recordings from being joined.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Mismatch {
    /// The video tracks are too different.
    Video(&'static str),
    /// The audio tracks are too different.
    Audio(&'static str),
    /// They are not encrypted with the same key.
    Encryption(&'static str),
}

impl fmt::Display for Mismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (Self::Video(reason) | Self::Audio(reason) | Self::Encryption(reason)) = self;
        f.write_str(reason)
    }
}

impl fmt::Display for RemuxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Open(_) => write!(f, "failed to open a file"),
            Self::Parse(_) => write!(f, "failed to read the recording"),
            Self::Mux(_) => write!(f, "failed to write the recording"),
            Self::NothingToCopy => write!(f, "there is no frame to copy"),
            Self::Unsupported { .. } => write!(f, "a WebM file cannot have one of the tracks"),
            Self::Mismatch(mismatch) => write!(f, "the recordings cannot be joined: {mismatch}"),
            Self::WrongHeader(mismatch) => write!(f, "the other recording has another header: {mismatch}"),
        }
    }
}

impl error::Error for RemuxError {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        match self {
            Self::Open(error) => Some(error),
            Self::Parse(error) => Some(error),
            Self::Mux(error) => Some(error),
            Self::NothingToCopy | Self::Unsupported { .. } | Self::Mismatch(_) | Self::WrongHeader(_) => None,
        }
    }
}

impl From<ParseError> for RemuxError {
    fn from(error: ParseError) -> Self {
        Self::Parse(error)
    }
}

impl From<MuxError> for RemuxError {
    fn from(error: MuxError) -> Self {
        Self::Mux(error)
    }
}

/// Options to rewrite a recording. By default, the result is the same as with libxmf.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct RemuxOptions {
    /// Puts the cues before the clusters, so that players can seek as soon as they have the start of the file.
    ///
    /// The input is then read twice, but without its frames the first time.
    pub cues_first: bool,
    /// Copies all the video, audio and WebVTT tracks, the chapters and tags, and settings that are lost otherwise. The
    /// [signatures](crate::Track::signatures) are left out.
    ///
    /// Each track then keeps its own frames. Chapters and tags go before the clusters. The settings are the ID, language, default duration, flags and delays of the
    /// tracks, the size, unit and cropping of the display, the stereo mode, the exact sampling frequency, and the title and
    /// the date of the file. The data that goes with the frames, such as their transparency, is also copied. The blocks are in
    /// the order of their timestamps. The cues only have keyframes, of the first video track when there is one, and have the
    /// same details as those of the recording.
    pub keep_all: bool,
    /// Also copies what only Matroska files have, as [`Reader::new_complete`](crate::Reader::new_complete) tells. This implies
    /// [`keep_all`](Self::keep_all).
    ///
    /// The copy of a Matroska file is then one too, and frames that are compressed are copied as they are. This changes nothing for a
    /// WebM file.
    pub keep_matroska: bool,
}

/// Existing WebM file, whose end may be missing or damaged.
///
/// Recordings made in a browser, or interrupted, have no duration, no cues and clusters of unknown size, which prevents
/// players from seeking. [`remux`](Self::remux) writes a copy that has them, without encoding the frames again.
#[derive(Debug)]
pub struct Recording<R: ?Sized> {
    /// Header of the copy.
    header: SegmentHeader,
    /// Nanoseconds per timecode unit of the input. The copy may use another scale.
    timecode_scale_ns: u64,
    /// In timecode units of the input.
    duration: Option<f64>,
    input_tracks: Vec<TrackMapping>,
    clusters: ClusterScanner,
    /// Only for a complete copy.
    attachments: Vec<Attachment>,
    options: RemuxOptions,
    keys: Keys,
    /// How to encrypt the copy, with the first IV.
    new_key: Option<(Encryption, Cipher, u64)>,
    // The last one, for `AnyRecording`.
    source: Source<R>,
}

/// Recording of any type. See [`AnySource`].
type AnyRecording<'input> = Recording<dyn Input + 'input>;

/// Where the frames of an input track go.
#[derive(Debug)]
pub(crate) struct TrackMapping {
    pub(crate) is_matroska_webvtt: bool,
    pub(crate) kind: TrackKind,
    /// As it is in the file.
    pub(crate) codec_id: Vec<u8>,
    pub(crate) input_number: u64,
    pub(crate) output: Option<TrackNumber>,
    pub(crate) storage: Storage,
}

impl<R: Read + Seek> Recording<R> {
    /// Reads the headers of a recording and checks its clusters.
    ///
    /// The file may stop anywhere after its headers. An incomplete block is dropped, and so is an incomplete cluster
    /// when its size is known.
    ///
    /// # Errors
    ///
    /// Fails when the input fails, or when it is not a valid WebM file up to the point where it is cut short. Also fails
    /// with [`ParseError::Encoded`] when the frames of a track to copy are compressed, or encrypted in another way than
    /// [WebM allows](crate::Track::encryption).
    pub fn parse(reader: R) -> Result<Self, ParseError> {
        Self::parse_with(reader, RemuxOptions::default())
    }

    /// Does the same as [`parse`](Self::parse), with options.
    ///
    /// # Errors
    ///
    /// Fails in the same cases as [`parse`](Self::parse).
    pub fn parse_with(reader: R, mut options: RemuxOptions) -> Result<Self, ParseError> {
        options.keep_all |= options.keep_matroska;
        let mut source = Source::new(reader)?;
        let detail = match options {
            RemuxOptions {
                keep_matroska: true, ..
            } => Detail::Complete,
            RemuxOptions { keep_all: true, .. } => Detail::All,
            _ => Detail::Libxmf,
        };
        let mut input = read_header(&mut source, detail)?;
        if !input.is_complete {
            input.leave_out_matroska_texts();
        }
        // There is nothing more in a WebM file.
        options.keep_matroska = input.is_complete;
        input.leave_out_signatures();
        let duration = input.duration();
        let mut recording = Self {
            header: SegmentHeader::new("Devolutions Cadeau"),
            timecode_scale_ns: input.info.timecode_scale_ns,
            duration,
            input_tracks: Vec::new(),
            clusters: input.clusters.clone(),
            attachments: Vec::new(),
            options,
            keys: Keys::default(),
            new_key: None,
            source,
        };
        recording.as_dyn().use_input(input)?;
        Ok(recording)
    }

    /// Forgets the type of the input.
    fn as_dyn(&mut self) -> &mut AnyRecording<'_> {
        self
    }

    /// Writes a seekable copy of the recording to `output`, which is returned.
    ///
    /// Only video and audio tracks are copied, unless [`RemuxOptions::keep_all`] is set. When there are several of the same type, all their frames go to the last
    /// one, unless [`RemuxOptions::keep_all`] is set. A frame that has nothing to store is left out, such as an AV1 packet
    /// with only a delimiter.
    ///
    /// # Errors
    ///
    /// Fails when a cluster starts with an invalid block, when the timestamps of a track go backward, when there are no frames, or
    /// when the input or the output fails. Nothing is written when a key is absent or [wrong](ParseError::WrongKey).
    /// Also fails when there is additional data to encrypt, such as the transparency of a video.
    pub fn remux<W: Write + Seek>(mut self, output: W) -> Result<W, RemuxError> {
        let muxer = self.as_dyn().start_copy(output)?;
        self.into_frames().as_dyn().copy_to(muxer)
    }

    /// Reads the frames, for instance to decode them.
    ///
    /// They are those that [`remux`](Self::remux) copies: the ones of the last video track and of the last audio track, or
    /// of all of them, with the text, with [`RemuxOptions::keep_all`].
    pub fn into_frames(self) -> Frames<R> {
        Frames {
            clock: self.options.keep_matroska.then(|| PacketClock::new(&self.header)),
            blocks: Blocks::new(self.clusters.clone()),
            block: None,
            data: Vec::new(),
            additions: Vec::new(),
            is_finished: false,
            recording: self,
        }
    }
}

impl<R: ?Sized> Recording<R> {
    /// Decrypts the frames of the tracks that are [encrypted](crate::Track::encryption) with the key that has this ID.
    ///
    /// **Anyone can read the copy** of these tracks, unless [`encrypt`](Self::encrypt) is used too. Without the key, frames are
    /// copied as they are, and the copy needs the same key as the file. Only a video tells whether a key is right: without one, a
    /// wrong key gives noise.
    pub fn add_cipher(&mut self, key_id: &[u8], cipher: impl FrameCipher + Send + Sync + 'static) {
        self.keys.add(key_id, Cipher::new(cipher));
        self.update_encryption();
    }

    /// Encrypts all the tracks of the copy. See [`Muxer::set_cipher`] for `first_iv`.
    ///
    /// Tracks that are already encrypted must be decrypted at the same time, with [`add_cipher`](Self::add_cipher).
    pub fn encrypt(&mut self, encryption: Encryption, cipher: impl FrameCipher + Send + Sync + 'static, first_iv: u64) {
        self.new_key = Some((encryption, Cipher::new(cipher), first_iv));
        self.update_encryption();
    }

    /// Makes the header tell how the frames of the copy are encrypted. Some of its tracks can be without frames.
    fn update_encryption(&mut self) {
        for track in &mut self.header.tracks {
            if let Some((encryption, _, _)) = &self.new_key {
                track.encryption = Some(encryption.clone());
            } else if track.encryption.as_ref().is_some_and(|key| self.keys.has(key)) {
                track.encryption = None;
            }
        }
    }

    /// Returns the header that [`remux`](Self::remux) writes.
    pub fn header(&self) -> &SegmentHeader {
        &self.header
    }

    /// Allows changes to the header that [`remux`](Self::remux) writes, such as its application name or its tags.
    ///
    /// Tracks must keep their positions, because the frames refer to them. With another timecode scale, timestamps are
    /// converted, thus rounded down when the new scale is coarser. [`encrypt`](Self::encrypt) changes the encryption, not this.
    pub fn header_mut(&mut self) -> &mut SegmentHeader {
        &mut self.header
    }
}

impl AnyRecording<'_> {
    /// Checks the clusters, and makes the header of the copy.
    fn use_input(&mut self, mut input: InputHeader) -> Result<(), ParseError> {
        let has_previous_sizes = check_clusters(&mut self.source, input.clusters.clone())?;
        if self.options.keep_all {
            for position in find_later_metadata(&mut self.source, &input)? {
                input.read_later(&mut self.source, position)?;
            }
        }

        let header = &mut self.header;
        header.timecode_scale_ns = input.info.timecode_scale_ns;
        header.title = input.info.title;
        header.date_utc_ns = input.info.date_utc_ns;
        header.set_chapter_lists(input.chapters);
        header.ids = input.info.ids;
        header.other_elements = input.info.other_elements;
        header.is_matroska = input.is_complete;
        header.has_only_keyframe_cues = self.options.keep_all;
        header.has_sorted_blocks = self.options.keep_all;
        header.has_event_list = self.options.keep_all;
        if self.options.keep_all {
            header.has_previous_sizes = has_previous_sizes;
            if let Some(position) = input.cues_position {
                let cues = valid(read_cues(&mut self.source, position, input.segment_start, None))?;
                header.has_detailed_cues = cues.is_some_and(|cues| cues.are_detailed);
            }
        }
        self.input_tracks = if self.options.keep_all {
            map_all_tracks(input.tracks, header)
        } else {
            map_tracks(input.tracks, header)
        };
        // The header of the copy would not tell how to read such frames. When several tracks go to one, it only tells it for the
        // last one.
        for mapping in &self.input_tracks {
            let Some(track) = mapping.output else { continue };
            let encryption = mapping.storage.encryption();
            let encoding = match mapping.storage.prefix() {
                Err(_) if header.track(track).is_some_and(Track::has_encodings) => None,
                Err(encoding) if encryption.is_none() => Some(encoding),
                _ => Some(TrackEncoding::Encrypted)
                    .filter(|_| header.track(track).and_then(|track| track.encryption.as_ref()) != encryption),
            };
            if let Some(encoding) = encoding {
                return Err(ParseError::Encoded { track, encoding });
            }
        }
        header.tags = resolve_tags(input.tags, header);
        if input.is_complete {
            self.attachments = input.attachments;
        }
        Ok(())
    }

    /// Checks what is copied, and writes the header.
    fn start_copy<W: Write + Seek>(&mut self, output: W) -> Result<Muxer<W>, RemuxError> {
        self.check_encryption()?;
        self.check_keys()?;
        if self.options.cues_first && self.header.cues_room.is_none() {
            self.header.cues_room = Some(self.measure_cues()?);
        }
        let mut muxer = Muxer::new_seekable(output, self.header.clone())?;
        match self.new_key.take() {
            Some((_, cipher, first_iv)) => muxer.set_boxed_cipher(cipher, first_iv)?,
            None => muxer.copy_encrypted(),
        }
        if let Some(duration) = self.duration {
            // The ratio is exactly 1 unless the scale was changed.
            muxer.set_duration(duration * ratio(self.timecode_scale_ns, self.header.timecode_scale_ns));
        }
        copy_attachments(&mut self.source, &self.attachments, &mut muxer)?;
        Ok(muxer)
    }

    /// Fails if the header was changed so that it does not tell how the frames of the copy are encrypted.
    fn check_encryption(&self) -> Result<(), MuxError> {
        let new = self.new_key.as_ref().map(|(encryption, _, _)| encryption);
        for mapping in &self.input_tracks {
            let Some(track) = mapping.output.and_then(|track| self.header.track(track)) else {
                continue;
            };
            let kept = mapping.storage.encryption().filter(|key| !self.keys.has(key));
            if track.encryption.as_ref() != new.or(kept) {
                return Err(MuxError::InvalidHeader("the encryption of a track was changed"));
            }
        }
        Ok(())
    }

    /// Fails if a track needs a key that is absent, or if the key frames of a video show that its key is wrong.
    ///
    /// A key frame can also be damaged, so several must agree.
    fn check_keys(&mut self) -> Result<(), RemuxError> {
        let mut unchecked = Vec::new();
        for mapping in &self.input_tracks {
            let (Some(track), Some(encryption)) = (mapping.output, mapping.storage.encryption()) else {
                continue;
            };
            if self.keys.has(encryption) {
                let is_video = self.header.track(track).is_some_and(|track| track.is_video());
                unchecked.extend(Some(encryption.clone()).filter(|_| is_video));
            } else if self.new_key.is_some() {
                let encoding = TrackEncoding::Encrypted;
                return Err(ParseError::Encoded { track, encoding }.into());
            }
        }
        let mut blocks = Blocks::new(self.clusters.clone());
        let mut data = Vec::new();
        let mut last_error = None;
        let mut wrong_count = 0;
        loop {
            unchecked.retain(|encryption| !self.keys.is_checked(encryption));
            if unchecked.is_empty() {
                return Ok(());
            }
            let next = blocks.next_block(self)?.filter(|_| wrong_count < MAX_WRONG_KEYFRAMES);
            let Some(block) = next else {
                return last_error.map_or(Ok(()), |error: ParseError| Err(error.into()));
            };
            let is_video = self.header.track(block.track).is_some_and(|track| track.is_video());
            if let Some(range) = block
                .frames
                .as_slice()
                .first()
                .filter(|_| is_video && block.is_keyframe)
            {
                match self.read_frame(&block, *range, &mut data) {
                    Err(error @ ParseError::WrongKey { .. }) => {
                        last_error = Some(error);
                        wrong_count += 1;
                    }
                    result => result?,
                }
            }
        }
    }

    /// Reads a frame, and decrypts it if there is a key.
    fn read_frame(&mut self, block: &OpenBlock, range: FrameRange, data: &mut Vec<u8>) -> Result<(), ParseError> {
        let storage = self.input_tracks.get(block.input).map(|mapping| &mapping.storage);
        let prefix = storage.and_then(|storage| storage.prefix().ok());
        self.source.read_frame(range, prefix.unwrap_or_default(), data)?;
        let encryption = storage.and_then(Storage::encryption);
        let (Some(encryption), Some(track)) = (encryption, self.header.track(block.track)) else {
            return Ok(());
        };
        let frame = EncryptedFrame {
            track: block.track,
            codec: &track.codec_id,
            is_keyframe: block.is_keyframe,
            offset: range.offset,
        };
        self.keys.decrypt(encryption, frame, data)
    }

    /// Returns how many bytes to keep for the cues of the copy, from the headers of the blocks.
    ///
    /// This is a little more than needed: it uses the largest time and position for all the cues. The muxer leaves out some
    /// cues in case this is not enough.
    fn measure_cues(&mut self) -> Result<usize, RemuxError> {
        // Without the time, the position and the header of the cues: `CueTime`, `CueTrack` and so on.
        const POINT_LEN: usize = 16;
        const HEADER_LEN: usize = 12;
        // `CueRelativePosition` and `CueDuration`, without the position.
        const DETAILS_LEN: usize = 2 + 2 + 8;

        let has_video = self.header.has_video();
        let scale = self.header.timecode_scale_ns.max(1);
        let max_age = MAX_CLUSTER_DURATION_NS.min(MAX_BLOCK_TIMECODE.saturating_mul(scale));
        let mut last_start: Option<u64> = None;
        let mut max_timestamp = 0;
        let mut count = 0usize;

        let mut blocks = Blocks::new(self.clusters.clone());
        while let Some(block) = blocks.next_block(self)? {
            let is_video = self.header.track(block.track).is_some_and(|track| track.is_video());
            let is_old = last_start.map_or(true, |start| block.timestamp_ns.saturating_sub(start) >= max_age);
            if is_old || (has_video && is_video && block.is_keyframe) {
                last_start = Some(block.timestamp_ns);
                count += 1;
            }
            max_timestamp = block.timestamp_ns.max(max_timestamp);
        }
        // The output has about the size of the input, and this leaves a margin of its size.
        let max_position = self.source.len().saturating_mul(2);
        let mut point_len = POINT_LEN + uint_len(max_timestamp / scale) + uint_len(max_position);
        if self.header.has_detailed_cues {
            point_len += DETAILS_LEN + uint_len(max_position);
        }
        let room = HEADER_LEN + count.saturating_mul(point_len) + SMALLEST_VOID;
        Ok(room.min(MAX_CUES_ROOM))
    }

    /// Returns `None` if the track of the block is not copied.
    fn open_block(&self, block: Block) -> Result<Option<OpenBlock>, RemuxError> {
        let first_offset = block.frames.first().map_or(0, |frame| frame.offset);
        let (input, mapping) = self
            .input_tracks
            .iter()
            .enumerate()
            .find(|(_, track)| track.input_number == block.track)
            .ok_or(ParseError::Invalid {
                offset: first_offset,
                reason: "a block refers to an unknown track",
            })?;
        let Some(track) = mapping.output else {
            return Ok(None);
        };
        let timestamp_ns = u64::try_from(block.timecode)
            .ok()
            .and_then(|timecode| timecode.checked_mul(self.timecode_scale_ns))
            .filter(|timestamp| i64::try_from(*timestamp).is_ok())
            .ok_or(MuxError::TimestampOutOfRange)?;
        let duration_ns = block
            .duration
            .and_then(|duration| duration.checked_mul(self.timecode_scale_ns));
        let count = if self.options.keep_matroska {
            block.frames.len().max(1) as u64
        } else {
            1
        };
        let duration_ns = duration_ns.map(|duration| duration / count);
        Ok(Some(OpenBlock {
            input,
            track,
            timestamp_ns,
            duration_ns,
            is_keyframe: block.is_keyframe,
            discard_padding_ns: block.discard_padding_ns,
            additions: if self.options.keep_all {
                block.additions
            } else {
                Vec::new()
            },
            is_invisible: block.is_invisible,
            frames: block.frames.into_iter(),
        }))
    }
}

/// The frames of a [`Recording`], in the order of the file.
#[derive(Debug)]
pub struct Frames<R: ?Sized> {
    blocks: Blocks,
    block: Option<OpenBlock>,
    /// The last frame.
    data: Vec<u8>,
    additions: Vec<BlockAddition>,
    /// Tells the time of the packets of a block after the first one. Without it, they have the time of the block, as with libxmf.
    clock: Option<PacketClock>,
    is_finished: bool,
    // The last one, for `AnyFrames`.
    recording: Recording<R>,
}

/// Frames of any recording. See [`AnySource`].
type AnyFrames<'input> = Frames<dyn Input + 'input>;

/// Position in the blocks of a recording.
#[derive(Debug)]
struct Blocks {
    clusters: ClusterScanner,
    cluster: Option<OpenCluster>,
}

#[derive(Debug)]
struct OpenCluster {
    cluster: Cluster,
    /// Whether no block was read yet.
    is_new: bool,
}

/// Block whose first frames may have been read.
#[derive(Debug)]
struct OpenBlock {
    /// Index of its track in `input_tracks`. Several input tracks can go to the same output track.
    input: usize,
    track: TrackNumber,
    timestamp_ns: u64,
    /// Duration of all the frames together, or of each one when [`Frames::clock`] is there.
    duration_ns: Option<u64>,
    is_keyframe: bool,
    discard_padding_ns: Option<i64>,
    /// Given with the first frame.
    additions: Vec<AdditionRange>,
    is_invisible: bool,
    frames: vec::IntoIter<FrameRange>,
}

impl<R: Read + Seek> Frames<R> {
    /// Returns the next frame, or `None` at the end. It is also the end where the file is cut short.
    ///
    /// # Errors
    ///
    /// Fails when a cluster starts with an invalid block, when a timestamp is out of range, when a key is absent or wrong, or
    /// when the input fails. There are no more frames after an error.
    pub fn next_frame(&mut self) -> Result<Option<Frame<'_>>, RemuxError> {
        Ok(self.next_packet()?.map(|packet| packet.frame))
    }

    /// Returns the next frame, like [`next_frame`](Self::next_frame), with the duration of its block, which only matters for text.
    ///
    /// Its [additional data](Packet::additions), such as the transparency of a video, is empty without [`RemuxOptions::keep_all`].
    ///
    /// # Errors
    ///
    /// Fails in the same cases as [`next_frame`](Self::next_frame).
    pub fn next_packet(&mut self) -> Result<Option<Packet<'_>>, RemuxError> {
        self.as_dyn().read_packet(false)
    }

    /// Forgets the type of the input.
    fn as_dyn(&mut self) -> &mut AnyFrames<'_> {
        self
    }
}

impl AnyFrames<'_> {
    /// Copies all the frames, and ends the copy.
    fn copy_to<W: Write + Seek>(&mut self, mut muxer: Muxer<W>) -> Result<W, RemuxError> {
        while let Some(packet) = self.read_packet(true)? {
            muxer.write_unless_empty(packet)?;
        }
        Ok(muxer.finalize()?)
    }

    /// Without its key, an encrypted frame is an error, or is returned as it is in the file.
    fn read_packet(&mut self, accepts_encrypted: bool) -> Result<Option<Packet<'_>>, RemuxError> {
        if self.is_finished {
            return Ok(None);
        }
        // Unless there is a frame.
        self.is_finished = true;
        let (block, range) = loop {
            if let Some(block) = &mut self.block {
                if let Some(range) = block.frames.next() {
                    break (block, range);
                }
            }
            self.block = self.blocks.next_block(&mut self.recording)?;
            if self.block.is_none() {
                return Ok(None);
            }
        };
        let mapping = self.recording.input_tracks.get(block.input);
        let encryption = mapping.and_then(|mapping| mapping.storage.encryption());
        if !accepts_encrypted && encryption.is_some_and(|key| !self.recording.keys.has(key)) {
            let (track, encoding) = (block.track, TrackEncoding::Encrypted);
            return Err(ParseError::Encoded { track, encoding }.into());
        }
        let is_decrypted = encryption.map_or(true, |key| self.recording.keys.has(key));
        self.recording.read_frame(block, range, &mut self.data)?;
        self.recording
            .source
            .read_additions(&mem::take(&mut block.additions), &mut self.additions)?;
        self.is_finished = false;
        let timestamp_ns = block.timestamp_ns;
        if let Some(clock) = &mut self.clock {
            let track = self.recording.header.track(block.track);
            let is_plain = is_decrypted && track.is_some_and(|track| !track.has_encodings());
            let default_duration_ns = track.and_then(|track| track.default_duration_ns);
            // This is also needed for the blocks of one packet, since the next one can depend on it.
            let packet_ns =
                is_plain.then(|| clock.next_ns(block.track, track.map(|track| &track.codec_id), &self.data));
            let step_ns = block.duration_ns.or(default_duration_ns).or(packet_ns);
            block.timestamp_ns = timestamp_ns.saturating_add(step_ns.unwrap_or(0));
        }
        let frame = Frame {
            track: block.track,
            timestamp_ns,
            is_keyframe: block.is_keyframe,
            discard_padding_ns: block.discard_padding_ns,
            data: &self.data,
        };
        Ok(Some(Packet {
            duration_ns: block.duration_ns,
            additions: &self.additions,
            is_invisible: block.is_invisible,
            ..Packet::new(frame)
        }))
    }
}

impl Blocks {
    fn new(clusters: ClusterScanner) -> Self {
        Self {
            clusters,
            cluster: None,
        }
    }

    /// Opens the next block to copy.
    fn next_block(&mut self, recording: &mut AnyRecording<'_>) -> Result<Option<OpenBlock>, RemuxError> {
        loop {
            let Some(OpenCluster { cluster, is_new }) = &mut self.cluster else {
                // The clusters were checked, hence the only other error is where the file is cut short.
                let Some(cluster) = none_if_truncated(self.clusters.next_cluster(&mut recording.source))? else {
                    return Ok(None);
                };
                self.cluster = Some(OpenCluster { cluster, is_new: true });
                continue;
            };
            match cluster.next_block(&mut recording.source) {
                Ok(Some(block)) => {
                    *is_new = false;
                    if let Some(block) = recording.open_block(block)? {
                        return Ok(Some(block));
                    }
                    continue;
                }
                Ok(None) => {}
                Err(error @ ParseError::Io(_)) => return Err(error.into()),
                Err(error) if *is_new => return Err(error.into()),
                // Damaged cluster: keep what was read, and continue with the next one if its position is known.
                Err(_) if cluster.has_unknown_size() => return Ok(None),
                Err(_) => {}
            }
            self.clusters.resume_after(cluster);
            self.cluster = None;
        }
    }
}

/// Reads all the clusters once, so that an invalid recording is rejected before anything is written.
///
/// Returns whether some tell the size of the previous one.
fn check_clusters(source: &mut AnySource<'_>, mut clusters: ClusterScanner) -> Result<bool, ParseError> {
    let mut have_previous_size = false;
    while let Some(mut cluster) = none_if_truncated(clusters.next_cluster(source))? {
        have_previous_size |= cluster.has_previous_size;
        // Blocks have to be read to find the end of the cluster only when its size is unknown.
        if cluster.has_unknown_size() {
            loop {
                match cluster.next_block(source) {
                    Ok(Some(_)) => {}
                    Ok(None) => break,
                    Err(ParseError::Truncated { .. }) => return Ok(have_previous_size),
                    Err(error) => return Err(error),
                }
            }
        }
        clusters.resume_after(&cluster);
    }
    Ok(have_previous_size)
}

fn none_if_truncated<T>(result: Result<Option<T>, ParseError>) -> Result<Option<T>, ParseError> {
    match result {
        Err(ParseError::Truncated { .. }) => Ok(None),
        result => result,
    }
}

/// Adds the video and audio tracks to `header`.
fn map_tracks(input: Vec<InputTrack>, header: &mut SegmentHeader) -> Vec<TrackMapping> {
    let mut last_video = None;
    let mut last_audio = None;
    let mut mappings = Vec::with_capacity(input.len());
    let mut are_video = Vec::with_capacity(input.len());
    for track in input {
        let is_video = track.description.as_ref().map(|track| track.is_video());
        // At most one track is lost, since track numbers are unique and go up to 127.
        let output = track.description.and_then(|track| header.add_track(track).ok());
        match is_video {
            Some(true) => last_video = output,
            Some(false) => last_audio = output,
            None => {}
        }
        are_video.push(is_video);
        mappings.push(TrackMapping {
            is_matroska_webvtt: track.is_matroska_webvtt,
            kind: track.kind,
            codec_id: track.codec_id,
            input_number: track.number,
            output: None,
            storage: track.storage,
        });
    }
    for (mapping, is_video) in mappings.iter_mut().zip(are_video) {
        mapping.output = match is_video {
            Some(true) => last_video,
            Some(false) => last_audio,
            None => None,
        };
    }
    // Audio wins over video, which is what libxmf does.
    header.cues_track = last_audio.or(last_video);
    mappings
}

/// Adds the tracks that are described to `header`, each with its own frames.
pub(crate) fn map_all_tracks(input: Vec<InputTrack>, header: &mut SegmentHeader) -> Vec<TrackMapping> {
    let to_mapping = |track: InputTrack| TrackMapping {
        is_matroska_webvtt: track.is_matroska_webvtt,
        kind: track.kind,
        codec_id: track.codec_id,
        input_number: track.number,
        // At most one track is lost, since track numbers are unique and go up to 127.
        output: track.description.and_then(|track| header.add_track(track).ok()),
        storage: track.storage,
    };
    // The cues index the first video track by default.
    input.into_iter().map(to_mapping).collect()
}

/// Rewrites the recording at `input` as a seekable file at `output`, which is created or replaced.
///
/// The input is never modified. The output is not touched when the input is invalid or when it is the same file. When
/// the copy fails later, what the output contained is lost, and it is left incomplete.
///
/// # Errors
///
/// - [`RemuxError::Open`] when a file cannot be opened, or when both paths lead to the same file. On Windows, this
///   includes an input that is open for writing elsewhere.
/// - The cases listed by [`Recording::parse`] and [`Recording::remux`].
pub fn remux_file(input: impl AsRef<Path>, output: impl AsRef<Path>) -> Result<(), RemuxError> {
    remux_file_with(input, output, RemuxOptions::default())
}

/// Does the same as [`remux_file`], with options.
///
/// # Errors
///
/// Fails in the same cases as [`remux_file`].
pub fn remux_file_with(
    input: impl AsRef<Path>,
    output: impl AsRef<Path>,
    options: RemuxOptions,
) -> Result<(), RemuxError> {
    remux_file_changed(input, output, options, |_| Ok(()))
}

/// Does the same as [`remux_file_with`], after `change` prepared the recording, for instance to change its key.
///
/// # Errors
///
/// Fails in the same cases as [`remux_file`], or when `change` fails. The output is not touched then, nor when a key is absent or
/// wrong.
pub fn remux_file_changed(
    input: impl AsRef<Path>,
    output: impl AsRef<Path>,
    options: RemuxOptions,
    change: impl FnOnce(&mut Recording<File>) -> Result<(), RemuxError>,
) -> Result<(), RemuxError> {
    let input = open_input(input.as_ref()).map_err(RemuxError::Open)?;
    #[cfg(unix)]
    let input_metadata = input.metadata().map_err(RemuxError::Open)?;
    let mut recording = Recording::parse_with(input, options)?;
    change(&mut recording)?;
    recording.as_dyn().check_keys()?;
    #[cfg(unix)]
    check_is_another_file(&input_metadata, output.as_ref()).map_err(RemuxError::Open)?;
    let output = File::create(output).map_err(RemuxError::Open)?;
    // Flushed when the muxer finalizes the file.
    recording.remux(BufWriter::new(output))?;
    Ok(())
}

/// Opens a file so that it cannot be opened for writing until it is closed, whatever path is used.
#[cfg(windows)]
pub(crate) fn open_input(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;

    const FILE_SHARE_READ: u32 = 1;

    File::options().read(true).share_mode(FILE_SHARE_READ).open(path)
}

#[cfg(not(windows))]
pub(crate) fn open_input(path: &Path) -> io::Result<File> {
    File::open(path)
}

/// Fails when `path` leads to the file that has the given metadata, since creating it again would erase it.
#[cfg(unix)]
pub(crate) fn check_is_another_file(metadata: &std::fs::Metadata, path: &Path) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;

    match std::fs::metadata(path) {
        Ok(other) if (other.dev(), other.ino()) == (metadata.dev(), metadata.ino()) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the input and the output are the same file",
        )),
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}
