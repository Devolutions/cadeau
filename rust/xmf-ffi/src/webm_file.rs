//! Writes the frames that an application gives, as WebM.

use std::collections::BTreeSet;
use std::fs::File;
use std::io::{self, BufWriter};
use std::{fmt, mem};

use xmf_stream::BufferWriter;
use xmf_webm::{
    Av1Config, BlockAddition, Chapter, CodecId, Frame, MuxError, Muxer, SegmentHeader, Tag, TagTarget, TextCue, Track,
    TrackNumber, TrackSettings, Vp9Config,
};

use crate::destination::{self, Destination};
use crate::webm_types::ALPHA_ID;

/// Size of the writes to the file. Other programs can read the file meanwhile.
const FILE_BLOCK: usize = 4096;

/// Largest index that can be at the start of the file.
const MAX_CUES_ROOM: usize = 16 * 1024 * 1024;

/// Limit on the memory used by the frames that wait for the header.
const MAX_WAITING_BYTES: usize = 256 * 1024 * 1024;

/// What a waiting frame costs in memory besides its data.
const WAITING_FRAME_OVERHEAD: usize = 64;

/// How long the header waits for the first frame of the VP9 tracks. Their private data is optional.
const MAX_VP9_WAIT_NS: u64 = 1_000_000_000;

/// Private data of an AV1 track that never gets a frame: version 1, and nothing else.
const EMPTY_AV1_CONFIG: [u8; 4] = [0x81, 0, 0, 0];

#[derive(Debug)]
pub(crate) enum FileError {
    /// The file cannot be created. The frame can be given again.
    Open,
    /// The output failed, and the writer cannot be used any more.
    Write,
    /// The argument is not valid, or the function cannot be called now.
    Argument,
    /// The frame is older than the previous one of its track, or than the last picture.
    Order,
    NoFrame,
    TooMuchWaiting,
}

impl From<MuxError> for FileError {
    fn from(error: MuxError) -> Self {
        match error {
            MuxError::InvalidHeader(_) | MuxError::UnknownTrack(_) | MuxError::InvalidFrame(_) => Self::Argument,
            MuxError::NonMonotonicTimestamp { .. } | MuxError::TimestampOutOfRange => Self::Order,
            MuxError::TooMuchQueuedAudio => Self::TooMuchWaiting,
            MuxError::NoFrames => Self::NoFrame,
            _ => Self::Write,
        }
    }
}

/// Frame to write.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Packet<'a> {
    /// Number of its track, from 1.
    pub(crate) track: u32,
    pub(crate) time_ns: u64,
    /// 0 if it is unknown.
    pub(crate) duration_ns: u64,
    pub(crate) is_key_frame: bool,
    pub(crate) discard_padding_ns: i64,
    pub(crate) data: &'a [u8],
    /// Transparency of a picture, or nothing. Its track must tell that it has some.
    pub(crate) alpha: &'a [u8],
}

/// Writes a file or a live stream.
#[derive(Debug)]
pub(crate) struct WebmFile {
    destination: Option<Destination>,
    header: SegmentHeader,
    numbers: Vec<TrackNumber>,
    /// Tracks whose private data comes from their first frame.
    incomplete: BTreeSet<usize>,
    state: State,
    /// Time of the last frame of each track. The muxer does not check the sound that it holds until the next picture.
    last_times_ns: Vec<u64>,
    /// When the last frame ends. Text does not count: it can say how long something lasts after the last picture.
    end_ns: u64,
    /// Written at the end.
    chapters: Vec<Chapter>,
    /// Tags that came after the header, also written at the end.
    later_tags: Vec<Tag>,
}

enum State {
    /// The settings can still change.
    New,
    /// The output is open, but the header is not complete.
    Waiting(Output, WaitingFrames),
    Writing(Box<OutputMuxer>),
    /// The output is complete.
    Finished,
    /// The output failed.
    Failed,
}

impl fmt::Debug for State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::New => "New",
            Self::Waiting(..) => "Waiting",
            Self::Writing(_) => "Writing",
            Self::Finished => "Finished",
            Self::Failed => "Failed",
        })
    }
}

enum Output {
    File(BufWriter<File>),
    Buffer(BufferWriter),
}

