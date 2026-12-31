//! Reads the video of a file, whatever its container is.

use core::ffi::c_int;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

use xmf_mp4::{Codec, Frames, Recording};
use xmf_webm::{CodecId, Reader, TrackSettings};

use crate::webm_types::{
    ERROR_ENCODED, ERROR_INCOMPLETE_FILE, ERROR_INVALID_FILE, ERROR_NO_VIDEO, ERROR_OPEN, ERROR_READ,
};
use crate::{decode_error, mp4_reader, webm_reader};

/// Start of the files that have the same structure as WebM.
const EBML_MAGIC: [u8; 4] = [0x1A, 0x45, 0xDF, 0xA3];

/// Name of the first part of an MP4 file, after its size.
const MP4_MAGIC: [u8; 4] = *b"ftyp";

/// Number of bytes that tell the format.
const START_LEN: usize = 8;

/// What is known of the video before it is decoded.
#[derive(Debug, Clone, Copy)]
pub(crate) struct VideoTrack {
    /// Value of `XmfVideoCodec`.
    pub(crate) codec: u32,
    /// Size at which to show the pictures, if it is not their own.
    pub(crate) display_size: Option<(u32, u32)>,
    /// Matrix and range of the colors, as in `XmfWebMTrackInfo`.
    pub(crate) colors: (u32, u32),
}

/// Encoded picture.
#[derive(Debug, Clone, Copy)]
pub(crate) struct VideoPacket<'a> {
    pub(crate) data: &'a [u8],
    pub(crate) time_ns: u64,
}

/// Gives the packets of the first video track of a file.
#[derive(Debug)]
pub(crate) struct VideoFile {
    /// The same file as the one of the source.
    file: File,
    source: Source,
    track: VideoTrack,
}

#[derive(Debug)]
enum Source {
    Webm(Box<Reader<File>>),
    Mp4(Box<Frames<File>>),
}

impl VideoFile {
    /// Opens a WebM or MP4 file. Its content tells which one it is.
    ///
    /// The errors of all the functions are those of `XmfWebMError`, and this one can also have those of `XmfDecodeError`.
    pub(crate) fn open(path: &Path) -> Result<Self, c_int> {
        let mut file = File::open(path).map_err(|_| ERROR_OPEN)?;
        let start = read_start(&mut file).map_err(|_| ERROR_READ)?;
        let copy = file.try_clone().map_err(|_| ERROR_OPEN)?;
        if start.starts_with(&EBML_MAGIC) {
            Self::from_webm(file, copy)
        } else if start.ends_with(&MP4_MAGIC) {
            Self::from_mp4(file, copy)
        } else if start.len() < START_LEN {
            Err(ERROR_INCOMPLETE_FILE)
        } else {
            Err(ERROR_INVALID_FILE)
        }
    }

    fn from_webm(file: File, copy: File) -> Result<Self, c_int> {
        let mut reader = Reader::new(file).map_err(|error| webm_reader::to_code(&error))?;
        let mut video = None;
        for index in 0..reader.header().tracks.len() {
            let header = reader.header();
            let Some(number) = header.track_number(index) else {
                continue;
            };
            let track = &header.tracks[index];
            match &track.settings {
                // The first one is also the one that the reader uses to seek.
                TrackSettings::Video(settings) if video.is_none() => {
                    if reader.track_encoding(number).is_some() {
                        return Err(ERROR_ENCODED);
                    }
                    video = Some(VideoTrack {
                        codec: match track.codec_id {
                            CodecId::Vp8 => 1,
                            CodecId::Vp9 => 2,
                            CodecId::Av1 => 3,
                            _ => return Err(decode_error::ERROR_UNSUPPORTED),
                        },
                        display_size: settings.display_size.map(|size| (size.width, size.height)),
                        colors: webm_reader::matrix_and_range(settings),
                    });
                }
                _ => reader.set_track_enabled(number, false),
            }
        }
        Ok(Self {
            file: copy,
            track: video.ok_or(ERROR_NO_VIDEO)?,
            source: Source::Webm(Box::new(reader)),
        })
    }

    fn from_mp4(file: File, copy: File) -> Result<Self, c_int> {
        let recording = Recording::parse(file).map_err(|error| mp4_reader::to_code(&error))?;
        let track = VideoTrack {
            codec: match recording.codec() {
                Codec::H264 => 10,
                _ => return Err(decode_error::ERROR_UNSUPPORTED),
            },
            display_size: None,
            colors: recording.colour().map_or((0, 0), |colour| {
                let range = if colour.is_full_range { 2 } else { 1 };
                (colour.matrix_coefficients.into(), range)
            }),
        };
        Ok(Self {
            file: copy,
            track,
            source: Source::Mp4(Box::new(recording.into_frames())),
        })
    }

    /// Fails if a path leads to this file, since creating it again would erase it, or if it cannot be written.
    pub(crate) fn check_is_other(&self, path: &Path) -> Result<(), c_int> {
        check_is_other(&self.file, path).or_else(|error| match error.kind() {
            io::ErrorKind::NotFound => Ok(()),
            _ => Err(ERROR_OPEN),
        })
    }

    pub(crate) fn track(&self) -> VideoTrack {
        self.track
    }

    /// Returns `None` if the file does not tell it.
    pub(crate) fn duration_ns(&self) -> Option<u64> {
        match &self.source {
            Source::Webm(reader) => reader.duration_ns(),
            Source::Mp4(frames) => Some(frames.recording().duration_ns()),
        }
    }

    /// Moves to the last key frame at or before a time, or else to the first one, and returns its time.
    pub(crate) fn seek(&mut self, time_ns: u64) -> Result<Option<u64>, c_int> {
        match &mut self.source {
            Source::Webm(reader) => reader.seek(time_ns).map_err(|error| webm_reader::to_code(&error)),
            Source::Mp4(frames) => Ok(frames.seek(time_ns)),
        }
    }

    /// Returns the next packet, or `None` at the end of the file.
    pub(crate) fn next_packet(&mut self) -> Result<Option<VideoPacket<'_>>, c_int> {
        Ok(match &mut self.source {
            Source::Webm(reader) => {
                let packet = reader.next_frame().map_err(|error| webm_reader::to_code(&error))?;
                packet.map(|packet| VideoPacket {
                    data: packet.frame.data,
                    time_ns: packet.frame.timestamp_ns,
                })
            }
            Source::Mp4(frames) => {
                let frame = frames.next_frame().map_err(|error| mp4_reader::to_code(&error))?;
                frame.map(|frame| VideoPacket {
                    data: frame.data,
                    time_ns: frame.timestamp_ns,
                })
            }
        })
    }
}

/// Returns the first [`START_LEN`] bytes, or less if the file is shorter. The position does not change.
fn read_start(file: &mut File) -> io::Result<Vec<u8>> {
    let mut start = Vec::new();
    file.take(START_LEN as u64).read_to_end(&mut start)?;
    file.seek(SeekFrom::Start(0))?;
    Ok(start)
}

#[cfg(windows)]
fn check_is_other(_: &File, path: &Path) -> io::Result<()> {
    // Without sharing, this fails for a file that is open somewhere for reading, as this one is. It changes nothing.
    let mut options = File::options();
    std::os::windows::fs::OpenOptionsExt::share_mode(&mut options, 0);
    options.write(true).open(path).map(drop)
}

#[cfg(unix)]
fn check_is_other(file: &File, path: &Path) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;

    let (this, other) = (file.metadata()?, std::fs::metadata(path)?);
    if (this.dev(), this.ino()) == (other.dev(), other.ino()) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(())
}
