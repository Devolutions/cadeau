use std::collections::BTreeMap;
use std::fs::File;
use std::io;
use std::path::Path;

use xmf_mp4::{Frames, MovieHeader, Recording};
use xmf_webm::{BlockAddition, Packet, Reader, Track, TrackNumber, TrackSettings};

use super::{FileHeader, Loss, Rewrite, RewriteError};
use crate::file::check_is_other;
use crate::{Colors, Container, Error, VideoCodec};

/// Packet of a recording.
pub(crate) enum InputPacket<'a> {
    Video(VideoPacket<'a>),
    /// Sound or text of a WebM file.
    Other(Packet<'a>),
    /// Part that cannot be read. The packets of the video after it may need those that are lost.
    Damage {
        /// Number of packets of the video, if it is known.
        lost_pictures: u64,
    },
}

pub(crate) struct VideoPacket<'a> {
    pub(crate) data: &'a [u8],
    pub(crate) time_ns: u64,
    /// Whether decoding can start here, according to both the file and the stream.
    pub(crate) is_key_frame: bool,
    pub(crate) additions: &'a [BlockAddition],
}

/// The recording. It gives the same packets each time that it is read.
#[derive(Debug)]
pub(crate) struct Input {
    /// The same file as the one of the source.
    file: File,
    source: Source,
    codec: VideoCodec,
}

#[derive(Debug)]
enum Source {
    WebM {
        reader: Box<Reader<File>>,
        video: TrackNumber,
    },
    Mp4(Box<Frames<File>>),
}

impl Input {
    pub(crate) fn open(path: &Path) -> Result<Self, RewriteError> {
        let mut file = File::open(path).map_err(Error::Open)?;
        let container = Container::detect(&mut file)?;
        let copy = file.try_clone().map_err(Error::Open)?;
        let (codec, source) = match container {
            Container::WebM => {
                let reader = Reader::new(file).map_err(Error::Webm)?;
                let (video, codec) = find_video(&reader)?;
                let reader = Box::new(reader);
                (codec, Source::WebM { reader, video })
            }
            Container::Mp4 => {
                let recording = Recording::parse(file).map_err(Error::Mp4)?;
                let codec = match recording.codec() {
                    xmf_mp4::Codec::H264 => VideoCodec::H264,
                    _ => return Err(Error::UnsupportedCodec.into()),
                };
                let mut frames = recording.into_frames();
                frames.set_track_enabled(xmf_mp4::Track::Audio, false);
                frames.set_track_enabled(xmf_mp4::Track::Events, false);
                (codec, Source::Mp4(Box::new(frames)))
            }
        };
        Ok(Self {
            file: copy,
            source,
            codec,
        })
    }

    /// Fails if a path leads to this file. A path without a file is right.
    pub(crate) fn check_is_other(&self, path: &Path) -> Result<(), RewriteError> {
        check_is_other(&self.file, path).or_else(|error| match error.kind() {
            io::ErrorKind::NotFound => Ok(()),
            _ => Err(RewriteError::Create(error)),
        })
    }

    pub(crate) fn codec(&self) -> VideoCodec {
        self.codec
    }

    /// Returns the width and the height that the file tells.
    pub(crate) fn size(&self) -> (u32, u32) {
        match &self.source {
            Source::WebM { reader, video } => match reader.header().track(*video).map(|track| &track.settings) {
                Some(TrackSettings::Video(settings)) => (settings.size.width, settings.size.height),
                _ => (0, 0),
            },
            Source::Mp4(frames) => {
                let size = frames.recording().dimensions();
                (size.width, size.height)
            }
        }
    }

    pub(crate) fn duration_ns(&self) -> Option<u64> {
        match &self.source {
            Source::WebM { reader, .. } => reader.duration_ns(),
            Source::Mp4(frames) => Some(frames.recording().duration_ns()),
        }
    }

    /// Returns the tracks of a WebM file.
    pub(crate) fn tracks(&self) -> BTreeMap<TrackNumber, Track> {
        let Source::WebM { reader, .. } = &self.source else {
            return BTreeMap::new();
        };
        let header = reader.header();
        let numbers = (0..header.tracks.len()).filter_map(|index| header.track_number(index));
        numbers.zip(header.tracks.iter().cloned()).collect()
    }