#[derive(Default)]
struct WaitingFrames {
    frames: Vec<WaitingFrame>,
    bytes: usize,
}

struct WaitingFrame {
    track: TrackNumber,
    timestamp_ns: u64,
    is_keyframe: bool,
    discard_padding_ns: Option<i64>,
    duration_ns: u64,
    data: Vec<u8>,
    additions: Vec<BlockAddition>,
}

enum OutputMuxer {
    File(Muxer<BufWriter<File>>),
    Buffer(Muxer<BufferWriter>),
}

impl OutputMuxer {
    fn new(output: Output, header: SegmentHeader) -> Result<Self, MuxError> {
        Ok(match output {
            Output::File(file) => Self::File(Muxer::new_seekable(file, header)?),
            Output::Buffer(buffer) => Self::Buffer(Muxer::new_live(buffer, header)?),
        })
    }

    /// Only text keeps its duration, where 0 means that it is unknown.
    fn write(
        &mut self,
        frame: Frame<'_>,
        additions: &[BlockAddition],
        duration_ns: u64,
        is_text: bool,
    ) -> Result<(), MuxError> {
        match self {
            Self::File(muxer) => write_to(muxer, frame, additions, duration_ns, is_text),
            Self::Buffer(muxer) => write_to(muxer, frame, additions, duration_ns, is_text),
        }
    }

    fn add_chapter(&mut self, chapter: Chapter) -> Result<(), MuxError> {
        match self {
            Self::File(muxer) => muxer.add_chapter(chapter),
            Self::Buffer(muxer) => muxer.add_chapter(chapter),
        }
    }

    fn add_tag(&mut self, tag: Tag) -> Result<(), MuxError> {
        match self {
            Self::File(muxer) => muxer.add_tag(tag),
            Self::Buffer(muxer) => muxer.add_tag(tag),
        }
    }

    fn finalize(self, end_ns: u64) -> Result<(), MuxError> {
        match self {
            Self::File(mut muxer) => {
                muxer.set_end(end_ns);
                muxer.finalize()?.into_inner().map_err(io::IntoInnerError::into_error)?;
            }
            Self::Buffer(muxer) => {
                muxer.finalize()?;
            }
        }
        Ok(())
    }
}

fn write_to<W: io::Write>(
    muxer: &mut Muxer<W>,
    frame: Frame<'_>,
    additions: &[BlockAddition],
    duration_ns: u64,
    is_text: bool,
) -> Result<(), MuxError> {
    if !is_text {
        let mut packet = xmf_webm::Packet::new(frame);
        packet.additions = additions;
        return muxer.write_packet(packet);
    }
    let cue = TextCue::parse(frame.data).ok_or(MuxError::InvalidFrame("the text is not a cue"))?;
    let duration_ns = Some(duration_ns).filter(|duration| *duration > 0);
    muxer.write_text(frame.track, frame.timestamp_ns, duration_ns, &cue)
}

impl WebmFile {
    pub(crate) fn new() -> Self {
        let mut header = SegmentHeader::new("xmf");
        header.has_only_keyframe_cues = true;
        header.has_sorted_blocks = true;
        header.has_event_list = true;
        Self {
            destination: None,
            header,
            numbers: Vec::new(),
            incomplete: BTreeSet::new(),
            state: State::New,
            last_times_ns: Vec::new(),
            end_ns: 0,
            chapters: Vec::new(),
            later_tags: Vec::new(),
        }
    }

    fn check_new(&self) -> Result<(), FileError> {
        match self.state {
            State::New => Ok(()),
            _ => Err(FileError::Argument),
        }
    }

    pub(crate) fn set_destination(&mut self, destination: Destination) -> Result<(), FileError> {
        self.check_new()?;
        self.destination = Some(destination);
        Ok(())
    }

    pub(crate) fn set_cues_room(&mut self, size: usize) -> Result<(), FileError> {
        self.check_new()?;
        if size > MAX_CUES_ROOM {
            return Err(FileError::Argument);
        }
        self.header.cues_room = Some(size).filter(|size| *size > 0);
        Ok(())
    }

