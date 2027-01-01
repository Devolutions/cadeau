//! Writes pictures, sound and events to a WebM or MP4 file, when something else encodes them, such as the browser.

use core::mem;
use std::collections::VecDeque;
use std::io::{self, Seek, SeekFrom, Write};

use xmf_aes::Aes128;
use xmf_media::{webm_track, AudioCodec, Colors, Container, VideoCodec};
use xmf_webm::{
    BlockAddition, Chapter, CodecId, Dimensions, Encryption, Frame, Muxer, Packet, SegmentHeader, SimpleTag, Tag,
    TextCue, TextKind, Track, TrackNumber,
};

use crate::encoder::ALPHA_ID;
use crate::Error;

/// How long a track can have nothing before the other ones are written without it.
const MAX_WAIT_NS: u64 = 10_000_000_000;

/// The same as in the recordings of the native library. A cue point takes about 20 bytes.
const CUES_ROOM: usize = 32 * 1024;

/// Duration of the events, which are for programs: they are not shown.
const EVENT_DURATION_NS: u64 = 1_000_000;

/// Longest fragment of a live MP4.
const LIVE_FRAGMENT_NS: u64 = 100_000_000;

/// Sound of a file.
#[derive(Debug, Clone)]
pub struct SoundTrack {
    /// How it is encoded.
    pub codec: AudioCodec,
    /// Samples per second.
    pub sample_rate: u32,
    /// From 1 to 255.
    pub channels: u32,
    /// What the decoder needs before the first packet. Opus and Vorbis always have such a header.
    pub header: Vec<u8>,
}

/// Key that encrypts a file.
#[derive(Debug)]
pub struct WriterKey {
    /// How the file tells which key it needs.
    pub encryption: Encryption,
    /// The key.
    pub cipher: Aes128,
    /// Random number, which must be another one for each file with the same key.
    pub first_iv: u64,
}

/// Settings of a [`FileWriter`].
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct FileWriterOptions {
    /// Kind of file.
    pub container: Container,
    /// Codec of the pictures.
    pub codec: VideoCodec,
    /// Width of the first picture.
    pub width: u32,
    /// Height of the first picture.
    pub height: u32,
    /// What the file tells about the colors. The frames of some codecs do not tell it.
    pub colors: Colors,
    /// Whether pictures can have a transparency.
    pub has_alpha: bool,
    /// The sound, if there is some.
    pub sound: Option<SoundTrack>,
    /// Whether there can be events.
    pub has_events: bool,
    /// Whether the index of a WebM is before the pictures, so that a player can seek without the end of the file.
    pub has_index_first: bool,
    /// Names and values, such as `TITLE`.
    pub tags: Vec<(String, String)>,
    /// Current date, in nanoseconds since the start of 2001.
    pub date_utc_ns: Option<i64>,
    /// ID of the first track. The other ones follow it. It should be random, and small enough for this.
    pub first_uid: u64,
}

impl FileWriterOptions {
    /// Describes a file without sound or events.
    #[must_use]
    pub fn new(container: Container, codec: VideoCodec, width: u32, height: u32) -> Self {
        Self {
            container,
            codec,
            width,
            height,
            colors: Colors::UNKNOWN,
            has_alpha: false,
            sound: None,
            has_events: false,
            has_index_first: false,
            tags: Vec::new(),
            date_utc_ns: None,
            first_uid: 1,
        }
    }

    fn check(&self, has_key: bool) -> Result<(), Error> {
        let is_vpx = matches!(self.codec, VideoCodec::Vp8 | VideoCodec::Vp9);
        if self.has_alpha && !is_vpx {
            return Err(Error::Unsupported("only VP8 and VP9 can have a transparency"));
        }
        if self.width == 0 || self.height == 0 {
            return Err(Error::InvalidArgument("the size of the pictures is zero"));
        }
        if let Some(sound) = &self.sound {
            if sound.channels == 0 || sound.sample_rate == 0 || sound.header.is_empty() {
                return Err(Error::InvalidArgument("the sound has no rate, channels or header"));
            }
        }
        match self.container {
            Container::WebM if self.codec == VideoCodec::H264 => Err(Error::Unsupported("a WebM cannot have H.264")),
            Container::WebM => Ok(()),
            Container::Mp4 if self.has_alpha => Err(Error::Unsupported("an MP4 cannot have a transparency")),
            Container::Mp4 if has_key => Err(Error::Unsupported("an MP4 cannot be encrypted")),
            Container::Mp4 if self.sound.as_ref().is_some_and(|sound| sound.codec != AudioCodec::Opus) => {
                Err(Error::Unsupported("the sound of an MP4 must be Opus"))
            }
            Container::Mp4 => Ok(()),
            _ => Err(Error::Unsupported("this kind of file cannot be written")),
        }
    }
}

