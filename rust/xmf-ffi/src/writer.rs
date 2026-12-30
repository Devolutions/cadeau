//! Writes the encoded frames of a recording.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::mem;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use xmf_opus::StreamHeader;
use xmf_stream::{BipBuffer, BufferWriter};
use xmf_webm::{
    Av1Config, CodecId, Colour, Dimensions, Frame, MuxError, Muxer, SegmentHeader, Tag, TextCue, TextKind, Track,
    TrackNumber, Vp9Config,
};

use crate::audio::SoundPacket;
use crate::codec::Codec;
use crate::events::Event;
use crate::mp4::Mp4Writer;

/// Size of the writes to the file, the same as with the C runtime. Other programs can read the file meanwhile.
const FILE_BLOCK: usize = 4096;

/// Room for the cues at the start of a file. A cue takes 22 to 26 bytes, so this is enough for about 1300 key frames: 3.5
/// hours if there is one every 10 seconds. The muxer leaves some out if there are more.
const CUES_ROOM: usize = 32 * 1024;

/// How long an event lasts. It is only a moment, but programs can ignore a text without a duration.
const EVENT_DURATION_NS: u64 = 1_000_000_000;

/// Where to write a recording.
#[derive(Debug, Clone)]
pub(crate) enum Destination {
    File(PathBuf),
    Buffer(BipBuffer),
}

/// A frame to write.
pub(crate) struct EncodedFrame<'a> {
    pub(crate) data: &'a [u8],
    pub(crate) size: Dimensions,
    pub(crate) timestamp_ns: u64,
    /// When the next frame starts, unless this one is repeated or replaced.
    pub(crate) end_ns: u64,
    pub(crate) is_key_frame: bool,
}

/// What a recording has, besides its frames.
#[derive(Debug, Clone)]
pub(crate) struct WriterConfig {
    pub(crate) codec: Codec,
    /// The header of the packets of sound, if there is a track for them.
    pub(crate) sound: Option<StreamHeader>,
    /// Whether there is a track for the events.
    pub(crate) has_events: bool,
    /// Tags about the whole recording.
    pub(crate) tags: Option<Tag>,
    /// Puts the cues before the frames, except in a buffer, whose start cannot be changed later.
    pub(crate) has_cues_first: bool,
}

/// Writes a recording to a file or to a buffer.
pub(crate) struct RecordingWriter(Output);

enum Output {
    File(Container<BufWriter<File>>, PathBuf),
    Buffer(Container<BufferWriter>),
}

/// The output failed, or cannot have this frame.
#[derive(Debug)]
pub(crate) struct WriteError;

impl From<io::Error> for WriteError {
    fn from(_: io::Error) -> Self {
        Self
    }
}

impl From<MuxError> for WriteError {
    fn from(_: MuxError) -> Self {
        Self
    }
}

impl From<xmf_mp4::MuxError> for WriteError {
    fn from(_: xmf_mp4::MuxError) -> Self {
        Self
    }
}

/// Format of the file, which depends on the codec.
enum Container<W> {
    Webm(WebmWriter<W>),
    Mp4(Mp4Writer<W>),
}

impl<W: Write> Container<W> {
    fn write(&mut self, frame: &EncodedFrame<'_>) -> Result<(), WriteError> {
        match self {
            Self::Webm(writer) => writer.write(frame)?,
            Self::Mp4(writer) => writer.write(frame)?,
        }
        Ok(())
    }

    fn write_sound(&mut self, packet: &SoundPacket) -> Result<(), WriteError> {
        match self {
            Self::Webm(writer) => Ok(writer.write_sound(packet)?),
            Self::Mp4(_) => Err(WriteError),
        }
    }

    fn write_event(&mut self, time_ns: u64, event: &Event) -> Result<(), WriteError> {
        match self {
            Self::Webm(writer) => Ok(writer.write_event(time_ns, event)?),
            Self::Mp4(_) => Err(WriteError),
        }
    }

    fn flush(&mut self) -> Result<(), WriteError> {
        match self {
            Self::Webm(_) => {} // Each frame is written at once.
            Self::Mp4(writer) => writer.flush()?,
        }
        Ok(())
    }

    fn sync(&mut self) -> Result<(), WriteError> {
        match self {
            Self::Webm(writer) => writer.sync()?,
            Self::Mp4(_) => {} // This is only for the events.
        }
        Ok(())
    }

    fn finish(self) -> Result<W, WriteError> {
        Ok(match self {
            Self::Webm(writer) => writer.finish()?,
            Self::Mp4(writer) => writer.finish()?,
        })
    }
}

