use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

use xmf_mp4::{DecoderConfig, Frames, Recording};
use xmf_webm::{FrameCipher, Reader, TrackSettings};

use crate::source::InputFile;
use crate::{Colors, Error, FileSource, VideoCodec};

/// Start of the files that have the same structure as WebM.
const EBML_MAGIC: [u8; 4] = [0x1A, 0x45, 0xDF, 0xA3];

/// Names of the first part of an MP4 file, after its size. Only old files of QuickTime have another one than the first.
const MP4_MAGIC: [&[u8; 4]; 6] = [b"ftyp", b"moov", b"mdat", b"wide", b"free", b"skip"];

/// Number of bytes that tell the format.
const START_LEN: usize = 8;

/// Format of a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Container {
    /// WebM. When a file is read, it can also be any other file with the structure of Matroska.
    WebM,
    /// MP4.
    Mp4,
    /// Matroska, for a new file. [`detect`](Self::detect) does not tell it apart from WebM.
    Matroska,
}

impl Container {
    /// Reads the start of a file to know its format. The position then is the start of the file.
    ///
    /// # Errors
    ///
    /// Fails with [`Error::Read`], [`Error::TooShort`] or [`Error::UnknownFormat`].
    pub fn detect(input: &mut (impl Read + Seek)) -> Result<Self, Error> {
        let start = read_start(input).map_err(Error::Read)?;
        if start.starts_with(&EBML_MAGIC) {
            Ok(Self::WebM)
        } else if start.len() == START_LEN && MP4_MAGIC.iter().any(|name| start.ends_with(*name)) {
            Ok(Self::Mp4)
        } else if start.len() < START_LEN {
            Err(Error::TooShort)
        } else {
            Err(Error::UnknownFormat)
        }
    }
}

/// Returns the first [`START_LEN`] bytes, or less if the file is shorter, and goes back to the start.
fn read_start(input: &mut (impl Read + Seek)) -> io::Result<Vec<u8>> {
    let mut start = Vec::new();
    input.seek(SeekFrom::Start(0))?;
    input.by_ref().take(START_LEN as u64).read_to_end(&mut start)?;
    input.seek(SeekFrom::Start(0))?;
    Ok(start)
}

/// What is known of the video before it is decoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct VideoTrack {
    /// Codec of the packets.
    pub codec: VideoCodec,
    /// Width and height at which to show the pictures, if it is not their own size.
    pub display_size: Option<(u32, u32)>,
    /// Colors that the file tells. The stream can tell others.
    pub colors: Colors,
}

/// Encoded picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct VideoPacket<'a> {
    /// Data for the decoder.
    pub data: &'a [u8],
    /// Time from the start of the file, in nanoseconds.
    pub time_ns: u64,
    /// Whether decoding can start here, according to the file.
    pub is_key_frame: bool,
}

/// Gives the packets of the first video track of a WebM or MP4 file.
#[derive(Debug)]
pub struct VideoFile {
    /// The same file as the one of the source.
    file: InputFile,
    source: Source,
    track: VideoTrack,
    key_id: Option<Vec<u8>>,
    /// For H.264 in a Matroska file, which does not have start codes.
    h264: Option<DecoderConfig>,
    /// The last packet with start codes.
    unpacked: Vec<u8>,
}

#[derive(Debug)]
pub(crate) enum Source {
    WebM(Box<Reader<InputFile>>),
    Mp4(Box<Frames<InputFile>>),
}

impl VideoFile {
    /// Opens a file, from its path or a [`FileSource`]. Its content tells its format, not its name.
    ///
    /// # Errors
    ///
    /// Fails when the file cannot be read, when it has no video, when the codec of the video is not supported, and when the video
    /// is encrypted: see [`open_with_cipher`](Self::open_with_cipher).
    pub fn open(source: impl Into<FileSource>) -> Result<Self, Error> {
        Self::open_prepared(&source.into(), |_, _| {})
    }

    /// Opens a file whose video is encrypted, with its key. The key is not used if the video is not encrypted, which
    /// [`key_id`](Self::key_id) tells.
    ///
    /// # Errors
    ///
    /// Fails in the other cases of [`open`](Self::open). A wrong key only gives an error with the first packet, since nothing
    /// before it tells whether a key is right.
    pub fn open_with_cipher(
        source: impl Into<FileSource>,
        cipher: impl FrameCipher + Send + Sync + 'static,
    ) -> Result<Self, Error> {
        Self::open_prepared(&source.into(), |reader, key_id| reader.add_cipher(key_id, cipher))
    }

    /// `add_key` gets the ID of the key when the video of a WebM file is encrypted.
    fn open_prepared(source: &FileSource, add_key: impl FnOnce(&mut Reader<InputFile>, &[u8])) -> Result<Self, Error> {
        let mut file = source.open().map_err(Error::Open)?;
        let container = Container::detect(&mut file)?;
        let copy = file.try_clone().map_err(Error::Open)?;
        match container {
            Container::WebM | Container::Matroska => Self::from_webm(file, copy, add_key),
            Container::Mp4 => Self::from_mp4(file, copy),
        }
    }