/// Where the bytes go.
enum Output<F> {
    File(F),
    /// Bytes that the caller did not take yet.
    Live(Vec<u8>),
}

impl<F: Write> Write for Output<F> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        match self {
            Self::File(file) => file.write(data),
            Self::Live(waiting) => waiting.write(data),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::File(file) => file.flush(),
            Self::Live(_) => Ok(()),
        }
    }
}

impl<F: Seek> Seek for Output<F> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        match self {
            Self::File(file) => file.seek(position),
            Self::Live(_) => Err(io::ErrorKind::Unsupported.into()),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Tracks {
    video: TrackNumber,
    sound: Option<TrackNumber>,
    events: Option<TrackNumber>,
}

enum State<F> {
    /// No picture was written.
    Empty(Output<F>),
    WebM(Box<Muxer<Output<F>>>, Tracks),
    Mp4(Box<xmf_mp4::Muxer<Output<F>>>),
    /// The file could not be started.
    Failed,
}

struct Picture {
    time_ns: u64,
    data: Vec<u8>,
    alpha: Option<Vec<u8>>,
    is_key_frame: bool,
}

struct SoundPacket {
    time_ns: u64,
    data: Vec<u8>,
}

struct Event {
    time_ns: u64,
    kind: String,
    text: String,
}

/// What comes next in the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Next {
    Picture,
    Sound,
    Event,
}

/// Writes encoded pictures and packets of sound, with events and chapters.
///
/// The pictures are in order, and so is the sound, but one can be up to 10 seconds ahead of the other: they wait in memory. All the times
/// have the same origin, which can be any one: the file starts at zero with the first picture.
pub struct FileWriter<F> {
    options: FileWriterOptions,
    key: Option<WriterKey>,
    is_live: bool,
    state: State<F>,
    pictures: VecDeque<Picture>,
    sound: VecDeque<SoundPacket>,
    /// In the order of their times.
    events: VecDeque<Event>,
    /// Time of the first picture.
    start_ns: Option<u64>,
    last_picture_ns: u64,
    last_sound_ns: Option<u64>,
    /// Time of the last picture and of the last sound in an MP4 file.
    mp4_picture_ns: Option<u64>,
    mp4_sound_ns: Option<u64>,
    /// Time of the last frame in the file.
    written_ns: u64,
    chapters: Vec<Chapter>,
}

impl<F: Write + Seek> FileWriter<F> {
    /// Writes to a file, which must be empty, or to a stream if there is none. Nothing is written before the first picture.
    ///
    /// # Errors
    ///
    /// Fails if this kind of file cannot have what the settings tell.
    pub fn new(options: FileWriterOptions, key: Option<WriterKey>, file: Option<F>) -> Result<Self, Error> {
        options.check(key.is_some())?;
        Ok(Self {
            options,
            key,
            is_live: file.is_none(),
            state: State::Empty(file.map_or_else(|| Output::Live(Vec::new()), Output::File)),
            pictures: VecDeque::new(),
            sound: VecDeque::new(),
            events: VecDeque::new(),
            start_ns: None,
            last_picture_ns: 0,
            last_sound_ns: None,
            mp4_picture_ns: None,
            mp4_sound_ns: None,
            written_ns: 0,
            chapters: Vec::new(),
        })
    }

