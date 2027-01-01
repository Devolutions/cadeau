//! Reads the tracks of WebM, Matroska and MP4 files.

use std::io::{Read, Seek};

use xmf_media::{AudioCodec, Container, VideoCodec};
use xmf_mp4::file::{CodecName, MediaKind, SampleEntry};
use xmf_webm::{FrameCipher, Reader, Track, TrackNumber, TrackSettings};

use crate::Error;

/// ID of the data that is the transparency of a picture, next to its packet.
const ALPHA_ID: u64 = 1;

/// Codec of a track.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrackCodec {
    /// Pictures that [`PictureDecoder`](crate::PictureDecoder) decodes.
    Video(VideoCodec),
    /// Sound that [`SoundDecoder`](crate::SoundDecoder) decodes.
    Audio(AudioCodec),
    /// Events of a recording: kinds and texts.
    Events,
    /// Subtitles and other texts.
    Text,
    /// Another codec, with its name in Matroska, or else its usual name, such as `AAC`.
    Other(String),
}

impl TrackCodec {
    /// Returns the name that [`from_name`](Self::from_name) and pages use.
    #[must_use]
    pub fn name(&self) -> &str {
        match self {
            Self::Video(codec) => video_codec_name(*codec),
            Self::Audio(AudioCodec::Opus) => "opus",
            Self::Audio(AudioCodec::Vorbis) => "vorbis",
            Self::Audio(_) => "",
            Self::Events => "events",
            Self::Text => "text",
            Self::Other(id) => id,
        }
    }

    fn from_webm(track: &Track) -> Self {
        let id = &track.codec_id;
        if let Some(codec) = VideoCodec::from_webm(id) {
            return Self::Video(codec);
        }
        if let Some(codec) = AudioCodec::from_webm(id) {
            return Self::Audio(codec);
        }
        if track.is_text() {
            let is_event = id.as_bytes() == b"D_WEBVTT/METADATA";
            return if is_event { Self::Events } else { Self::Text };
        }
        match id.as_bytes() {
            b"V_MPEG4/ISO/AVC" => Self::Video(VideoCodec::H264),
            id => Self::Other(String::from_utf8_lossy(id).into_owned()),
        }
    }
}

/// Returns the name of a codec for a page.
#[must_use]
pub fn video_codec_name(codec: VideoCodec) -> &'static str {
    match codec {
        VideoCodec::Vp8 => "vp8",
        VideoCodec::Vp9 => "vp9",
        VideoCodec::Av1 => "av1",
        VideoCodec::H264 => "h264",
        _ => "",
    }
}

/// Returns the codec that has a name.
///
/// # Errors
///
/// Fails if no codec has it.
pub fn video_codec(name: &str) -> Result<VideoCodec, Error> {
    [VideoCodec::Vp8, VideoCodec::Vp9, VideoCodec::Av1, VideoCodec::H264]
        .into_iter()
        .find(|codec| video_codec_name(*codec) == name)
        .ok_or(Error::InvalidArgument("the codec must be vp8, vp9, av1 or h264"))
}

/// What the frames of a track are for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackKind {
    /// Pictures.
    Video,
    /// Sound.
    Audio,
    /// Events, subtitles or other texts.
    Text,
    /// Something else.
    Other,
}

/// Description of a track.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct TrackInfo {
    /// What the frames are for.
    pub kind: TrackKind,
    /// How they are encoded.
    pub codec: TrackCodec,
    /// What the decoder needs before the first frame, if anything.
    pub codec_private: Vec<u8>,
    /// Width and height of the pictures, or 0.
    pub size: (u32, u32),
    /// Whether frames can have a transparency.
    pub has_alpha: bool,
    /// Samples per second of the sound, or 0.
    pub sample_rate: f32,
    /// Channels of the sound, or 0.
    pub channels: u32,
    /// What the decoder of the sound adds before it.
    pub codec_delay_ns: u64,
    /// Name for users.
    pub name: Option<String>,
    /// Language, such as `eng`, when the file tells it.
    pub language: Option<String>,
    /// ID of the key that the frames need.
    pub key_id: Option<Vec<u8>>,
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

