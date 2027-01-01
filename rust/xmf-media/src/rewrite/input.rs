use std::collections::BTreeMap;
use std::io;
use std::path::Path;

use xmf_mp4::{Frames, MovieHeader, Recording};
use xmf_webm::{
    BlockAddition, CodecId, Dimensions, FrameCipher, Packet, Reader, SegmentHeader, Track, TrackNumber, TrackSettings,
};

use super::extras::{add_to_webm, event_to_cue, ExtraTracks, ForeignTracks, Mp4Extras, EVENT_DURATION_NS};
use super::{FileHeader, Loss, Rewrite, RewriteError};
use crate::source::InputFile;
use crate::{Colors, Container, Error, FileSource, VideoCodec};

/// ID of the data that has the transparency of a picture.
pub(crate) const LAYER_ID: u64 = 1;

/// Tells whether some data of a picture is its transparency.
pub(crate) fn is_layer(addition: &BlockAddition) -> bool {
    addition.id == LAYER_ID
}

/// Packet of a recording.
pub(crate) enum InputPacket<'a> {
    Video(VideoPacket<'a>),
    /// Sound or text, as in a WebM file.
    Other(Packet<'a>),
    /// Part that cannot be read. The packets of the video after it may need those that are lost.
    Damage {
        /// Number of packets of the video, if it is known.
        lost_pictures: u64,
    },
    /// Packet of an MP4 file that cannot be read, and that is not video. The pictures are not lost.
    OtherDamage,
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
    file: InputFile,
    source: Source,
    codec: VideoCodec,
}

#[derive(Debug)]
enum Source {
    WebM {
        reader: Box<Reader<InputFile>>,
        video: TrackNumber,
    },
    Mp4 {
        file: FileSource,
        frames: Box<Frames<InputFile>>,
        header: Box<MovieHeader>,
        /// What the other tracks would be in a WebM file.
        extras: Box<SegmentHeader>,
        extra_tracks: ExtraTracks,
    },
}

impl Input {
    pub(crate) fn open(source: &FileSource) -> Result<Self, RewriteError> {
        let mut file = source.open().map_err(Error::Open)?;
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
                let codec = VideoCodec::from_mp4(recording.codec()).ok_or(Error::UnsupportedCodec)?;
                let header = movie_header(&recording);
                let mut extras = SegmentHeader::new("");
                let size = Dimensions::new(1, 1);
                extras.add_track(Track::video(CodecId::Vp8, size))?; // Only for its number.
                let extra_tracks = add_to_webm(&header, &mut extras)?;
                let source = Source::Mp4 {
                    file: source.clone(),
                    frames: Box::new(recording.into_frames()),
                    header: Box::new(header),
                    extras: Box::new(extras),
                    extra_tracks,
                };
                (codec, source)
            }
        };
        if !codec.is_supported() {
            return Err(Error::UnsupportedCodec.into());
        }
        Ok(Self {
            file: copy,
            source,
            codec,
        })
    }

    /// Gives the key of the tracks that are encrypted. All of them must have the same one.
    pub(crate) fn add_cipher(&mut self, cipher: impl FrameCipher + Send + Sync + 'static) {
        if let Source::WebM { reader, .. } = &mut self.source {
            let mut encryptions = reader
                .header()
                .tracks
                .iter()
                .filter_map(|track| track.encryption.as_ref());
            if let Some(key_id) = encryptions.next().map(|encryption| encryption.key_id.clone()) {
                reader.add_cipher(&key_id, cipher);
            }
        }
    }

    /// Fails if a path leads to this file. A path without a file is right.
    pub(crate) fn check_is_other(&self, path: &Path) -> Result<(), RewriteError> {
        self.file.check_is_other(path).or_else(|error| match error.kind() {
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
            Source::Mp4 { frames, .. } => {
                let size = frames.recording().dimensions();
                (size.width, size.height)
            }
        }
    }

    pub(crate) fn duration_ns(&self) -> Option<u64> {
        match &self.source {
            Source::WebM { reader, .. } => reader.duration_ns(),
            Source::Mp4 { frames, .. } => Some(frames.recording().duration_ns()),
        }
    }

    /// Returns the tracks that an MP4 file can have.
    pub(super) fn extra_tracks(&self) -> ExtraTracks {
        match &self.source {
            Source::WebM { reader, .. } => Mp4Extras::from_webm(reader.header()).tracks,
            Source::Mp4 { extra_tracks, .. } => *extra_tracks,
        }
    }

    /// Returns the tracks, as in a WebM file. Those of an MP4 file do not have the video.
    pub(crate) fn tracks(&self) -> BTreeMap<TrackNumber, Track> {
        let (header, skipped) = match &self.source {
            Source::WebM { reader, .. } => (reader.header(), 0),
            Source::Mp4 { extras, .. } => (&**extras, 1),
        };
        let numbers = (0..header.tracks.len()).filter_map(|index| header.track_number(index));
        numbers.zip(header.tracks.iter().cloned()).skip(skipped).collect()
    }

    /// Returns the header of a copy.
    pub(crate) fn header(&mut self) -> Result<FileHeader, RewriteError> {
        match &mut self.source {
            Source::WebM { reader, .. } => {
                let header = xmf_webm::copy_header(reader).map_err(Error::Webm)?;
                Ok(FileHeader::WebM(Box::new(header)))
            }
            Source::Mp4 { header, .. } => Ok(FileHeader::Mp4(MovieHeader::clone(header))),
        }
    }

    /// Returns the colors that the file tells.
    pub(crate) fn colors(&self) -> Colors {
        match &self.source {
            Source::WebM { reader, video } => match reader.header().track(*video).map(|track| &track.settings) {
                Some(TrackSettings::Video(settings)) => Colors::from_webm(settings).unwrap_or(Colors::UNKNOWN),
                _ => Colors::UNKNOWN,
            },
            Source::Mp4 { frames, .. } => frames.recording().colour().map_or(Colors::UNKNOWN, |colour| {
                Colors::new(colour.matrix_coefficients.into(), colour.is_full_range)
            }),
        }
    }

    /// Returns whether the file says that its first video is transparent.
    pub(crate) fn is_transparent(&self) -> bool {
        match &self.source {
            Source::WebM { reader, video } => match reader.header().track(*video).map(|track| &track.settings) {
                Some(TrackSettings::Video(settings)) => settings.has_alpha,
                _ => false,
            },
            Source::Mp4 { .. } => false,
        }
    }

    /// Returns what the file has and a copy cannot have.
    pub(crate) fn foreign_tracks(&self) -> ForeignTracks {
        match &self.source {
            Source::WebM { .. } => ForeignTracks::default(),
            Source::Mp4 { file, frames, .. } => ForeignTracks::find(file, frames.recording()),
        }
    }

    /// Fails if a copy would lose a track that `rewrite` does not accept to lose, whether the pictures are encoded again or not.
    pub(crate) fn check_tracks(&self, rewrite: &mut impl Rewrite) -> Result<(), RewriteError> {
        let lost = self.foreign_tracks();
        let reasons = [
            (lost.video, Loss::OtherVideos, "there are several videos"),
            (lost.sound, Loss::Sound, "this MP4 file has sound that cannot be copied"),
            (
                lost.text || lost.chapters,
                Loss::Text,
                "this MP4 file has texts that cannot be copied",
            ),
        ];
        for (is_lost, loss, reason) in reasons {
            if is_lost && !rewrite.accepts(loss) {
                return Err(RewriteError::Unsupported(reason));
            }
        }
        Ok(())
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
            return Err(RewriteError::SEVERAL_VIDEOS);
        }
        if is_transparent && !rewrite.accepts(Loss::Transparency) {
            return Err(RewriteError::Unsupported("the pictures are transparent"));
        }
        Ok(())
    }

    /// Gives all the packets, in the order of the file. Damaged parts are left out.
    ///
    /// A time of the video that goes back, which only damaged files have, becomes the one before: the pictures must stay in order.
    pub(crate) fn read(
        &mut self,
        mut take: impl FnMut(InputPacket<'_>) -> Result<(), RewriteError>,
    ) -> Result<(), RewriteError> {
        let codec = self.codec;
        match &mut self.source {
            Source::WebM { reader, video } => {
                reader.rewind();
                let mut last_ns = 0;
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
                        last_ns = frame.timestamp_ns.max(last_ns);
                        InputPacket::Video(VideoPacket {
                            data: frame.data,
                            time_ns: last_ns,
                            is_key_frame: frame.is_keyframe && codec.is_key_frame(frame.data),
                            additions: packet.additions,
                        })
                    } else {
                        InputPacket::Other(packet)
                    })?;
                }
            }
            Source::Mp4 {
                frames, extra_tracks, ..
            } => {
                frames.rewind();
                loop {
                    let frame = match frames.next_frame() {
                        Ok(Some(frame)) => frame,
                        Ok(None) => return Ok(()),
                        Err(xmf_mp4::ParseError::Invalid { .. }) => {
                            take(if frames.last_track() == Some(xmf_mp4::Track::Video) {
                                InputPacket::Damage { lost_pictures: 1 }
                            } else {
                                InputPacket::OtherDamage
                            })?;
                            continue;
                        }
                        Err(error) => return Err(Error::Mp4(error).into()),
                    };
                    if frame.track == xmf_mp4::Track::Video {
                        take(InputPacket::Video(VideoPacket {
                            data: frame.data,
                            time_ns: frame.timestamp_ns,
                            is_key_frame: frame.is_keyframe && codec.is_key_frame(frame.data),
                            additions: &[],
                        }))?;
                        continue;
                    }
                    let cue = frame.event().map(|(kind, text)| event_to_cue(kind, text));
                    let track = match cue {
                        Some(_) => extra_tracks.events,
                        None => extra_tracks.sound,
                    };
                    let Some(track) = track else {
                        continue;
                    };
                    let padding_ns = i64::try_from(frame.discard_padding_ns).ok();
                    let mut packet = Packet::new(xmf_webm::Frame {
                        track,
                        timestamp_ns: frame.timestamp_ns,
                        is_keyframe: true,
                        discard_padding_ns: padding_ns.filter(|padding_ns| *padding_ns > 0),
                        data: cue.as_deref().unwrap_or(frame.data),
                    });
                    packet.duration_ns = cue.is_some().then_some(EVENT_DURATION_NS);
                    take(InputPacket::Other(packet))?;
                }
            }
        }
    }
}

/// Returns the header of a copy of an MP4 file.
fn movie_header(recording: &Recording<InputFile>) -> MovieHeader {
    let mut video = xmf_mp4::VideoTrack::new(recording.codec());
    video.size = Some(recording.dimensions());
    video.colour = recording.colour();
    let mut header = MovieHeader::new(video);
    header.audio = recording.audio();
    header.events = recording.has_events();
    header.tags = recording.tags().to_vec();
    header.date_utc_ns = recording.date_utc_ns();
    header
}

/// Returns the first video track, and its codec.
fn find_video(reader: &Reader<InputFile>) -> Result<(TrackNumber, VideoCodec), Error> {
    let header = reader.header();
    let index = header.tracks.iter().position(Track::is_video).ok_or(Error::NoVideo)?;
    let track = header.track_number(index).ok_or(Error::NoVideo)?;
    let codec = VideoCodec::from_webm(&header.tracks[index].codec_id).ok_or(Error::UnsupportedCodec)?;
    Ok((track, codec))
}