    /// Adds an encoded picture, as encoders and [`RecordingReader`](crate::RecordingReader) return it. H.264 has start codes. `alpha` is the
    /// transparency, which is encoded like another picture.
    ///
    /// # Errors
    ///
    /// Fails if the first picture is not a key frame, if the time goes back, or if the file cannot be written. The error can be about an
    /// earlier frame that was waiting.
    pub fn add_picture(&mut self, data: Vec<u8>, alpha: Option<Vec<u8>>, time_ns: u64) -> Result<(), Error> {
        if data.is_empty() {
            return Err(Error::InvalidArgument("the picture is empty"));
        }
        let is_key_frame = self.options.codec.is_key_frame(&data);
        match self.start_ns {
            None if !is_key_frame => {
                return Err(Error::InvalidArgument("the first picture is not a key frame"));
            }
            None => self.start_ns = Some(time_ns),
            Some(_) if time_ns < self.last_picture_ns => {
                return Err(Error::InvalidArgument("the picture is before the last one"));
            }
            Some(_) => {}
        }
        if alpha.is_some() && !self.options.has_alpha {
            return Err(Error::InvalidArgument("the file was created without transparency"));
        }
        self.last_picture_ns = time_ns;
        self.pictures.push_back(Picture {
            time_ns,
            data,
            alpha,
            is_key_frame,
        });
        self.write_ready(false)
    }

    /// Adds a packet of sound. What is before the first picture is left out.
    ///
    /// # Errors
    ///
    /// Fails if the file has no sound, if the time goes back, or if the file cannot be written.
    pub fn add_sound(&mut self, data: Vec<u8>, time_ns: u64) -> Result<(), Error> {
        if self.options.sound.is_none() {
            return Err(Error::InvalidArgument("the file was created without sound"));
        }
        if data.is_empty() {
            return Err(Error::InvalidArgument("the packet of sound is empty"));
        }
        if self.last_sound_ns.is_some_and(|last| time_ns < last) {
            return Err(Error::InvalidArgument("the sound is before the last one"));
        }
        self.last_sound_ns = Some(time_ns);
        self.sound.push_back(SoundPacket { time_ns, data });
        self.write_ready(false)
    }

    /// Adds an event with a text. Before the first picture, it gets the time of this picture. When it comes too late, it gets the time of what
    /// is already in the file.
    ///
    /// # Errors
    ///
    /// Fails if the file has no events, if the kind is not a line of text, or if the file cannot be written.
    pub fn add_event(&mut self, kind: &str, text: &str, time_ns: u64) -> Result<(), Error> {
        /// The limit of MP4, for both texts and the line between them.
        const MAX_LEN: usize = 65_534;
        if !self.options.has_events {
            return Err(Error::InvalidArgument("the file was created without events"));
        }
        if kind.is_empty() || kind.contains(['\r', '\n']) || kind.len() + text.len() > MAX_LEN {
            return Err(Error::InvalidArgument(
                "the event is too long, or its kind is not a line",
            ));
        }
        let index = self.events.partition_point(|event| event.time_ns <= time_ns);
        self.events.insert(
            index,
            Event {
                time_ns,
                kind: kind.to_owned(),
                text: text.to_owned(),
            },
        );
        self.write_ready(false)
    }

    /// Adds a chapter, which lasts until the next one. The chapters are written at the end.
    ///
    /// # Errors
    ///
    /// Fails if the file cannot have chapters: it is an MP4 or a stream.
    pub fn add_chapter(&mut self, title: &str, time_ns: u64) -> Result<(), Error> {
        if self.is_live || self.options.container != Container::WebM {
            return Err(Error::Unsupported("only a WebM file can have chapters"));
        }
        let index = self.chapters.partition_point(|chapter| chapter.start_ns <= time_ns);
        self.chapters.insert(index, Chapter::new(time_ns, title));
        Ok(())
    }

    /// The bytes of the stream since the last call. A file gives none.
    #[must_use]
    pub fn take_output(&mut self) -> Vec<u8> {
        let output = match &mut self.state {
            State::Empty(output) => output,
            State::WebM(muxer, _) => muxer.get_mut(),
            State::Mp4(muxer) => muxer.get_mut(),
            State::Failed => return Vec::new(),
        };
        match output {
            Output::Live(waiting) => mem::take(waiting),
            Output::File(_) => Vec::new(),
        }
    }