impl TrackInfo {
    fn new(codec: TrackCodec) -> Self {
        Self {
            kind: match &codec {
                TrackCodec::Video(_) => TrackKind::Video,
                TrackCodec::Audio(_) => TrackKind::Audio,
                TrackCodec::Events | TrackCodec::Text => TrackKind::Text,
                TrackCodec::Other(_) => TrackKind::Other,
            },
            codec,
            codec_private: Vec::new(),
            size: (0, 0),
            has_alpha: false,
            sample_rate: 0.0,
            channels: 0,
            codec_delay_ns: 0,
            name: None,
            language: None,
            key_id: None,
        }
    }

    fn from_webm(track: &Track) -> Self {
        let mut info = Self {
            codec_private: track.codec_private.clone().unwrap_or_default(),
            codec_delay_ns: track.codec_delay_ns,
            name: track.name.as_deref().map(text),
            language: track
                .language_bcp47
                .as_ref()
                .or(track.language.as_ref())
                .map(|id| text(id)),
            key_id: track.encryption.as_ref().map(|encryption| encryption.key_id.clone()),
            ..Self::new(TrackCodec::from_webm(track))
        };
        match &track.settings {
            TrackSettings::Video(video) => {
                info.kind = TrackKind::Video;
                info.size = (video.size.width, video.size.height);
                info.has_alpha = video.has_alpha;
            }
            TrackSettings::Audio(audio) => {
                info.kind = TrackKind::Audio;
                info.sample_rate = audio.sampling_frequency;
                info.channels = audio.channels;
            }
            _ => {}
        }
        info
    }

    /// Describes a track of an MP4 file from another program.
    fn from_mp4(track: &xmf_mp4::file::Track) -> Self {
        let entry = track.entries.first();
        let codec = match entry.map(SampleEntry::codec) {
            Some(CodecName::Vp8) => TrackCodec::Video(VideoCodec::Vp8),
            Some(CodecName::Vp9) => TrackCodec::Video(VideoCodec::Vp9),
            Some(CodecName::Av1) => TrackCodec::Video(VideoCodec::Av1),
            Some(CodecName::H264) => TrackCodec::Video(VideoCodec::H264),
            Some(CodecName::Opus) => TrackCodec::Audio(AudioCodec::Opus),
            Some(CodecName::Unknown) | None => {
                TrackCodec::Other(entry.map_or_else(String::new, |entry| text(&entry.format())))
            }
            Some(codec) => TrackCodec::Other(codec.to_string()),
        };
        let mut info = Self {
            kind: match track.kind {
                MediaKind::Video => TrackKind::Video,
                MediaKind::Audio => TrackKind::Audio,
                MediaKind::Text => TrackKind::Text,
                _ => TrackKind::Other,
            },
            codec_private: entry.and_then(SampleEntry::decoder_config).unwrap_or_default(),
            name: track.name.clone(),
            language: track.language.clone(),
            ..Self::new(codec)
        };
        if let Some(size) = entry.and_then(SampleEntry::dimensions) {
            info.size = (size.width, size.height);
        }
        if let Some(audio) = entry.and_then(SampleEntry::audio) {
            info.channels = audio.channels;
            #[allow(clippy::cast_possible_truncation)] // A rate does not need more.
            let rate = audio.sample_rate as f32;
            info.sample_rate = rate;
        }
        #[cfg(feature = "opus")]
        if let TrackCodec::Audio(_) = info.codec {
            let header = xmf_opus::StreamHeader::parse(&info.codec_private);
            info.codec_delay_ns = header.map_or(0, |header| header.codec_delay_ns());
        }
        info
    }
}

/// Encoded frame, or event.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct Frame {
    /// Number of the track, from 0.
    pub track: usize,
    /// Time from the start of the recording.
    pub time_ns: u64,
    /// How long it lasts, when the file tells it.
    pub duration_ns: Option<u64>,
    /// Whether decoding can start here.
    pub is_key_frame: bool,
    /// Sound to drop at the end.
    pub discard_padding_ns: i64,
    /// Data for the decoder. For an event, it is as the file has it: see [`event`](Self::event).
    pub data: Vec<u8>,
    /// Data for the decoder of the transparency.
    pub alpha: Option<Vec<u8>>,
    /// Kind and text of an event.
    pub event: Option<(String, String)>,
}