    /// Adds a track, and returns its number.
    pub(crate) fn add_track(&mut self, track: Track) -> Result<u32, FileError> {
        self.check_new()?;
        let has_private_data = track.codec_private.is_some();
        let is_valid = match &track.settings {
            TrackSettings::Video(video) => video.size.width > 0 && video.size.height > 0,
            TrackSettings::Audio(audio) => {
                audio.channels > 0 && audio.sampling_frequency.is_finite() && audio.sampling_frequency > 0.0
            }
            TrackSettings::Text => true,
            _ => false,
        };
        let needs_private_data = matches!(track.codec_id, CodecId::Opus | CodecId::Vorbis);
        if !is_valid || (needs_private_data && !has_private_data) {
            return Err(FileError::Argument);
        }
        check_settings(&track)?;

        let is_incomplete = !has_private_data && matches!(track.codec_id, CodecId::Vp9 | CodecId::Av1);
        let number = self.header.add_track(track)?;
        if is_incomplete {
            self.incomplete.insert(self.numbers.len());
        }
        self.numbers.push(number);
        self.last_times_ns.push(0);
        Ok(number.get().into())
    }

    /// Returns an error once the output is complete, or failed.
    fn check_open(&self) -> Result<(), FileError> {
        match self.state {
            State::Finished => Err(FileError::Argument),
            State::Failed => Err(FileError::Write),
            State::New | State::Waiting(..) | State::Writing(_) => Ok(()),
        }
    }

    /// Adds a chapter. All of them are written at the end.
    pub(crate) fn add_chapter(&mut self, chapter: Chapter) -> Result<(), FileError> {
        self.check_open()?;
        let last_ns = chapter.end_ns.unwrap_or(chapter.start_ns);
        if last_ns < chapter.start_ns || i64::try_from(last_ns).is_err() {
            return Err(FileError::Argument);
        }
        self.chapters.push(chapter);
        Ok(())
    }

    /// Adds a tag about a track, or about the whole file for 0. It is in the header if this is not written yet.
    pub(crate) fn add_tag(&mut self, track: u32, mut tag: Tag) -> Result<(), FileError> {
        self.check_open()?;
        if track > 0 {
            let index = usize::try_from(track - 1).map_err(|_| FileError::Argument)?;
            let number = self.numbers.get(index).ok_or(FileError::Argument)?;
            tag.targets = vec![TagTarget::Track(*number)];
        }
        if matches!(self.state, State::Writing(_)) {
            self.later_tags.push(tag);
        } else {
            self.header.tags.push(tag);
        }
        Ok(())
    }

    /// Writes a text without identifier or settings.
    pub(crate) fn write_text(
        &mut self,
        track: u32,
        time_ns: u64,
        duration_ns: u64,
        text: &str,
    ) -> Result<(), FileError> {
        self.write(Packet {
            track,
            time_ns,
            duration_ns,
            is_key_frame: true,
            discard_padding_ns: 0,
            data: format!("\n\n{text}").as_bytes(),
            alpha: &[],
        })
    }

