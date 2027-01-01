//! Writes the encoded frames of a recording.

use core::num::NonZeroU32;
use std::io::{self, Seek, Write};
use std::mem;

use xmf_media::{webm_track, Colors};
use xmf_webm::{Dimensions, Frame, MuxError, Muxer, SegmentHeader, TextCue, TextKind, Track, TrackNumber};

use crate::audio::SoundPacket;
use crate::codec::Codec;
use crate::events::Event;
use crate::keys::{FileKey, Signer};
use crate::mp4::Mp4Writer;
use crate::tags;

/// Room for the cues at the start of a file. A cue takes 22 to 26 bytes, so this is enough for about 1300 key frames: 3.5
/// hours if there is one every 10 seconds. The muxer leaves some out if there are more.
const CUES_ROOM: usize = 32 * 1024;

/// How long an event lasts. It is only a moment, but programs can ignore a text without a duration.
const EVENT_DURATION_NS: u64 = 1_000_000_000;

/// Where to write a recording.
#[derive(Debug)]
pub enum Destination<F, S> {
    /// An empty file, whose start changes at the end.
    File(F),
    /// A live stream, whose start is never changed.
    Stream(S),
}

/// A frame to write.
pub struct EncodedFrame<'a> {
    pub data: &'a [u8],
    pub size: Dimensions,
    pub timestamp_ns: u64,
    /// When the next frame starts, unless this one is repeated or replaced.
    pub end_ns: u64,
    pub is_key_frame: bool,
}

/// What a recording has, besides its frames.
#[derive(Debug)]
pub struct WriterConfig {
    pub codec: Codec,
    /// The track for the packets of sound, if there is one.
    pub sound: Option<Box<Track>>,
    /// Whether there is a track for the events.
    pub has_events: bool,
    /// Names and values about the whole recording. Each name is there once.
    pub tags: Vec<(String, String)>,
    /// Encrypts the picture, the sound and the events.
    pub encryption: Option<FileKey>,
    /// Signs all of it.
    pub signing_key: Option<Signer>,
    /// Puts the cues before the frames, except in a stream, whose start cannot be changed later.
    pub has_cues_first: bool,
    /// Date of the recording, in nanoseconds since the start of 2001.
    pub date_utc_ns: Option<i64>,
    /// Number of the first track of a WebM file, which should be another one in each file. The next tracks follow. The default is a
    /// random number, but the ones of Rust are not in a browser.
    pub first_track_uid: Option<NonZeroU32>,
}

/// Writes a recording to a file or to a stream.
pub struct RecordingWriter<F, S> {
    output: Output<F, S>,
    /// Why the output cannot have more, if it failed.
    error: Option<RecordingError>,
}

enum Output<F, S> {
    File(Container<F>),
    Stream(Container<S>),
}

/// Why a recording is over before its end. The values are those of `XmfRecorderError` in the C headers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum RecordingError {
    DiskFull = 1,
    Write = 2,
    FileLimit = 3,
}

impl From<&io::Error> for RecordingError {
    #[allow(clippy::incompatible_msrv)] // `clippy.toml` has the version of the other crates.
    fn from(error: &io::Error) -> Self {
        /// `ErrorKind::QuotaExceeded` needs a newer Rust.
        const QUOTA_EXCEEDED: i32 = if cfg!(windows) {
            1295 // ERROR_DISK_QUOTA_EXCEEDED
        } else if cfg!(any(target_os = "linux", target_os = "android")) {
            122 // EDQUOT
        } else {
            69 // The one of the systems of Apple.
        };
        match error.kind() {
            io::ErrorKind::StorageFull => Self::DiskFull,
            io::ErrorKind::FileTooLarge => Self::FileLimit,
            _ if error.raw_os_error() == Some(QUOTA_EXCEEDED) => Self::DiskFull,
            _ => Self::Write,
        }
    }
}

/// Why something was not written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteError {
    /// The output cannot have more.
    Failed(RecordingError),
    /// The output cannot have this frame, but can have the next ones.
    Refused,
}

impl From<io::Error> for WriteError {
    fn from(error: io::Error) -> Self {
        Self::Failed(RecordingError::from(&error))
    }
}

impl From<MuxError> for WriteError {
    fn from(error: MuxError) -> Self {
        match error {
            MuxError::Io(error) => error.into(),
            // A header does not change later. This is also the error of a file that has a key, but nothing to encrypt with.
            MuxError::AlreadyFailed | MuxError::InvalidHeader(_) => Self::Failed(RecordingError::Write),
            _ => Self::Refused,
        }
    }
}