/// Chapter of a recording.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ChapterInfo {
    /// Start.
    pub start_ns: u64,
    /// First title.
    pub title: String,
}

#[derive(Debug)]
enum Source<R> {
    WebM(Box<Reader<R>>),
    /// Made by Cadeau, thus with events.
    Mp4(Box<xmf_mp4::Frames<R>>),
    /// Made by another program.
    OtherMp4(Box<xmf_mp4::file::Reader<R>>),
}

/// Reads the frames of a recording, in the order of the file.
///
/// The frames can go to a [`PictureDecoder`](crate::PictureDecoder), to a [`SoundDecoder`](crate::SoundDecoder), or to the
/// decoders of the browser.
#[derive(Debug)]
pub struct RecordingReader<R> {
    source: Source<R>,
    tracks: Vec<TrackInfo>,
    /// Track of MP4 for each of the tracks.
    mp4_tracks: Vec<xmf_mp4::Track>,
}

impl<R: Read + Seek> RecordingReader<R> {
    /// Opens a file. Its content tells its format.
    ///
    /// # Errors
    ///
    /// Fails if the file is not a recording, or if its header is damaged.
    pub fn new(mut input: R) -> Result<Self, Error> {
        let container = Container::detect(&mut input).map_err(Error::failed("open the recording"))?;
        if container == Container::Mp4 {
            return Self::from_mp4(input);
        }
        let reader = Reader::new_matroska(input).map_err(Error::failed("open the recording"))?;
        Ok(Self {
            tracks: reader.header().tracks.iter().map(TrackInfo::from_webm).collect(),
            source: Source::WebM(Box::new(reader)),
            mp4_tracks: Vec::new(),
        })
    }

    fn from_mp4(mut input: R) -> Result<Self, Error> {
        if xmf_mp4::Recording::parse(&mut input).is_err() {
            let reader = xmf_mp4::file::Reader::new(input).map_err(Error::failed("open the recording"))?;
            return Ok(Self {
                tracks: reader.tracks().iter().map(TrackInfo::from_mp4).collect(),
                source: Source::OtherMp4(Box::new(reader)),
                mp4_tracks: Vec::new(),
            });
        }
        let recording = xmf_mp4::Recording::parse(input).map_err(Error::failed("open the recording"))?;
        let codec = match recording.codec() {
            xmf_mp4::Codec::H264 => VideoCodec::H264,
            xmf_mp4::Codec::Av1 => VideoCodec::Av1,
            xmf_mp4::Codec::Vp9 => VideoCodec::Vp9,
            xmf_mp4::Codec::Vp8 => VideoCodec::Vp8,
            _ => return Err(Error::Unsupported("the codec of the video")),
        };
        let size = recording.dimensions();
        let video = TrackInfo {
            size: (size.width, size.height),
            ..TrackInfo::new(TrackCodec::Video(codec))
        };
        let (mut tracks, mut mp4_tracks) = (vec![video], vec![xmf_mp4::Track::Video]);
        if let Some(audio) = recording.audio() {
            tracks.push(TrackInfo {
                sample_rate: 48_000.0,
                channels: audio.channels().unwrap_or(0).into(),
                codec_delay_ns: audio.codec_delay_ns(),
                codec_private: audio.codec_private,
                ..TrackInfo::new(TrackCodec::Audio(AudioCodec::Opus))
            });
            mp4_tracks.push(xmf_mp4::Track::Audio);
        }
        if recording.has_events() {
            tracks.push(TrackInfo::new(TrackCodec::Events));
            mp4_tracks.push(xmf_mp4::Track::Events);
        }
        Ok(Self {
            source: Source::Mp4(Box::new(recording.into_frames())),
            tracks,
            mp4_tracks,
        })
    }

    /// Returns the tracks.
    #[must_use]
    pub fn tracks(&self) -> &[TrackInfo] {
        &self.tracks
    }