    pub(crate) fn write(&mut self, packet: Packet<'_>) -> Result<(), FileError> {
        let index = usize::try_from(packet.track)
            .ok()
            .and_then(|track| track.checked_sub(1));
        let index = index.ok_or(FileError::Argument)?;
        let track = self.header.tracks.get(index).ok_or(FileError::Argument)?;
        let (is_video, is_text) = (track.is_video(), track.is_text());
        self.check_open()?;
        if packet.data.is_empty() || (is_text && TextCue::parse(packet.data).is_none()) {
            return Err(FileError::Argument);
        }
        let end_ns = packet.time_ns.checked_add(packet.duration_ns);
        if !end_ns.is_some_and(|end_ns| i64::try_from(end_ns).is_ok()) {
            return Err(FileError::Argument);
        }
        let has_alpha = matches!(&track.settings, TrackSettings::Video(video) if video.has_alpha);
        if !packet.alpha.is_empty() && !has_alpha {
            return Err(FileError::Argument);
        }
        if packet.time_ns < self.min_time_ns(index) {
            return Err(FileError::Order);
        }
        let frame = Frame {
            track: *self.numbers.get(index).ok_or(FileError::Argument)?,
            timestamp_ns: packet.time_ns,
            is_keyframe: packet.is_key_frame || !is_video,
            discard_padding_ns: Some(packet.discard_padding_ns).filter(|padding| *padding != 0),
            data: packet.data,
        };

        let is_first = matches!(self.state, State::New | State::Waiting(..)) && self.incomplete.contains(&index);
        let config = if is_first {
            let track = config_from(track, frame).ok_or(FileError::Argument)?;
            Some(track)
        } else {
            None
        };

        if matches!(self.state, State::New) {
            let destination = self.destination.as_ref().ok_or(FileError::Argument)?;
            let output = open(destination).map_err(|_| FileError::Open)?;
            self.state = State::Waiting(output, WaitingFrames::default());
        }
        if let Some(config) = config {
            if let Some(track) = self.header.tracks.get_mut(index) {
                track.codec_private = Some(config);
            }
            self.incomplete.remove(&index);
        }
        let additions = Some(packet.alpha).filter(|alpha| !alpha.is_empty());
        let additions = additions.map(|alpha| BlockAddition {
            id: ALPHA_ID,
            data: alpha.to_vec(),
        });
        self.write_or_wait(frame, additions.as_slice(), packet.duration_ns, is_text)?;

        if let Some(last) = self.last_times_ns.get_mut(index) {
            *last = packet.time_ns;
        }
        if !is_text {
            self.end_ns = self.end_ns.max(packet.time_ns.saturating_add(packet.duration_ns));
        }
        Ok(())
    }

    /// Returns the time of the oldest frame that the track at `index` can get now.
    ///
    /// The muxer holds the sound until the next picture, which can thus be older than this sound. Files made by FFmpeg need
    /// this: they have Opus sound a few milliseconds early.
    fn min_time_ns(&self, index: usize) -> u64 {
        let has_video = self.header.tracks.iter().any(Track::is_video);
        let times = self.header.tracks.iter().zip(&self.last_times_ns).enumerate();
        let times = times.filter(|(other, (track, _))| *other == index || !has_video || track.is_video());
        times.map(|(_, (_, time_ns))| *time_ns).max().unwrap_or(0)
    }

    fn write_or_wait(
        &mut self,
        frame: Frame<'_>,
        additions: &[BlockAddition],
        duration_ns: u64,
        is_text: bool,
    ) -> Result<(), FileError> {
        let must_wait = self.must_wait(frame.timestamp_ns);
        if let State::Waiting(_, waiting) = &mut self.state {
            if must_wait {
                return waiting.push(frame, additions, duration_ns);
            }
            self.start()?;
        }
        let State::Writing(muxer) = &mut self.state else {
            return Err(FileError::Argument);
        };
        let result = muxer
            .write(frame, additions, duration_ns, is_text)
            .map_err(FileError::from);
        if matches!(result, Err(FileError::Write)) {
            self.state = State::Failed;
        }
        result
    }

    /// Returns whether the header should wait for the first frame of a track, when `time_ns` is the time of the last frame.
    fn must_wait(&self, time_ns: u64) -> bool {
        let State::Waiting(_, waiting) = &self.state else {
            return false;
        };
        let start_ns = waiting.frames.first().map_or(time_ns, |first| first.timestamp_ns);
        let can_wait_for_vp9 = time_ns.saturating_sub(start_ns) < MAX_VP9_WAIT_NS;
        let mut tracks = self
            .incomplete
            .iter()
            .filter_map(|index| self.header.tracks.get(*index));
        tracks.any(|track| can_wait_for_vp9 || track.codec_id == CodecId::Av1)
    }