    /// Writes what is waiting, and completes the file. The last picture stays until `end_ns`. Returns the file, or the end of the stream.
    ///
    /// # Errors
    ///
    /// Fails if there is no picture, or if the file cannot be written.
    pub fn finish(mut self, end_ns: Option<u64>) -> Result<(Option<F>, Vec<u8>), Error> {
        self.write_ready(true)?;
        let start_ns = self.start_ns.unwrap_or(0);
        let end_ns = end_ns.filter(|end_ns| *end_ns > self.last_picture_ns);
        let end_ns = end_ns.map(|end_ns| end_ns - start_ns);
        let output = match self.state {
            State::Empty(_) => return Err(Error::InvalidArgument("there is no picture")),
            State::Failed => return Err(Error::InvalidArgument("the file could not be started")),
            State::WebM(mut muxer, tracks) => {
                if let Some(end_ns) = end_ns {
                    muxer.set_end(end_ns);
                }
                // After the IDs of the tracks.
                let track_count = 1 + u64::from(tracks.sound.is_some()) + u64::from(tracks.events.is_some());
                for (mut chapter, uid) in self.chapters.into_iter().zip(self.options.first_uid + track_count..) {
                    chapter.start_ns = chapter.start_ns.saturating_sub(start_ns);
                    chapter.uid = Some(uid);
                    muxer.add_chapter(chapter).map_err(Error::failed("write a chapter"))?;
                }
                muxer.finalize().map_err(Error::failed("complete the file"))?
            }
            State::Mp4(muxer) => match end_ns {
                Some(end_ns) => muxer.finalize_at(end_ns),
                None => muxer.finalize(),
            }
            .map_err(Error::failed("complete the file"))?,
        };
        Ok(match output {
            Output::File(file) => (Some(file), Vec::new()),
            Output::Live(rest) => (None, rest),
        })
    }

    /// Returns what has the lowest time, with this time.
    fn next(&self) -> Option<(Next, u64)> {
        let picture = self.pictures.front().map(|picture| (Next::Picture, picture.time_ns));
        let sound = self.sound.front().map(|packet| (Next::Sound, packet.time_ns));
        // Events cannot be before what is already written.
        let event = self
            .events
            .front()
            .map(|event| (Next::Event, event.time_ns.max(self.written_ns)));
        // The first one wins if several have the same time.
        [picture, sound, event]
            .into_iter()
            .flatten()
            .min_by_key(|(_, time_ns)| *time_ns)
    }

    /// Writes what nothing can precede anymore, or everything at the end.
    fn write_ready(&mut self, is_end: bool) -> Result<(), Error> {
        let Some(start_ns) = self.start_ns else {
            return Ok(());
        };
        self.start()?;
        while self.sound.front().is_some_and(|packet| packet.time_ns < start_ns) {
            self.sound.pop_front();
        }
        let sound_ns = self.last_sound_ns.unwrap_or(0);
        let (limit_ns, newest_ns) = match self.options.sound {
            Some(_) => (self.last_picture_ns.min(sound_ns), self.last_picture_ns.max(sound_ns)),
            None => (self.last_picture_ns, self.last_picture_ns),
        };
        let limit_ns = limit_ns.max(newest_ns.saturating_sub(MAX_WAIT_NS));
        let mut has_picture = false;
        while let Some((next, time_ns)) = self.next() {
            // The file starts with the first picture, whatever the sound is.
            let is_ready = is_end || time_ns <= limit_ns;
            if !is_ready {
                break;
            }
            self.written_ns = self.written_ns.max(time_ns);
            match next {
                Next::Picture => {
                    has_picture = true;
                    self.write_picture()?;
                }
                Next::Sound => self.write_sound()?,
                Next::Event => self.write_event(time_ns)?,
            }
        }
        match &mut self.state {
            State::Mp4(muxer) if self.is_live && has_picture && !is_end => {
                muxer.flush_finished().map_err(Error::failed("write the stream"))
            }
            _ => Ok(()),
        }
    }

