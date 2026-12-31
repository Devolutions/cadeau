//! Finds the events of a recording.

use std::{error, fmt};

use xmf_mp4::Track as Mp4Track;
use xmf_webm::{CodecId, Reader, SegmentHeader, TextCue, TextKind};

use crate::cipher::Aes128;
use crate::input::Input;

/// How much of the file is kept while its events are read. They come in the order of the file, or nearly.
const MAX_KEPT_LEN: u64 = 32 * 1024 * 1024;

/// How much of the file opening it can need. Everything is kept until then, since it starts again after each missing block.
const MAX_START_LEN: u64 = 256 * 1024 * 1024;

const EBML_MAGIC: [u8; 4] = [0x1A, 0x45, 0xDF, 0xA3];

/// Something that happened during a recording.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    /// Time from the start of the recording, in nanoseconds.
    pub time_ns: u64,
    /// What happened, such as `window`.
    pub kind: String,
    /// Details, such as the title of the window.
    pub text: String,
}

/// Where a chapter starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChapterStart {
    /// Time from the start of the recording, in nanoseconds.
    pub time_ns: u64,
    /// The first title.
    pub title: String,
}

/// What a file tells about itself.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Details {
    /// Duration in nanoseconds, or `None` if the recording is not finished.
    pub duration_ns: Option<u64>,
    /// Names and values about the whole file, with its title as `TITLE`.
    pub tags: Vec<(String, String)>,
    /// Chapters.
    pub chapters: Vec<ChapterStart>,
    /// Whether the file has a track of events.
    pub has_events: bool,
    /// ID of the key that the events need.
    pub key_id: Option<Vec<u8>>,
}

/// What to do after a call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Progress {
    /// The block at this position of the file is needed: [push](EventReader::push) it, then do the same call again.
    Missing(u64),
    /// There is more to do.
    More,
    /// It is done.
    Done,
}

/// Why a file cannot be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl error::Error for Error {}

#[derive(Debug)]
enum Source {
    WebM(Box<Reader<Input>>),
    Mp4(Box<xmf_mp4::Frames<Input>>),
}

/// Reads the events of a file that comes by blocks.
#[derive(Debug)]
pub struct EventReader {
    input: Input,
    /// Absent until the file is open.
    source: Option<Source>,
    details: Details,
    events: Vec<Event>,
    unreadable_count: u32,
}

impl EventReader {
    /// Prepares to read a file of `len` bytes.
    #[must_use]
    pub fn new(len: u64) -> Self {
        Self {
            input: Input::new(len),
            source: None,
            details: Details::default(),
            events: Vec::new(),
            unreadable_count: 0,
        }
    }

    /// Adds a part of the file. Blocks of [`BLOCK_LEN`](crate::BLOCK_LEN) bytes that are not complete are ignored. Returns
    /// `false` if there is no complete one.
    pub fn push(&mut self, offset: u64, bytes: &[u8]) -> bool {
        self.input.push(offset, bytes)
    }

    /// Reads what the file tells about itself.
    ///
    /// # Errors
    ///
    /// Fails when the file is neither a WebM nor an MP4 file, or when its start is damaged.
    pub fn open(&mut self) -> Result<Progress, Error> {
        if self.source.is_some() {
            return Ok(Progress::Done);
        }
        if self.input.len() > MAX_START_LEN {
            return Err(Error("the description of the file is too large".to_owned()));
        }
        match self.try_open() {
            Ok(source) => {
                self.source = Some(source);
                self.input.set_max_len(MAX_KEPT_LEN);
                Ok(Progress::Done)
            }
            Err(error) => self.or_missing(error),
        }
    }

    fn try_open(&mut self) -> Result<Source, ReadError> {
        let mut start = [0; 4];
        std::io::Read::read_exact(&mut self.input.clone(), &mut start)?;
        if start == EBML_MAGIC {
            let mut reader = Reader::new(self.input.clone())?;
            self.details = webm_details(&reader);
            for index in 0..reader.header().tracks.len() {
                if let Some(track) = reader.header().track_number(index) {
                    let is_enabled = is_event_track(&reader.header().tracks[index]);
                    reader.set_track_enabled(track, is_enabled);
                }
            }
            return Ok(Source::WebM(Box::new(reader)));
        }
        let recording = xmf_mp4::Recording::parse(self.input.clone())?;
        self.details = Details {
            duration_ns: Some(recording.duration_ns()).filter(|duration_ns| *duration_ns > 0),
            tags: recording.tags().to_vec(),
            chapters: Vec::new(),
            has_events: recording.has_events(),
            key_id: None,
        };
        let mut frames = recording.into_frames();
        for track in [Mp4Track::Video, Mp4Track::Audio] {
            frames.set_track_enabled(track, false);
        }
        Ok(Source::Mp4(Box::new(frames)))
    }

    /// Changes an error of the input to the block that it needs.
    fn or_missing(&self, error: ReadError) -> Result<Progress, Error> {
        match (error, self.input.missing()) {
            (ReadError::Input, Some(offset)) => Ok(Progress::Missing(offset)),
            (ReadError::Input, None) => Err(Error("the file is shorter than expected".to_owned())),
            (ReadError::File(reason), _) => Err(Error(reason)),
        }
    }

    /// Returns what the file tells about itself, once it is open.
    #[must_use]
    pub fn details(&self) -> &Details {
        &self.details
    }