impl RecordingWriter {
    /// Creates the file, if any. Nothing is written before the first frame.
    pub(crate) fn new(config: WriterConfig, destination: Destination) -> io::Result<Self> {
        Ok(Self(match destination {
            Destination::File(path) => {
                let file = BufWriter::with_capacity(FILE_BLOCK, create(&path)?);
                let container = match config.codec {
                    Codec::H264 => Container::Mp4(Mp4Writer::new(file, xmf_mp4::Muxer::new_seekable, false)),
                    _ => Container::Webm(WebmWriter::new(config, file, Muxer::new_seekable)),
                };
                Output::File(container, path)
            }
            Destination::Buffer(buffer) => {
                let buffer = BufferWriter::new(buffer);
                let config = WriterConfig {
                    has_cues_first: false,
                    ..config
                };
                Output::Buffer(match config.codec {
                    Codec::H264 => Container::Mp4(Mp4Writer::new(buffer, xmf_mp4::Muxer::new_live, true)),
                    _ => Container::Webm(WebmWriter::new(config, buffer, Muxer::new_live)),
                })
            }
        }))
    }

    /// Writes a frame. After an error in the output, all the next frames fail too.
    ///
    /// The header of the file has the size of the first frame.
    pub(crate) fn write(&mut self, frame: &EncodedFrame<'_>) -> Result<(), WriteError> {
        match &mut self.0 {
            Output::File(writer, _) => writer.write(frame),
            Output::Buffer(writer) => writer.write(frame),
        }
    }

    /// Writes a packet of sound. This is only possible after the first frame.
    pub(crate) fn write_sound(&mut self, packet: &SoundPacket) -> Result<(), WriteError> {
        match &mut self.0 {
            Output::File(writer, _) => writer.write_sound(packet),
            Output::Buffer(writer) => writer.write_sound(packet),
        }
    }

    /// Writes an event. This is only possible after the first frame. It is in the output after the next one.
    pub(crate) fn write_event(&mut self, time_ns: u64, event: &Event) -> Result<(), WriteError> {
        match &mut self.0 {
            Output::File(writer, _) => writer.write_event(time_ns, event),
            Output::Buffer(writer) => writer.write_event(time_ns, event),
        }
    }

    /// Gives to the system what is still in the memory of the process, except what the muxer keeps.
    pub(crate) fn sync(&mut self) -> Result<(), WriteError> {
        match &mut self.0 {
            Output::File(writer, _) => writer.sync(),
            Output::Buffer(writer) => writer.sync(),
        }
    }

    /// Writes the frames that wait for the next one.
    pub(crate) fn flush(&mut self) -> Result<(), WriteError> {
        match &mut self.0 {
            Output::File(writer, _) => writer.flush(),
            Output::Buffer(writer) => writer.flush(),
        }
    }

    /// Completes the recording.
    pub(crate) fn finish(self) -> Result<(), WriteError> {
        match self.0 {
            Output::File(writer, _) => {
                writer.finish()?.into_inner().map_err(io::IntoInnerError::into_error)?;
            }
            Output::Buffer(writer) => {
                writer.finish()?;
            }
        }
        Ok(())
    }

    /// Deletes the file, if any.
    pub(crate) fn discard(self) -> io::Result<()> {
        match self.0 {
            Output::File(writer, path) => {
                // Windows cannot delete an open file.
                drop(writer);
                fs::remove_file(path)
            }
            Output::Buffer(_) => Ok(()),
        }
    }
}

/// Writes WebM. The header is only made with the first frame, because some codecs need it for this.
struct WebmWriter<W> {
    config: WriterConfig,
    date_utc_ns: Option<i64>,
    create: fn(W, SegmentHeader) -> Result<Muxer<W>, MuxError>,
    state: State<W>,
}

enum State<W> {
    /// No frame was written.
    Empty(W),
    Started(Box<Muxer<W>>, Tracks),
    /// The first frame failed.
    Failed,
}

#[derive(Clone, Copy)]
struct Tracks {
    video: TrackNumber,
    sound: Option<TrackNumber>,
    events: Option<TrackNumber>,
}

impl<W: Write> WebmWriter<W> {
    fn new(config: WriterConfig, output: W, create: fn(W, SegmentHeader) -> Result<Muxer<W>, MuxError>) -> Self {
        Self {
            config,
            date_utc_ns: date_utc_ns(),
            create,
            state: State::Empty(output),
        }
    }