impl From<xmf_mp4::MuxError> for WriteError {
    fn from(error: xmf_mp4::MuxError) -> Self {
        match error {
            xmf_mp4::MuxError::Io(error) => error.into(),
            xmf_mp4::MuxError::TooManyFrames => Self::Failed(RecordingError::FileLimit),
            xmf_mp4::MuxError::AlreadyFailed => Self::Failed(RecordingError::Write),
            _ => Self::Refused,
        }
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
            Self::Mp4(writer) => Ok(writer.write_sound(packet)?),
        }
    }

    fn write_event(&mut self, time_ns: u64, event: &Event) -> Result<(), WriteError> {
        match self {
            Self::Webm(writer) => Ok(writer.write_event(time_ns, event)?),
            Self::Mp4(writer) => Ok(writer.write_event(time_ns, event)?),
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
            Self::Mp4(writer) => writer.sync()?,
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

impl<F: Write + Seek, S: Write> RecordingWriter<F, S> {
    /// Nothing is written before the first frame.
    pub fn new(config: WriterConfig, destination: Destination<F, S>) -> Self {
        let output = match destination {
            Destination::File(file) => Output::File(match config.codec {
                Codec::H264 => Container::Mp4(Mp4Writer::new(config, file, xmf_mp4::Muxer::new_seekable, false)),
                _ => Container::Webm(WebmWriter::new(config, file, Muxer::new_seekable)),
            }),
            Destination::Stream(stream) => {
                let config = WriterConfig {
                    has_cues_first: false,
                    ..config
                };
                Output::Stream(match config.codec {
                    Codec::H264 => Container::Mp4(Mp4Writer::new(config, stream, xmf_mp4::Muxer::new_live, true)),
                    _ => Container::Webm(WebmWriter::new(config, stream, Muxer::new_live)),
                })
            }
        };
        Self { output, error: None }
    }

    /// Returns why the output cannot have more, if it failed. The first error stays, since the next ones come from it.
    pub fn error(&self) -> Option<RecordingError> {
        self.error
    }

    fn keep_error(&mut self, result: Result<(), WriteError>) -> Result<(), WriteError> {
        if let Err(WriteError::Failed(error)) = result {
            self.error.get_or_insert(error);
        }
        result
    }

    /// Writes a frame. After an error in the output, all the next frames fail too.
    ///
    /// The header of the file has the size of the first frame.
    pub fn write(&mut self, frame: &EncodedFrame<'_>) -> Result<(), WriteError> {
        let result = match &mut self.output {
            Output::File(writer) => writer.write(frame),
            Output::Stream(writer) => writer.write(frame),
        };
        self.keep_error(result)
    }

    /// Writes a packet of sound. This is only possible after the first frame.
    pub(crate) fn write_sound(&mut self, packet: &SoundPacket) -> Result<(), WriteError> {
        let result = match &mut self.output {
            Output::File(writer) => writer.write_sound(packet),
            Output::Stream(writer) => writer.write_sound(packet),
        };
        self.keep_error(result)
    }

    /// Writes an event. This is only possible after the first frame. It is in the output after the next one.
    pub fn write_event(&mut self, time_ns: u64, event: &Event) -> Result<(), WriteError> {
        let result = match &mut self.output {
            Output::File(writer) => writer.write_event(time_ns, event),
            Output::Stream(writer) => writer.write_event(time_ns, event),
        };
        self.keep_error(result)
    }

    /// Gives to the system what is still in the memory of the process, except what the muxer keeps.
    pub fn sync(&mut self) -> Result<(), WriteError> {
        let result = match &mut self.output {
            Output::File(writer) => writer.sync(),
            Output::Stream(writer) => writer.sync(),
        };
        self.keep_error(result)
    }

    /// Writes the frames that wait for the next one.
    pub fn flush(&mut self) -> Result<(), WriteError> {
        let result = match &mut self.output {
            Output::File(writer) => writer.flush(),
            Output::Stream(writer) => writer.flush(),
        };
        self.keep_error(result)
    }

    /// Shows the last frame until this time, if it ends before. Only MP4 files have this.
    pub(crate) fn extend_until(&mut self, end_ns: u64) {
        match &mut self.output {
            Output::File(Container::Mp4(writer)) => writer.extend_until(end_ns),
            Output::Stream(Container::Mp4(writer)) => writer.extend_until(end_ns),
            Output::File(Container::Webm(_)) | Output::Stream(Container::Webm(_)) => {}
        }
    }

    /// Completes the recording, and returns its output.
    pub fn finish(self) -> Result<Destination<F, S>, WriteError> {
        Ok(match self.output {
            Output::File(writer) => {
                let mut file = writer.finish()?;
                file.flush()?;
                Destination::File(file)
            }
            Output::Stream(writer) => Destination::Stream(writer.finish()?),
        })
    }
}

/// Writes WebM. The header is only made with the first frame, because some codecs need it for this.
struct WebmWriter<W> {
    config: WriterConfig,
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
            create,
            state: State::Empty(output),
        }
    }

    fn write(&mut self, frame: &EncodedFrame<'_>) -> Result<(), MuxError> {
        self.state = match mem::replace(&mut self.state, State::Failed) {
            State::Empty(output) => {
                let mut header = SegmentHeader::new("xmf");
                header.date_utc_ns = self.config.date_utc_ns;
                if self.config.has_cues_first {
                    header.cues_room = Some(CUES_ROOM);
                    header.has_only_keyframe_cues = true;
                }
                // They are before the first frame, so that a recording that is cut short has them.
                header.tags.extend(tags::to_webm(&self.config.tags));
                // Media Source needs it.
                header.has_event_list = self.config.has_events;
                header.has_sorted_blocks = self.config.sound.is_some() || self.config.has_events;
                let tracks = Tracks {
                    video: header.add_track(self.track(frame)?)?,
                    sound: match &self.config.sound {
                        Some(sound) => Some(header.add_track((**sound).clone())?),
                        None => None,
                    },
                    events: if self.config.has_events {
                        Some(header.add_track(event_track())?)
                    } else {
                        None
                    },
                };
                let encryption = self.config.encryption.take();
                for track in &mut header.tracks {
                    track.encryption = encryption.as_ref().map(|key| key.encryption.clone());
                }
                let signing_key = self.config.signing_key.take();
                if signing_key.is_some() {
                    // After the encryption: anyone must be able to check the file.
                    header.add_track(Track::signatures())?;
                }
                if let Some(first) = self.config.first_track_uid {
                    for (track, uid) in header.tracks.iter_mut().zip(u64::from(first.get())..) {
                        track.uid = Some(uid);
                    }
                }
                let mut muxer = (self.create)(output, header)?;
                if let Some(key) = encryption {
                    muxer.set_cipher(key.cipher, key.first_iv)?;
                }
                if let Some(key) = signing_key {
                    muxer.set_signer(key)?;
                }
                State::Started(Box::new(muxer), tracks)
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
        let track = webm_track(self.config.codec.video(), first.size, first.data, Colors::SCREEN);
        track.ok_or(MuxError::InvalidFrame("no track for this codec"))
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

fn event_track() -> Track {
    let mut track = Track::text(TextKind::Metadata);
    track.name = Some(b"Events".to_vec());
    track
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_errors_of_the_output_stop_a_recording() {
        let failed = |error| WriteError::Failed(error);
        let limit = xmf_mp4::MuxError::TooManyFrames;
        assert_eq!(WriteError::from(limit), failed(RecordingError::FileLimit));
        let too_large = MuxError::Io(io::ErrorKind::FileTooLarge.into());
        assert_eq!(WriteError::from(too_large), failed(RecordingError::FileLimit));
        let full = MuxError::Io(io::ErrorKind::StorageFull.into());
        assert_eq!(WriteError::from(full), failed(RecordingError::DiskFull));
        let quota = if cfg!(windows) { 1295 } else { 122 };
        if cfg!(any(windows, target_os = "linux")) {
            let error = io::Error::from_raw_os_error(quota);
            assert_eq!(WriteError::from(error), failed(RecordingError::DiskFull));
        }
        assert_eq!(WriteError::from(MuxError::AlreadyFailed), failed(RecordingError::Write));
        let no_cipher = MuxError::InvalidHeader("a track is encrypted, but there is no cipher");
        assert_eq!(WriteError::from(no_cipher), failed(RecordingError::Write));
        assert_eq!(WriteError::from(MuxError::InvalidFrame("empty")), WriteError::Refused);
        let late = xmf_mp4::MuxError::TimestampOutOfRange;
        assert_eq!(WriteError::from(late), WriteError::Refused);
    }
}
