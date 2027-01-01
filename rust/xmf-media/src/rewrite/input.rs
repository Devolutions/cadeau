use std::collections::BTreeMap;
use std::io;
use std::path::Path;

use xmf_mp4::{DecoderConfig, Frames, MovieHeader, Recording};
use xmf_webm::{
    BlockAddition, CodecId, Dimensions, FrameCipher, Packet, Reader, SegmentHeader, Track, TrackNumber, TrackSettings,
    UnsupportedTracks,
};

use super::attached::AttachedFiles;
use super::extras::{add_to_webm, event_to_cue, ExtraTracks, ForeignTracks, Mp4Extras, EVENT_DURATION_NS};
use super::{FileHeader, Loss, Rewrite, RewriteError};
use crate::repackage::MatroskaPlan;
use crate::source::InputFile;
use crate::{Colors, Container, Error, FileSource, MatroskaOptions, RepackageError, VideoCodec};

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
        /// Whether this gives everything, for a Matroska file.
        is_complete: bool,
        /// For H.264, which does not have start codes in these files.
        h264: Option<DecoderConfig>,
    },
    Mp4 {
        file: FileSource,
        frames: Box<Frames<InputFile>>,
        header: Box<MovieHeader>,
        /// What the tracks would be in a WebM file. Only the number of the video has a meaning.
        extras: Box<SegmentHeader>,
        video: TrackNumber,
        extra_tracks: ExtraTracks,
        /// Gives all the other tracks instead, for a Matroska file.
        others: Option<Box<MovieTracks>>,
    },
}

/// All the tracks of an MP4 file except its video, as in a Matroska file.
#[derive(Debug)]
struct MovieTracks {
    reader: xmf_mp4::file::Reader<InputFile>,
    plan: MatroskaPlan,
}

impl MovieTracks {
    fn open(source: &FileSource, video: u32) -> Result<(Self, TrackNumber), RewriteError> {
        let file = source.open().map_err(Error::Open)?;
        let mut reader = xmf_mp4::file::Reader::new(file).map_err(Error::Mp4)?;
        let options = MatroskaOptions {
            unsupported: UnsupportedTracks::LeaveOut,
            ..MatroskaOptions::default()
        };
        let plan = MatroskaPlan::with_video(&mut reader, options, Some(video))?;
        let video = plan.replaced_track().ok_or(Error::NoVideo)?;
        Ok((Self { reader, plan }, video))
    }
}

impl Input {
    pub(crate) fn open(source: &FileSource) -> Result<Self, RewriteError> {
        Self::open_for(source, false)
    }