    fn write(&mut self, frame: &EncodedFrame<'_>) -> Result<(), MuxError> {
        self.state = match mem::replace(&mut self.state, State::Failed) {
            State::Empty(output) => {
                let mut header = SegmentHeader::new("xmf");
                header.date_utc_ns = self.date_utc_ns;
                if self.config.has_cues_first {
                    header.cues_room = Some(CUES_ROOM);
                    header.has_only_keyframe_cues = true;
                }
                // They are before the first frame, so that a recording that is cut short has them.
                header.tags.extend(self.config.tags.take());
                // Media Source needs it.
                header.has_sorted_blocks = self.config.sound.is_some() || self.config.has_events;
                let tracks = Tracks {
                    video: header.add_track(self.track(frame)?)?,
                    sound: match &self.config.sound {
                        Some(sound) => Some(header.add_track(sound_track(sound))?),
                        None => None,
                    },
                    events: if self.config.has_events {
                        Some(header.add_track(event_track())?)
                    } else {
                        None
                    },
                };
                State::Started(Box::new((self.create)(output, header)?), tracks)
            }
            state => state,
        };
        let State::Started(muxer, tracks) = &mut self.state else {
            return Err(MuxError::AlreadyFailed);
        };
        muxer.write_frame(Frame {
            track: tracks.video,
            timestamp_ns: frame.timestamp_ns,
            is_keyframe: frame.is_key_frame,
            discard_padding_ns: None,
            data: frame.data,
        })
    }

    fn write_sound(&mut self, packet: &SoundPacket) -> Result<(), MuxError> {
        let State::Started(muxer, Tracks { sound: Some(track), .. }) = &mut self.state else {
            return Err(MuxError::NoFrames);
        };
        muxer.write_frame(Frame {
            track: *track,
            timestamp_ns: packet.timestamp_ns,
            is_keyframe: true,
            discard_padding_ns: packet.discard_padding_ns,
            data: &packet.data,
        })
    }

    fn write_event(&mut self, time_ns: u64, event: &Event) -> Result<(), MuxError> {
        let State::Started(
            muxer,
            Tracks {
                events: Some(track), ..
            },
        ) = &mut self.state
        else {
            return Err(MuxError::NoFrames);
        };
        let cue = TextCue {
            identifier: event.kind(),
            ..TextCue::new(event.text())
        };
        muxer.write_text(*track, time_ns, Some(EVENT_DURATION_NS), &cue)
    }

    fn sync(&mut self) -> io::Result<()> {
        match &mut self.state {
            State::Started(muxer, _) => muxer.get_mut().flush(),
            State::Empty(_) | State::Failed => Ok(()),
        }
    }

    fn track(&self, first: &EncodedFrame<'_>) -> Result<Track, MuxError> {
        let mut track = match self.config.codec {
            Codec::Vp8 => Track::video(CodecId::Vp8, first.size),
            Codec::Vp9 => match Vp9Config::from_packet(first.data) {
                Some(config) => Track::vp9(&config),
                None => Track::video(CodecId::Vp9, first.size),
            },
            Codec::Av1 => {
                let config = Av1Config::from_packet(first.data);
                Track::av1(&config.ok_or(MuxError::InvalidFrame("no sequence header"))?)
            }
            Codec::H264 => return Err(MuxError::InvalidHeader("H.264 is in MP4 files")),
        };
        if let Some(video) = track.video_settings_mut() {
            video.colour = Some(Colour::full_range_bt709());
        }
        Ok(track)
    }

    /// Returns the output, which is complete.
    fn finish(self) -> Result<W, MuxError> {
        match self.state {
            State::Empty(_) => Err(MuxError::NoFrames),
            State::Started(muxer, _) => muxer.finalize(),
            State::Failed => Err(MuxError::AlreadyFailed),
        }
    }
}

fn sound_track(sound: &StreamHeader) -> Track {
    let channels = match sound.channels {
        xmf_opus::Channels::Mono => 1,
        xmf_opus::Channels::Stereo => 2,
    };
    let mut track = Track::audio(CodecId::Opus, 48_000.0, channels);
    track.codec_private = Some(sound.to_bytes().to_vec());
    track.codec_delay_ns = sound.codec_delay_ns();
    track.seek_pre_roll_ns = StreamHeader::SEEK_PRE_ROLL_NS;
    track
}

fn event_track() -> Track {
    let mut track = Track::text(TextKind::Metadata);
    track.name = Some(b"Events".to_vec());
    track
}

/// Creates a file that other programs can read, but not change, while it is open.
pub(crate) fn create(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(windows)]
    {
        const FILE_SHARE_READ: u32 = 1;
        std::os::windows::fs::OpenOptionsExt::share_mode(&mut options, FILE_SHARE_READ);
    }
    options.open(path)
}

/// Returns the date, in nanoseconds since the start of 2001.
pub(crate) fn date_utc_ns() -> Option<i64> {
    const START_OF_2001: i64 = 978_307_200;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
    let seconds = i64::try_from(now.as_secs()).ok()?;
    (seconds - START_OF_2001).checked_mul(1_000_000_000)
}