    /// Creates the muxer once the first picture is known, because the description of some codecs comes from it.
    fn start(&mut self) -> Result<(), Error> {
        if !matches!(self.state, State::Empty(_)) {
            return Ok(());
        }
        let Some(first) = self.pictures.front() else {
            return Ok(());
        };
        let State::Empty(output) = mem::replace(&mut self.state, State::Failed) else {
            return Ok(());
        };
        let options = &self.options;
        self.written_ns = first.time_ns;
        self.state = if options.container == Container::Mp4 {
            let header = mp4_header(options, self.is_live);
            let create = if self.is_live {
                xmf_mp4::Muxer::new_live
            } else {
                xmf_mp4::Muxer::new_seekable
            };
            State::Mp4(Box::new(
                create(output, header).map_err(Error::failed("start the file"))?,
            ))
        } else {
            let (header, tracks) = webm_header(options, self.key.as_ref(), &first.data)?;
            let create = if self.is_live {
                Muxer::new_live
            } else {
                Muxer::new_seekable
            };
            let mut muxer = create(output, header).map_err(Error::failed("start the file"))?;
            if let Some(key) = self.key.take() {
                muxer
                    .set_cipher(key.cipher, key.first_iv)
                    .map_err(Error::failed("encrypt the file"))?;
            }
            State::WebM(Box::new(muxer), tracks)
        };
        Ok(())
    }

    /// Converts a time of the caller to one of the file.
    fn file_time(&self, time_ns: u64) -> u64 {
        time_ns.saturating_sub(self.start_ns.unwrap_or(0))
    }

    fn write_picture(&mut self) -> Result<(), Error> {
        let Some(picture) = self.pictures.pop_front() else {
            return Ok(());
        };
        let time_ns = self.file_time(picture.time_ns);
        let failed = "write a picture";
        match &mut self.state {
            State::WebM(muxer, tracks) => {
                let additions: Vec<_> = picture
                    .alpha
                    .map(|data| BlockAddition { id: ALPHA_ID, data })
                    .into_iter()
                    .collect();
                let mut packet = Packet::new(Frame {
                    track: tracks.video,
                    timestamp_ns: time_ns,
                    is_keyframe: picture.is_key_frame,
                    discard_padding_ns: None,
                    data: &picture.data,
                });
                packet.additions = &additions;
                muxer.write_packet(packet).map_err(Error::failed(failed))
            }
            State::Mp4(muxer) => {
                let time_ns = later(&mut self.mp4_picture_ns, time_ns);
                muxer
                    .write_frame(xmf_mp4::Frame::video(time_ns, picture.is_key_frame, &picture.data))
                    .map_err(Error::failed(failed))
            }
            State::Empty(_) | State::Failed => Err(Error::InvalidArgument("the file could not be started")),
        }
    }

    fn write_sound(&mut self) -> Result<(), Error> {
        let Some(packet) = self.sound.pop_front() else {
            return Ok(());
        };
        let time_ns = self.file_time(packet.time_ns);
        let failed = "write the sound";
        match &mut self.state {
            State::WebM(muxer, Tracks { sound: Some(track), .. }) => muxer
                .write_frame(Frame {
                    track: *track,
                    timestamp_ns: time_ns,
                    is_keyframe: true,
                    discard_padding_ns: None,
                    data: &packet.data,
                })
                .map_err(Error::failed(failed)),
            State::Mp4(muxer) => {
                let time_ns = later(&mut self.mp4_sound_ns, time_ns);
                muxer
                    .write_frame(xmf_mp4::Frame::audio(time_ns, &packet.data))
                    .map_err(Error::failed(failed))
            }
            _ => Ok(()),
        }
    }

    fn write_event(&mut self, time_ns: u64) -> Result<(), Error> {
        let Some(event) = self.events.pop_front() else {
            return Ok(());
        };
        let time_ns = self.file_time(time_ns);
        let failed = "write an event";
        match &mut self.state {
            State::WebM(
                muxer,
                Tracks {
                    events: Some(track), ..
                },
            ) => {
                let cue = TextCue {
                    identifier: &event.kind,
                    ..TextCue::new(&event.text)
                };
                muxer
                    .write_text(*track, time_ns, Some(EVENT_DURATION_NS), &cue)
                    .map_err(Error::failed(failed))
            }
            State::Mp4(muxer) => muxer
                .write_event(time_ns, &event.kind, &event.text)
                .map_err(Error::failed(failed)),
            _ => Ok(()),
        }
    }
}