    /// Gives the key of the events, once the file is open.
    pub fn set_key(&mut self, key: &[u8; 16]) {
        if let (Some(Source::WebM(reader)), Some(key_id)) = (&mut self.source, &self.details.key_id) {
            reader.add_cipher(key_id, Aes128::new(key));
        }
    }

    /// Reads at most `count` events, in the order of the file. [`take_events`](Self::take_events) gives them.
    ///
    /// Damaged parts are skipped. Without its key, an encrypted file has no event here.
    ///
    /// # Errors
    ///
    /// Fails when the file is not open.
    pub fn read_events(&mut self, count: usize) -> Result<Progress, Error> {
        let Some(source) = &mut self.source else {
            return Err(Error("the file is not open".to_owned()));
        };
        if !self.details.has_events {
            return Ok(Progress::Done);
        }
        for _ in 0..count {
            let event = match source {
                Source::WebM(reader) => next_webm_event(reader),
                Source::Mp4(frames) => next_mp4_event(frames),
            };
            match event {
                Ok(Some(event)) => self.events.push(event),
                Ok(None) => return Ok(Progress::Done),
                Err(ReadError::File(_)) => self.unreadable_count = self.unreadable_count.saturating_add(1),
                Err(error @ ReadError::Input) => return self.or_missing(error),
            }
        }
        Ok(Progress::More)
    }

    /// Takes the events that were read since the last call.
    pub fn take_events(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.events)
    }

    /// How many damaged parts were skipped. With a wrong key, this is the number of events.
    #[must_use]
    pub fn unreadable_count(&self) -> u32 {
        self.unreadable_count
    }
}

enum ReadError {
    Input,
    File(String),
}

impl From<std::io::Error> for ReadError {
    fn from(_: std::io::Error) -> Self {
        Self::Input
    }
}

impl From<xmf_webm::ParseError> for ReadError {
    fn from(error: xmf_webm::ParseError) -> Self {
        match error {
            xmf_webm::ParseError::Io(_) => Self::Input,
            error => Self::File(error.to_string()),
        }
    }
}

impl From<xmf_mp4::ParseError> for ReadError {
    fn from(error: xmf_mp4::ParseError) -> Self {
        match error {
            xmf_mp4::ParseError::Io(_) => Self::Input,
            error => Self::File(error.to_string()),
        }
    }
}

/// The recorder names its track `Events`. Another track of data, such as the one of the signatures, has another name.
fn is_event_track(track: &xmf_webm::Track) -> bool {
    track.codec_id == CodecId::WebVtt(TextKind::Metadata)
        && track.name.as_deref().map_or(true, |name| name == b"Events")
}

fn next_webm_event(reader: &mut Reader<Input>) -> Result<Option<Event>, ReadError> {
    let Some(packet) = reader.next_frame()? else {
        return Ok(None);
    };
    let cue = TextCue::parse(packet.frame.data).ok_or_else(|| ReadError::File("an event is damaged".to_owned()))?;
    Ok(Some(Event {
        time_ns: packet.frame.timestamp_ns,
        kind: cue.identifier.to_owned(),
        text: cue.text.to_owned(),
    }))
}

fn next_mp4_event(frames: &mut xmf_mp4::Frames<Input>) -> Result<Option<Event>, ReadError> {
    let Some(frame) = frames.next_frame()? else {
        return Ok(None);
    };
    let (kind, text) = frame
        .event()
        .ok_or_else(|| ReadError::File("an event is damaged".to_owned()))?;
    Ok(Some(Event {
        time_ns: frame.timestamp_ns,
        kind: kind.to_owned(),
        text: text.to_owned(),
    }))
}

fn webm_details(reader: &Reader<Input>) -> Details {
    let header = reader.header();
    let to_text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    let track = header.tracks.iter().find(|track| is_event_track(track));
    let encryption = track.and_then(|track| track.encryption.as_ref());
    let to_chapter = |chapter: &xmf_webm::Chapter| ChapterStart {
        time_ns: chapter.start_ns,
        title: chapter
            .titles
            .first()
            .map(|title| to_text(&title.text))
            .unwrap_or_default(),
    };
    Details {
        duration_ns: reader.duration_ns(),
        tags: webm_tags(header),
        chapters: header.chapters.iter().map(to_chapter).collect(),
        has_events: track.is_some(),
        key_id: encryption.map(|encryption| encryption.key_id.clone()),
    }
}

fn webm_tags(header: &SegmentHeader) -> Vec<(String, String)> {
    let to_text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    let about_the_file = header.tags.iter().filter(|tag| tag.targets.is_empty());
    let texts = about_the_file
        .flat_map(|tag| &tag.simple_tags)
        .filter(|tag| tag.binary.is_none());
    let mut tags: Vec<_> = texts.map(|tag| (to_text(&tag.name), to_text(&tag.value))).collect();
    if let Some(title) = &header.title {
        if tags.iter().all(|(name, _)| name != "TITLE") {
            tags.insert(0, ("TITLE".to_owned(), to_text(title)));
        }
    }
    tags
}

/// Converts a time to milliseconds, for JavaScript.
#[cfg(target_arch = "wasm32")]
#[allow(clippy::cast_precision_loss)] // Exact for 104 days, and then nearly.
pub(crate) fn to_ms(time_ns: u64) -> f64 {
    time_ns as f64 / 1e6
}

#[cfg(test)]
mod tests;