    /// Returns the header of a copy.
    pub(crate) fn header(&mut self) -> Result<FileHeader, RewriteError> {
        match &mut self.source {
            Source::WebM { reader, .. } => {
                let header = xmf_webm::copy_header(reader).map_err(Error::Webm)?;
                Ok(FileHeader::WebM(Box::new(header)))
            }
            Source::Mp4(frames) => {
                let recording = frames.recording();
                let mut video = xmf_mp4::VideoTrack::new(recording.codec());
                video.size = Some(recording.dimensions());
                video.colour = recording.colour();
                let mut header = MovieHeader::new(video);
                header.tags = recording.tags().to_vec();
                Ok(FileHeader::Mp4(header))
            }
        }
    }

    /// Returns whether the file has a track that copies do not have yet: the sound or the events of an MP4 file.
    pub(crate) fn has_lost_tracks(&self) -> bool {
        match &self.source {
            Source::WebM { .. } => false,
            Source::Mp4(frames) => frames.recording().audio().is_some() || frames.recording().has_events(),
        }
    }

    /// Returns the colors that the file tells.
    pub(crate) fn colors(&self) -> Colors {
        match &self.source {
            Source::WebM { reader, video } => match reader.header().track(*video).map(|track| &track.settings) {
                Some(TrackSettings::Video(settings)) => Colors::from_webm(settings).unwrap_or(Colors::UNKNOWN),
                _ => Colors::UNKNOWN,
            },
            Source::Mp4(frames) => frames.recording().colour().map_or(Colors::UNKNOWN, |colour| {
                Colors::new(colour.matrix_coefficients.into(), colour.is_full_range)
            }),
        }
    }

    /// Fails if encoding the pictures again would lose something that `rewrite` does not accept.
    pub(crate) fn check_can_encode(&self, rewrite: &mut impl Rewrite) -> Result<(), RewriteError> {
        let tracks = self.tracks();
        let mut videos = tracks.values().filter_map(|track| match &track.settings {
            TrackSettings::Video(video) => Some(video),
            _ => None,
        });
        let is_transparent = videos.next().is_some_and(|video| video.has_alpha);
        if videos.next().is_some() && !rewrite.accepts(Loss::OtherVideos) {
            return Err(RewriteError::Unsupported("there are several videos"));
        }
        if is_transparent && !rewrite.accepts(Loss::Transparency) {
            return Err(RewriteError::Unsupported("the pictures are transparent"));
        }
        Ok(())
    }

    /// Gives all the packets, in the order of the file. Damaged parts are left out.
    pub(crate) fn read(
        &mut self,
        mut take: impl FnMut(InputPacket<'_>) -> Result<(), RewriteError>,
    ) -> Result<(), RewriteError> {
        let codec = self.codec;
        match &mut self.source {
            Source::WebM { reader, video } => {
                reader.rewind();
                loop {
                    let packet = match reader.next_frame() {
                        Ok(Some(packet)) => packet,
                        Ok(None) => return Ok(()),
                        Err(xmf_webm::ParseError::Invalid { .. }) => {
                            take(InputPacket::Damage { lost_pictures: 0 })?;
                            continue;
                        }
                        Err(error) => return Err(Error::Webm(error).into()),
                    };
                    let frame = packet.frame;
                    take(if frame.track == *video {
                        InputPacket::Video(VideoPacket {
                            data: frame.data,
                            time_ns: frame.timestamp_ns,
                            is_key_frame: frame.is_keyframe && codec.is_key_frame(frame.data),
                            additions: packet.additions,
                        })
                    } else {
                        InputPacket::Other(packet)
                    })?;
                }
            }
            Source::Mp4(frames) => {
                frames.rewind();
                loop {
                    take(match frames.next_frame() {
                        Ok(Some(frame)) => InputPacket::Video(VideoPacket {
                            data: frame.data,
                            time_ns: frame.timestamp_ns,
                            is_key_frame: frame.is_keyframe && codec.is_key_frame(frame.data),
                            additions: &[],
                        }),
                        Ok(None) => return Ok(()),
                        Err(xmf_mp4::ParseError::Invalid { .. }) => InputPacket::Damage { lost_pictures: 1 },
                        Err(error) => return Err(Error::Mp4(error).into()),
                    })?;
                }
            }
        }
    }
}

/// Returns the first video track, and its codec.
fn find_video(reader: &Reader<File>) -> Result<(TrackNumber, VideoCodec), Error> {
    let header = reader.header();
    let index = header.tracks.iter().position(Track::is_video).ok_or(Error::NoVideo)?;
    let track = header.track_number(index).ok_or(Error::NoVideo)?;
    let codec = VideoCodec::from_webm(&header.tracks[index].codec_id).ok_or(Error::UnsupportedCodec)?;
    Ok((track, codec))
}