    fn from_webm(
        file: InputFile,
        copy: InputFile,
        add_key: impl FnOnce(&mut Reader<InputFile>, &[u8]),
    ) -> Result<Self, Error> {
        let mut reader = Reader::new(file)?;
        let mut tracks = reader.header().tracks.iter();
        let first = tracks.find(|track| matches!(track.settings, TrackSettings::Video(_)));
        let encryption = first.and_then(|track| track.encryption.as_ref());
        let key_id = encryption.map(|encryption| encryption.key_id.clone());
        if let Some(key_id) = &key_id {
            add_key(&mut reader, key_id);
        }
        let mut video = None;
        let mut h264 = None;
        for index in 0..reader.header().tracks.len() {
            let header = reader.header();
            let Some(number) = header.track_number(index) else {
                continue;
            };
            let track = &header.tracks[index];
            match &track.settings {
                // The first one is also the one that the reader uses to seek.
                TrackSettings::Video(settings) if video.is_none() => {
                    if let Some(encoding) = reader.track_encoding(number) {
                        return Err(xmf_webm::ParseError::Encoded {
                            track: number,
                            encoding,
                        }
                        .into());
                    }
                    let codec = VideoCodec::from_matroska(&track.codec_id).ok_or(Error::UnsupportedCodec)?;
                    if codec == VideoCodec::H264 {
                        let config = track.codec_private.as_deref().and_then(DecoderConfig::parse);
                        h264 = Some(config.ok_or(Error::UnsupportedCodec)?);
                    }
                    video = Some(VideoTrack {
                        codec,
                        display_size: settings.display_size.map(|size| (size.width, size.height)),
                        colors: Colors::from_webm(settings).unwrap_or(Colors::UNKNOWN),
                    });
                }
                _ => reader.set_track_enabled(number, false),
            }
        }
        Ok(Self {
            file: copy,
            track: video.ok_or(Error::NoVideo)?,
            source: Source::WebM(Box::new(reader)),
            key_id,
            h264,
            unpacked: Vec::new(),
        })
    }

    fn from_mp4(file: InputFile, copy: InputFile) -> Result<Self, Error> {
        let recording = Recording::parse(file)?;
        let colors = recording.colour().map_or(Colors::UNKNOWN, |colour| {
            Colors::new(colour.matrix_coefficients.into(), colour.is_full_range)
        });
        let track = VideoTrack {
            codec: VideoCodec::from_mp4(recording.codec()).ok_or(Error::UnsupportedCodec)?,
            display_size: None,
            colors,
        };
        let mut frames = recording.into_frames();
        frames.set_track_enabled(xmf_mp4::Track::Audio, false);
        frames.set_track_enabled(xmf_mp4::Track::Events, false);
        Ok(Self {
            file: copy,
            track,
            source: Source::Mp4(Box::new(frames)),
            key_id: None,
            h264: None,
            unpacked: Vec::new(),
        })
    }

    /// Checks a path before a new file is written there.
    ///
    /// # Errors
    ///
    /// Fails with [`Error::Open`] if the path leads to this file, since creating it again would erase it, or if it cannot be
    /// written. A path without a file is right. For a [reader](FileSource::from_reader), nothing can be told, and any path is right.
    pub fn check_is_other(&self, path: impl AsRef<Path>) -> Result<(), Error> {
        self.file
            .check_is_other(path.as_ref())
            .or_else(|error| match error.kind() {
                io::ErrorKind::NotFound => Ok(()),
                _ => Err(Error::Open(error)),
            })
    }

    pub(crate) fn source(&self) -> &Source {
        &self.source
    }

    /// Returns what the file tells about its video.
    #[must_use]
    pub fn track(&self) -> VideoTrack {
        self.track
    }

    /// Returns the ID of the key of the video, or `None` if the video is not encrypted.
    #[must_use]
    pub fn key_id(&self) -> Option<&[u8]> {
        self.key_id.as_deref()
    }

    /// Returns the duration, or `None` if the file does not tell it.
    #[must_use]
    pub fn duration_ns(&self) -> Option<u64> {
        match &self.source {
            Source::WebM(reader) => reader.duration_ns(),
            Source::Mp4(frames) => Some(frames.recording().duration_ns()),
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
            Source::WebM(reader) => Ok(reader.seek(time_ns)?),
            Source::Mp4(frames) => Ok(frames.seek(time_ns)),
        }
    }

    /// Returns what is different for two key frames, when [`seek`](Self::seek) has just moved to them.
    pub(crate) fn key_frame_position(&self) -> u64 {
        match &self.source {
            Source::WebM(reader) => reader.position(),
            // For a time, this always finds the same one.
            Source::Mp4(_) => 0,
        }
    }

    /// Returns the next packet, or `None` at the end of the file.
    ///
    /// # Errors
    ///
    /// Fails when the file is damaged or cannot be read.
    pub fn next_packet(&mut self) -> Result<Option<VideoPacket<'_>>, Error> {
        Ok(match &mut self.source {
            Source::WebM(reader) => {
                let position = reader.position();
                let Some(packet) = reader.next_frame()? else {
                    return Ok(None);
                };
                let frame = packet.frame;
                let data = match &self.h264 {
                    Some(config) => {
                        let result = config.unpack(frame.data, frame.is_keyframe, &mut self.unpacked);
                        result.ok_or(xmf_webm::ParseError::Invalid {
                            offset: position,
                            reason: "the units of the H.264 frame do not fit in it",
                        })?;
                        &self.unpacked
                    }
                    None => frame.data,
                };
                Some(VideoPacket {
                    data,
                    time_ns: frame.timestamp_ns,
                    is_key_frame: frame.is_keyframe,
                })
            }
            Source::Mp4(frames) => frames.next_frame()?.map(|frame| VideoPacket {
                data: frame.data,
                time_ns: frame.timestamp_ns,
                is_key_frame: frame.is_keyframe,
            }),
        })
    }
}