    /// Writes the header, and the frames that were waiting.
    fn start(&mut self) -> Result<(), FileError> {
        // It stays so if one of the next steps fails.
        let State::Waiting(output, mut waiting) = mem::replace(&mut self.state, State::Failed) else {
            return Err(FileError::Argument);
        };
        self.header.date_utc_ns = destination::date_utc_ns();
        for index in mem::take(&mut self.incomplete) {
            if let Some(track) = self.header.tracks.get_mut(index) {
                if track.codec_id == CodecId::Av1 {
                    track.codec_private = Some(EMPTY_AV1_CONFIG.to_vec());
                }
            }
        }
        let mut muxer = OutputMuxer::new(output, self.header.clone())?;
        // The first picture may be older than much of the sound.
        waiting.frames.sort_by_key(|frame| frame.timestamp_ns);
        for frame in waiting.frames {
            let is_text = self.header.track(frame.track).is_some_and(Track::is_text);
            match muxer.write(frame.as_frame(), &frame.additions, frame.duration_ns, is_text) {
                // There is nothing to store, such as an AV1 packet with only a delimiter.
                Ok(()) | Err(MuxError::InvalidFrame(_)) => {}
                Err(error) => return Err(error.into()),
            }
        }
        self.state = State::Writing(Box::new(muxer));
        Ok(())
    }

    /// Completes the output, and closes it.
    pub(crate) fn finish(&mut self) -> Result<(), FileError> {
        if matches!(self.state, State::Waiting(..)) {
            self.start()?;
        }
        match mem::replace(&mut self.state, State::Finished) {
            State::Writing(mut muxer) => {
                mem::take(&mut self.chapters)
                    .into_iter()
                    .try_for_each(|chapter| muxer.add_chapter(chapter))?;
                mem::take(&mut self.later_tags)
                    .into_iter()
                    .try_for_each(|tag| muxer.add_tag(tag))?;
                Ok(muxer.finalize(self.end_ns)?)
            }
            State::New => Err(FileError::NoFrame),
            State::Failed => Err(FileError::Write),
            State::Waiting(..) | State::Finished => Err(FileError::Argument),
        }
    }
}

impl WaitingFrames {
    fn push(&mut self, frame: Frame<'_>, additions: &[BlockAddition], duration_ns: u64) -> Result<(), FileError> {
        let bytes = self
            .bytes
            .saturating_add(frame.data.len())
            .saturating_add(additions.iter().map(|addition| addition.data.len()).sum())
            .saturating_add(WAITING_FRAME_OVERHEAD);
        if bytes > MAX_WAITING_BYTES {
            return Err(FileError::TooMuchWaiting);
        }
        self.bytes = bytes;
        self.frames.push(WaitingFrame {
            track: frame.track,
            timestamp_ns: frame.timestamp_ns,
            is_keyframe: frame.is_keyframe,
            discard_padding_ns: frame.discard_padding_ns,
            duration_ns,
            data: frame.data.to_vec(),
            additions: additions.to_vec(),
        });
        Ok(())
    }
}

impl WaitingFrame {
    fn as_frame(&self) -> Frame<'_> {
        Frame {
            track: self.track,
            timestamp_ns: self.timestamp_ns,
            is_keyframe: self.is_keyframe,
            discard_padding_ns: self.discard_padding_ns,
            data: &self.data,
        }
    }
}

/// Refuses early the settings that the muxer would refuse with the first frame.
fn check_settings(track: &Track) -> Result<(), FileError> {
    let mut track = track.clone();
    track.codec_private.get_or_insert_with(|| EMPTY_AV1_CONFIG.to_vec());
    let mut header = SegmentHeader::new("");
    header.add_track(track)?;
    Muxer::new_live(io::sink(), header)?;
    Ok(())
}

/// Makes the private data of a track from its first frame. Returns `None` if this is not a key frame, or if it is damaged.
fn config_from(track: &Track, first: Frame<'_>) -> Option<Vec<u8>> {
    if !first.is_keyframe {
        return None;
    }
    if track.codec_id == CodecId::Av1 {
        return Some(Av1Config::from_packet(first.data)?.codec_private().to_vec());
    }
    let config = Vp9Config::from_packet(first.data)?;
    Some(match track.default_duration_ns.filter(|duration| *duration > 0) {
        #[allow(clippy::cast_precision_loss)] // The rate only chooses a level.
        Some(duration) => config.with_frame_rate(1e9 / duration as f64).codec_private(),
        None => config.codec_private(),
    })
}

fn open(destination: &Destination) -> io::Result<Output> {
    Ok(match destination {
        Destination::File(path) => Output::File(BufWriter::with_capacity(FILE_BLOCK, destination::create(path)?)),
        Destination::Buffer(buffer) => Output::Buffer(BufferWriter::new(buffer.clone())),
    })
}