    /// Opens a recording for a copy. A Matroska file can have all its tracks. The others only have those that a WebM file can have.
    pub(crate) fn open_for(source: &FileSource, is_matroska: bool) -> Result<Self, RewriteError> {
        let mut file = source.open().map_err(Error::Open)?;
        let container = Container::detect(&mut file)?;
        let copy = file.try_clone().map_err(Error::Open)?;
        let (codec, source) = match container {
            Container::WebM | Container::Matroska => {
                let mut reader = if is_matroska {
                    Reader::new_complete(file)
                } else {
                    Reader::new(file)
                }
                .map_err(Error::Webm)?;
                let (video, codec) = find_video(&reader)?;
                if let Some(encoding) = reader.track_encoding(video).filter(|_| is_matroska) {
                    return Err(Error::Webm(xmf_webm::ParseError::Encoded { track: video, encoding }).into());
                }
                reader.keep_compressed_frames();
                let h264 = match codec {
                    VideoCodec::H264 => Some(h264_config(&reader, video).ok_or(Error::UnsupportedCodec)?),
                    _ => None,
                };
                let reader = Box::new(reader);
                (
                    codec,
                    Source::WebM {
                        reader,
                        video,
                        is_complete: is_matroska,
                        h264,
                    },
                )
            }
            Container::Mp4 => {
                let recording = Recording::parse(file).map_err(Error::Mp4)?;
                let codec = VideoCodec::from_mp4(recording.codec()).ok_or(Error::UnsupportedCodec)?;
                let header = movie_header(&recording);
                let (extras, video, extra_tracks, others) = if is_matroska {
                    let (others, video) = MovieTracks::open(source, recording.video_id())?;
                    (
                        others.plan.header.clone(),
                        video,
                        ExtraTracks::default(),
                        Some(Box::new(others)),
                    )
                } else {
                    let mut extras = SegmentHeader::new("");
                    let video = extras.add_track(Track::video(CodecId::Vp8, Dimensions::new(1, 1)))?;
                    let extra_tracks = add_to_webm(&header, &mut extras)?;
                    (extras, video, extra_tracks, None)
                };
                let source = Source::Mp4 {
                    file: source.clone(),
                    frames: Box::new(recording.into_frames()),
                    header: Box::new(header),
                    extras: Box::new(extras),
                    video,
                    extra_tracks,
                    others,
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
            Source::WebM { reader, video, .. } => match reader.header().track(*video).map(|track| &track.settings) {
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
            Source::Mp4 { frames, others, .. } => {
                let others_ns = others.as_ref().map_or(0, |others| others.reader.duration_ns());
                Some(frames.recording().duration_ns().max(others_ns))
            }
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
            Source::WebM { reader, .. } => (reader.header(), None),
            Source::Mp4 { extras, video, .. } => (&**extras, Some(*video)),
        };
        let numbers = (0..header.tracks.len()).filter_map(|index| header.track_number(index));
        let tracks = numbers.zip(header.tracks.iter().cloned());
        tracks.filter(|(number, _)| Some(*number) != skipped).collect()
    }

    /// Returns the files that are attached to the recording, if this was opened for a Matroska file.
    pub(super) fn attached_files(&self, source: &FileSource) -> Result<AttachedFiles, RewriteError> {
        match &self.source {
            Source::WebM { reader, .. } => AttachedFiles::from_matroska(reader, source),
            Source::Mp4 { others, .. } => Ok(others
                .as_ref()
                .map_or(AttachedFiles::None, |others| AttachedFiles::from_movie(&others.reader))),
        }
    }

    /// Returns the header of a copy.
    pub(crate) fn header(&mut self) -> Result<FileHeader, RewriteError> {
        match &mut self.source {
            Source::WebM { reader, .. } => {
                let header = xmf_webm::copy_header(reader).map_err(Error::Webm)?;
                Ok(FileHeader::WebM(Box::new(header)))
            }
            Source::Mp4 {
                extras,
                others: Some(_),
                ..
            } => Ok(FileHeader::WebM(extras.clone())),
            Source::Mp4 { header, .. } => Ok(FileHeader::Mp4(MovieHeader::clone(header))),
        }
    }

    /// Returns the colors that the file tells.
    pub(crate) fn colors(&self) -> Colors {
        match &self.source {
            Source::WebM { reader, video, .. } => match reader.header().track(*video).map(|track| &track.settings) {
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
            Source::WebM { reader, video, .. } => match reader.header().track(*video).map(|track| &track.settings) {
                Some(TrackSettings::Video(settings)) => settings.has_alpha,
                _ => false,
            },
            Source::Mp4 { .. } => false,
        }
    }

    /// Returns what the file has and a copy cannot have.
    pub(crate) fn foreign_tracks(&self) -> ForeignTracks {
        match &self.source {
            Source::Mp4 { others: Some(_), .. } => ForeignTracks::default(),
            Source::WebM { is_complete: true, .. } => ForeignTracks::default(),
            Source::WebM { reader, .. } => ForeignTracks::find_in_matroska(reader),
            Source::Mp4 { file, frames, .. } => ForeignTracks::find(file, frames.recording()),
        }
    }

    /// Fails if a copy would lose a track that `rewrite` does not accept to lose, whether the pictures are encoded again or not.
    pub(crate) fn check_tracks(&self, rewrite: &mut impl Rewrite) -> Result<(), RewriteError> {
        let lost = self.foreign_tracks();
        let reasons = [
            (lost.video, Loss::OtherVideos, "there are several videos"),
            (lost.sound, Loss::Sound, "there is sound that cannot be copied"),
            (
                lost.text || lost.chapters,
                Loss::Text,
                "there are texts that cannot be copied",
            ),
            (lost.attachments, Loss::Attachments, "there are attached files"),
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
            Source::WebM {
                reader, video, h264, ..
            } => {
                reader.rewind();
                let mut last_ns = 0;
                let mut unpacked = Vec::new();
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
                        let data = match h264 {
                            Some(config) => {
                                if frame.timestamp_ns < last_ns {
                                    return Err(RewriteError::REORDERED);
                                }
                                if config.unpack(frame.data, frame.is_keyframe, &mut unpacked).is_none() {
                                    take(InputPacket::Damage { lost_pictures: 1 })?;
                                    continue;
                                }
                                &unpacked
                            }
                            None => frame.data,
                        };
                        last_ns = frame.timestamp_ns.max(last_ns);
                        InputPacket::Video(VideoPacket {
                            data,
                            time_ns: last_ns,
                            is_key_frame: frame.is_keyframe && codec.is_key_frame(data),
                            additions: packet.additions,
                        })
                    } else {
                        InputPacket::Other(packet)
                    })?;
                }
            }
            Source::Mp4 {
                frames,
                others: Some(others),
                ..
            } => read_movie(frames, others, codec, take),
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

/// Gives the video of an MP4 file together with all its other tracks. Each packet comes before those that are later.
fn read_movie(
    frames: &mut Frames<InputFile>,
    others: &mut MovieTracks,
    codec: VideoCodec,
    mut take: impl FnMut(InputPacket<'_>) -> Result<(), RewriteError>,
) -> Result<(), RewriteError> {
    for track in [xmf_mp4::Track::Audio, xmf_mp4::Track::Events] {
        frames.set_track_enabled(track, false);
    }
    frames.rewind();
    let mut video = MovieVideo {
        frames,
        codec,
        data: Vec::new(),
        next: None,
    };
    video.advance(&mut take)?;
    let MovieTracks { reader, plan } = others;
    plan.read_packets(reader, |packet| {
        video.give_until(packet.frame.timestamp_ns, &mut take)?;
        take(InputPacket::Other(packet))
    })?;
    video.give_until(u64::MAX, &mut take)
}

/// The video of an MP4 file, whose next packet is known.
struct MovieVideo<'a> {
    frames: &'a mut Frames<InputFile>,
    codec: VideoCodec,
    data: Vec<u8>,
    /// The time of the next packet, and whether it is a key frame.
    next: Option<(u64, bool)>,
}

impl MovieVideo<'_> {
    /// Gives the packets up to a time.
    fn give_until(
        &mut self,
        time_ns: u64,
        take: &mut impl FnMut(InputPacket<'_>) -> Result<(), RewriteError>,
    ) -> Result<(), RewriteError> {
        while let Some((next_ns, is_key_frame)) = self.next.filter(|(next_ns, _)| *next_ns <= time_ns) {
            take(InputPacket::Video(VideoPacket {
                data: &self.data,
                time_ns: next_ns,
                is_key_frame,
                additions: &[],
            }))?;
            self.advance(take)?;
        }
        Ok(())
    }

    /// Reads the next packet, and tells which ones are damaged.
    fn advance(
        &mut self,
        take: &mut impl FnMut(InputPacket<'_>) -> Result<(), RewriteError>,
    ) -> Result<(), RewriteError> {
        loop {
            match self.frames.next_frame() {
                Ok(Some(frame)) if frame.track == xmf_mp4::Track::Video => {
                    self.data.clear();
                    self.data.extend_from_slice(frame.data);
                    let is_key_frame = frame.is_keyframe && self.codec.is_key_frame(frame.data);
                    self.next = Some((frame.timestamp_ns, is_key_frame));
                    return Ok(());
                }
                Ok(Some(_)) => {}
                Ok(None) => {
                    self.next = None;
                    return Ok(());
                }
                Err(xmf_mp4::ParseError::Invalid { .. }) => take(InputPacket::Damage { lost_pictures: 1 })?,
                Err(error) => return Err(Error::Mp4(error).into()),
            }
        }
    }
}

impl From<RepackageError> for RewriteError {
    fn from(error: RepackageError) -> Self {
        match error {
            RepackageError::Open(error) => Error::Open(error).into(),
            RepackageError::ReadMatroska(error) => Error::Webm(error).into(),
            RepackageError::ReadMp4(error) => Error::Mp4(error).into(),
            RepackageError::Write(error) => Self::Webm(error),
            RepackageError::TooLarge => Self::Unsupported("the copy would be too large"),
            _ => Self::Unsupported("the tracks cannot be copied"),
        }
    }
}

/// Returns the configuration of an H.264 track.
fn h264_config(reader: &Reader<InputFile>, video: TrackNumber) -> Option<DecoderConfig> {
    DecoderConfig::parse(reader.header().track(video)?.codec_private.as_deref()?)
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
    let codec = VideoCodec::from_matroska(&header.tracks[index].codec_id).ok_or(Error::UnsupportedCodec)?;
    Ok((track, codec))
}