fn mp4_header(options: &FileWriterOptions, is_live: bool) -> xmf_mp4::MovieHeader {
    let mut video = xmf_mp4::VideoTrack::new(options.codec.to_mp4());
    video.colour = options.colors.to_mp4();
    let mut header = xmf_mp4::MovieHeader::new(video);
    header.audio = options
        .sound
        .as_ref()
        .map(|sound| xmf_mp4::AudioTrack::opus(sound.header.clone()));
    header.events = options.has_events;
    header.tags.clone_from(&options.tags);
    if is_live {
        header.max_fragment_duration_ns = LIVE_FRAGMENT_NS;
    }
    header
}

fn webm_header(
    options: &FileWriterOptions,
    key: Option<&WriterKey>,
    first_picture: &[u8],
) -> Result<(SegmentHeader, Tracks), Error> {
    let mut header = SegmentHeader::new("cadeau-wasm");
    header.date_utc_ns = options.date_utc_ns;
    if options.has_index_first {
        header.cues_room = Some(CUES_ROOM);
        header.has_only_keyframe_cues = true;
    }
    if !options.tags.is_empty() {
        let simple_tags = options.tags.iter().map(|(name, value)| SimpleTag {
            name: name.clone().into_bytes(),
            value: value.clone().into_bytes(),
            ..SimpleTag::default()
        });
        header.tags.push(Tag {
            simple_tags: simple_tags.collect(),
            ..Tag::default()
        });
    }
    header.has_event_list = options.has_events;
    // Media Source needs it.
    header.has_sorted_blocks = options.sound.is_some() || options.has_events;

    let size = Dimensions::new(options.width, options.height);
    let mut video = webm_track(options.codec, size, first_picture, options.colors)
        .ok_or(Error::InvalidArgument("the first picture does not describe its codec"))?;
    if options.has_alpha {
        video.max_block_addition_id = ALPHA_ID;
        if let Some(settings) = video.video_settings_mut() {
            settings.has_alpha = true;
        }
    }
    let sound = options.sound.as_ref().map(sound_track).transpose()?;
    let events = options.has_events.then(|| {
        let mut track = Track::text(TextKind::Metadata);
        track.name = Some(b"Events".to_vec());
        track
    });
    let mut first_uid = options.first_uid..;
    let mut add = |mut track: Track| {
        track.uid = first_uid.next();
        track.encryption = key.map(|key| key.encryption.clone());
        header.add_track(track).map_err(Error::failed("start the file"))
    };
    let tracks = Tracks {
        video: add(video)?,
        sound: sound.map(&mut add).transpose()?,
        events: events.map(&mut add).transpose()?,
    };
    Ok((header, tracks))
}

fn sound_track(sound: &SoundTrack) -> Result<Track, Error> {
    /// What the format asks for Opus.
    const OPUS_PRE_ROLL_NS: u64 = 80_000_000;
    #[allow(clippy::cast_precision_loss)] // Rates are below 2^24.
    let rate = sound.sample_rate as f32;
    let mut track = match sound.codec {
        AudioCodec::Opus => {
            let description = xmf_mp4::AudioTrack::opus(sound.header.clone());
            if description.channels().is_none() {
                return Err(Error::InvalidArgument("the header of Opus is not valid"));
            }
            let mut track = Track::audio(CodecId::Opus, rate, sound.channels);
            track.codec_delay_ns = description.codec_delay_ns();
            track.seek_pre_roll_ns = OPUS_PRE_ROLL_NS;
            track
        }
        AudioCodec::Vorbis => Track::audio(CodecId::Vorbis, rate, sound.channels),
        _ => return Err(Error::Unsupported("this sound cannot be written")),
    };
    track.codec_private = Some(sound.header.clone());
    Ok(track)
}

/// Returns a time that is after the last one, which MP4 needs: a page can give the same time twice. `last_ns` is then this time.
fn later(last_ns: &mut Option<u64>, time_ns: u64) -> u64 {
    let time_ns = last_ns.map_or(time_ns, |last| time_ns.max(last.saturating_add(1)));
    *last_ns = Some(time_ns);
    time_ns
}