    /// Returns the format.
    #[must_use]
    pub fn container(&self) -> &'static str {
        match &self.source {
            Source::WebM(reader) if reader.is_matroska() => "matroska",
            Source::WebM(_) => "webm",
            Source::Mp4(_) | Source::OtherMp4(_) => "mp4",
        }
    }

    /// Returns the duration, when the file tells it.
    #[must_use]
    pub fn duration_ns(&self) -> Option<u64> {
        match &self.source {
            Source::WebM(reader) => reader.duration_ns(),
            Source::Mp4(frames) => Some(frames.recording().duration_ns()),
            Source::OtherMp4(reader) => Some(reader.duration_ns()),
        }
    }

    /// Returns the names and values about the whole recording.
    #[must_use]
    pub fn tags(&self) -> Vec<(String, String)> {
        match &self.source {
            Source::WebM(reader) => {
                let tags = reader.header().tags.iter().filter(|tag| tag.targets.is_empty());
                let tags = tags.flat_map(|tag| &tag.simple_tags).filter(|tag| tag.binary.is_none());
                tags.map(|tag| (text(&tag.name), text(&tag.value))).collect()
            }
            Source::Mp4(frames) => frames.recording().tags().to_vec(),
            Source::OtherMp4(reader) => reader.tags().to_vec(),
        }
    }

    /// Returns the chapters.
    #[must_use]
    pub fn chapters(&self) -> Vec<ChapterInfo> {
        let Source::WebM(reader) = &self.source else {
            return Vec::new();
        };
        let chapters = reader.header().chapters.iter();
        let info = |chapter: &xmf_webm::Chapter| ChapterInfo {
            start_ns: chapter.start_ns,
            title: chapter
                .titles
                .first()
                .map(|title| text(&title.text))
                .unwrap_or_default(),
        };
        chapters.map(info).collect()
    }

    /// Returns the names and the media types of the files that are attached.
    #[must_use]
    pub fn attachments(&self) -> Vec<(String, String)> {
        let Source::WebM(reader) = &self.source else {
            return Vec::new();
        };
        let attachments = reader.attachments().iter();
        attachments
            .map(|attachment| (text(&attachment.name), text(&attachment.media_type)))
            .collect()
    }

    /// Reads a file that is attached.
    ///
    /// # Errors
    ///
    /// Fails if there is no such file, if it is too large for the memory, or if it cannot be read.
    pub fn read_attachment(&mut self, index: usize) -> Result<Vec<u8>, Error> {
        /// The rest of the memory is for the recording.
        const MAX_LEN: u64 = 512 * 1024 * 1024;
        const BLOCK: usize = 64 * 1024;
        const NO_SUCH_FILE: Error = Error::InvalidArgument("there is no such attachment");
        let Source::WebM(reader) = &mut self.source else {
            return Err(NO_SUCH_FILE);
        };
        let size = reader.attachments().get(index).ok_or(NO_SUCH_FILE)?.size;
        if size > MAX_LEN {
            return Err(Error::Unsupported("the attachment is too large"));
        }
        // The size can be wrong, so the memory only grows with what is there.
        let mut data = Vec::new();
        let mut block = vec![0; BLOCK];
        loop {
            let read = reader.read_attachment(index, data.len() as u64, &mut block);
            match read.map_err(Error::failed("read the attachment"))? {
                0 => return Ok(data),
                len => data.extend_from_slice(&block[..len]),
            }
        }
    }

    /// Gives a key for the tracks that need it. A wrong one gives errors, or none for sound, which is then only noise.
    pub fn add_cipher(&mut self, key_id: &[u8], cipher: impl FrameCipher + Send + Sync + 'static) {
        if let Source::WebM(reader) = &mut self.source {
            reader.add_cipher(key_id, cipher);
        }
    }

    fn webm_number(reader: &Reader<R>, track: usize) -> Option<TrackNumber> {
        reader.header().track_number(track)
    }

    /// Reads or skips the frames of a track. A number that no track has does nothing.
    pub fn set_track_enabled(&mut self, track: usize, is_enabled: bool) {
        match &mut self.source {
            Source::WebM(reader) => {
                if let Some(number) = Self::webm_number(reader, track) {
                    reader.set_track_enabled(number, is_enabled);
                }
            }
            Source::Mp4(frames) => {
                if let Some(track) = self.mp4_tracks.get(track) {
                    frames.set_track_enabled(*track, is_enabled);
                }
            }
            Source::OtherMp4(reader) => reader.set_track_enabled(track, is_enabled),
        }
    }

    /// Moves to the last key frame at or before a time, or else to the first one, and returns its time.
    ///
    /// Returns `None` if there is no key frame.
    ///
    /// # Errors
    ///
    /// Fails when the file cannot be read.
    pub fn seek(&mut self, time_ns: u64) -> Result<Option<u64>, Error> {
        match &mut self.source {
            Source::WebM(reader) => reader.seek(time_ns).map_err(Error::failed("seek")),
            Source::Mp4(frames) => Ok(frames.seek(time_ns)),
            Source::OtherMp4(reader) => {
                let time_ns = reader.seek(i64::try_from(time_ns).unwrap_or(i64::MAX));
                Ok(time_ns.map(|time_ns| u64::try_from(time_ns).unwrap_or(0)))
            }
        }
    }

    /// Reads the next frame of the tracks that are enabled, or returns `None` at the end.
    ///
    /// # Errors
    ///
    /// Fails when the file is damaged or cannot be read, and when the key of the frame is missing or wrong.
    pub fn next_frame(&mut self) -> Result<Option<Frame>, Error> {
        match &mut self.source {
            Source::WebM(reader) => {
                let packet = reader.next_frame().map_err(Error::failed("read the recording"))?;
                let Some(packet) = packet else { return Ok(None) };
                let index = usize::from(packet.frame.track.get()).saturating_sub(1);
                let mut frame = Frame {
                    track: index,
                    time_ns: packet.frame.timestamp_ns,
                    duration_ns: packet.duration_ns,
                    is_key_frame: packet.frame.is_keyframe,
                    discard_padding_ns: packet.frame.discard_padding_ns.unwrap_or(0),
                    data: packet.frame.data.to_vec(),
                    alpha: None,
                    event: None,
                };
                let info = self.tracks.get(index);
                if info.is_some_and(|info| info.has_alpha) {
                    let alpha = packet.additions.iter().find(|addition| addition.id == ALPHA_ID);
                    frame.alpha = alpha.map(|addition| addition.data.clone());
                }
                if info.is_some_and(|info| matches!(info.codec, TrackCodec::Events | TrackCodec::Text)) {
                    let cue = xmf_webm::TextCue::parse(&frame.data);
                    frame.event = cue.map(|cue| (cue.identifier.to_owned(), cue.text.to_owned()));
                }
                Ok(Some(frame))
            }
            Source::Mp4(frames) => {
                let frame = frames.next_frame().map_err(Error::failed("read the recording"))?;
                let Some(frame) = frame else { return Ok(None) };
                let track = self.mp4_tracks.iter().position(|track| *track == frame.track);
                Ok(Some(Frame {
                    track: track.unwrap_or(0),
                    time_ns: frame.timestamp_ns,
                    duration_ns: None,
                    is_key_frame: frame.is_keyframe,
                    discard_padding_ns: frame.discard_padding_ns.try_into().unwrap_or(i64::MAX),
                    data: frame.data.to_vec(),
                    alpha: None,
                    event: frame.event().map(|(kind, text)| (kind.to_owned(), text.to_owned())),
                }))
            }
            Source::OtherMp4(reader) => {
                let packet = reader.next_packet().map_err(Error::failed("read the recording"))?;
                let Some(packet) = packet else { return Ok(None) };
                // The sound starts before zero, by the delay of its codec. In WebM, the delay is added.
                let delay_ns = self.tracks.get(packet.track).map_or(0, |track| track.codec_delay_ns);
                let time_ns = packet.presentation_ns.saturating_add_unsigned(delay_ns);
                Ok(Some(Frame {
                    track: packet.track,
                    time_ns: u64::try_from(time_ns).unwrap_or(0),
                    duration_ns: None,
                    is_key_frame: packet.is_keyframe,
                    discard_padding_ns: 0,
                    data: packet.data.to_vec(),
                    alpha: None,
                    event: None,
                }))
            }
        }
    }
}
