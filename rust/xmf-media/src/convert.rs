use core::num::{NonZeroU32, NonZeroUsize};
use core::ops::{ControlFlow, Range};
use std::collections::BTreeMap;
use std::io::{Read, Seek, Write};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use xmf_color::{ChromaFormat, Plane};
use xmf_mp4::MovieHeader;
use xmf_webm::{Dimensions, SegmentHeader, Track, TrackKind, TrackSettings, UnsupportedTracks, VideoSettings};

use crate::clock::{self, ProgressTimer};
use crate::encoder::matroska_track;
use crate::file::Source;
use crate::picture::to_size;
use crate::repackage::MatroskaPlan;
use crate::rewrite::Covers;
use crate::{
    add_to_webm, rewrite_file, rewrite_to, Chroma, Colors, Container, CopyEncoder, EncodeError, EncodedPicture,
    EncoderInput, EncoderSettings, Error, FileHeader, FileSource, ForeignTracks, Group, LeftOut, Loss, MatroskaOptions,
    Mp4Extras, Part, PartEncoders, Parts, Picture, PictureBuffer, PictureEncoder, PictureFormat, Progress, Rewrite,
    RewriteError, Summary, VideoCodec, VideoDecoder, VideoFile,
};

const NS_PER_MS: u64 = 1_000_000;

/// How often the caller can see the progress and cancel.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

/// How to encode the video of a new file. See [`Converter`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct ConverterSettings {
    /// The new codec.
    pub codec: VideoCodec,
    /// Format of the new file. By default, its name tells it, if it has one: see [`Container::for_output`].
    pub container: Option<Container>,
    /// From 1 to 10. The bitrate is proportional to it.
    pub quality: u32,
    /// Frames per second that the bitrate is for, from 1 to 30. All the pictures are kept, even if there are more.
    pub frame_rate: u32,
    /// Longest time between key frames, in milliseconds, when there are pictures. Players can seek to them.
    pub key_frame_interval: u32,
    /// Largest number of threads, up to 8. The new file does not depend on it.
    ///
    /// By default, it is half of the processors, and fewer for very large pictures, which need much memory. Long recordings with
    /// several key frames use them best: each thread converts a part of at least one minute.
    pub threads: Option<NonZeroUsize>,
    /// Date for a new WebM file if it comes from an MP4 file without a date, in nanoseconds since the start of 2001. Otherwise, the new
    /// file has the date of the recording.
    ///
    /// By default, it is the time of the computer, which is not known in a browser.
    pub date_utc_ns: Option<i64>,
    /// ID of the first track of a new WebM or Matroska file that comes from an MP4 file, which has none. The other tracks follow it, and
    /// then the chapters. Otherwise, the new file has the IDs of the recording.
    ///
    /// It should be random, and is so by default, except in browsers: Rust has no random numbers there.
    pub first_track_uid: Option<NonZeroU32>,
}

impl ConverterSettings {
    /// Returns the default settings: those of the recorder, with a key frame every 10 seconds.
    #[must_use]
    pub fn new(codec: VideoCodec) -> Self {
        Self {
            codec,
            container: None,
            quality: 5,
            frame_rate: 24,
            key_frame_interval: 10_000,
            threads: None,
            date_utc_ns: None,
            first_track_uid: None,
        }
    }
}

impl Container {
    /// Returns the format of a new file from the end of its name: MP4 for `.mp4` and `.m4v`, WebM for `.webm`, and Matroska for `.mkv`.
    ///
    /// With another name, or with none, it is the usual one of the codec: MP4 for H.264, and WebM for the others.
    #[must_use]
    pub fn for_output(output: Option<&Path>, codec: VideoCodec) -> Self {
        let extension = output.and_then(Path::extension);
        let is_one_of = |ends: &[&str]| {
            extension.is_some_and(|extension| ends.iter().any(|end| extension.eq_ignore_ascii_case(end)))
        };
        if is_one_of(&["mp4", "m4v"]) {
            Self::Mp4
        } else if is_one_of(&["webm"]) {
            Self::WebM
        } else if is_one_of(&["mkv"]) {
            Self::Matroska
        } else if codec == VideoCodec::H264 {
            Self::Mp4
        } else {
            Self::WebM
        }
    }

    /// Tells whether a file of this format can have this codec. Only WebM with H.264 is not possible.
    #[must_use]
    pub fn supports(self, codec: VideoCodec) -> bool {
        self != Self::WebM || codec != VideoCodec::H264
    }
}

/// What a new file cannot have. See [`Converter::losses`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
#[allow(clippy::struct_excessive_bools)] // They are independent.
pub struct Losses {
    /// The sound.
    pub sound: bool,
    /// Events, subtitles and other texts.
    pub text: bool,
    /// The chapters.
    pub chapters: bool,
    /// The tags.
    pub tags: bool,
    /// All the video tracks except the first one.
    pub other_video: bool,
    /// The transparency of the pictures.
    pub transparency: bool,
    /// A part of the colors: the new video has 8 bits, and only VP9 can have the color of each pixel.
    pub colors: bool,
    /// The files that are attached to a Matroska file, or the covers of an MP4 file. An MP4 file keeps those that are JPEG, PNG or BMP
    /// pictures, up to 16 MiB. Another Matroska file keeps them all.
    pub attachments: bool,
}

impl Losses {
    fn add_tracks(&mut self, kinds: impl Iterator<Item = TrackKind>) {
        for kind in kinds {
            match kind {
                TrackKind::Video => self.other_video = true,
                TrackKind::Audio => self.sound = true,
                _ => self.text = true,
            }
        }
    }
}

/// Encodes the video of a recording again, with another codec, and copies the rest.
///
/// A Matroska file can have all that a recording has. WebM and MP4 files have limits, which [`losses`](Self::losses) tells.
///
/// # Examples
///
/// ```no_run
/// use std::ops::ControlFlow;
///
/// use xmf_media::{Converter, ConverterSettings, VideoCodec};
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let mut converter = Converter::open("recording.webm")?;
/// converter.run("recording.mp4", ConverterSettings::new(VideoCodec::H264), |progress| {
///     println!("{} of {}", progress.done, progress.total);
///     ControlFlow::Continue(())
/// })?;
/// println!("{} pictures were damaged", converter.lost_pictures());
/// # Ok(())
/// # }
/// ```
#[derive(Debug)]
pub struct Converter {
    source: FileSource,
    file: VideoFile,
    /// Bits of a sample and format of the colors, if the first picture can be decoded.
    samples: Option<(u8, ChromaFormat)>,
    lost_pictures: u64,
}

impl Converter {
    /// Opens a WebM or MP4 file, from its path or a [`FileSource`].
    ///
    /// # Errors
    ///
    /// Fails like [`VideoFile::open`].
    pub fn open(source: impl Into<FileSource>) -> Result<Self, Error> {
        // The current folder can change before the conversion.
        let source = source.into().absolute().map_err(Error::Open)?;
        let mut file = VideoFile::open(source.clone())?;
        let samples = first_samples(&mut file);
        Ok(Self {
            source,
            file,
            samples,
            lost_pictures: 0,
        })
    }

    /// Returns what a file of this format, with this codec, cannot have.
    ///
    /// Encoding again also loses some quality, whatever the codec is.
    #[must_use]
    pub fn losses(&self, codec: VideoCodec, container: Container) -> Losses {
        let mut losses = Losses {
            colors: self.samples.is_some_and(|(bit_depth, chroma)| {
                bit_depth > 8
                    || match chroma {
                        ChromaFormat::I420 | ChromaFormat::Monochrome => false,
                        ChromaFormat::I444 => codec != VideoCodec::Vp9,
                        _ => true,
                    }
            }),
            ..Losses::default()
        };
        match self.file.source() {
            Source::WebM(reader) => {
                let header = reader.header();
                let mut videos = header.tracks.iter().filter_map(video_settings);
                losses.transparency = videos.next().is_some_and(|video| video.has_alpha);
                if container == Container::Matroska {
                    return losses;
                }
                losses.attachments = !reader.attachments().is_empty() && self.loses_files(container);
                // Those that only Matroska files can have.
                let others = reader.tracks_without(|_| true).into_iter();
                losses.add_tracks(others.map(|track| track.kind));
                if container == Container::Mp4 {
                    let extras = Mp4Extras::from_webm(header);
                    for (index, track) in header.tracks.iter().enumerate() {
                        let number = header.track_number(index);
                        match track.settings {
                            TrackSettings::Audio(_) => losses.sound |= number != extras.tracks.sound,
                            // The signatures are of no use in another file.
                            TrackSettings::Text if !track.is_signatures() => {
                                losses.text |= number != extras.tracks.events;
                            }
                            _ => {}
                        }
                    }
                    losses.other_video = videos.next().is_some();
                    losses.chapters = !header.chapters.is_empty();
                    losses.tags = extras.loses_tags;
                }
            }
            Source::Mp4(_) if container == Container::Matroska => {
                let left_out = self
                    .left_out_of_matroska()
                    .into_iter()
                    .filter_map(|left_out| match left_out {
                        LeftOut::Track { kind, .. } => Some(kind),
                        _ => None,
                    });
                losses.add_tracks(left_out);
            }
            Source::Mp4(frames) => {
                // Both containers can have all that our own files have.
                let lost = ForeignTracks::find(&self.source, frames.recording());
                losses.sound = lost.sound;
                losses.text = lost.text;
                losses.chapters = lost.chapters;
                losses.other_video = lost.video;
                losses.attachments = lost.attachments && self.loses_files(container);
            }
        }
        losses
    }

    /// Tells whether a WebM or MP4 file loses some of the attached files or covers, if there are some.
    fn loses_files(&self, container: Container) -> bool {
        container != Container::Mp4 || Covers::read(&self.source).map_or(true, |covers| covers.loses_others)
    }

    /// Returns what a Matroska file cannot have of an MP4 file. If it cannot be read, the conversion will tell why.
    fn left_out_of_matroska(&self) -> Vec<LeftOut> {
        let options = MatroskaOptions {
            unsupported: UnsupportedTracks::LeaveOut,
            ..MatroskaOptions::default()
        };
        let video = match self.file.source() {
            Source::Mp4(frames) => Some(frames.recording().video_id()),
            Source::WebM(_) => None,
        };
        let reader = self.source.open().ok().map(xmf_mp4::file::Reader::new);
        let plan = reader.and_then(|reader| MatroskaPlan::with_video(&mut reader.ok()?, options, video).ok());
        plan.map(|plan| plan.left_out).unwrap_or_default()
    }

    /// Returns how many pictures the last run could not decode.
    #[must_use]
    pub fn lost_pictures(&self) -> u64 {
        self.lost_pictures
    }

    /// Writes a new file, which appears once it is complete: until then, it has another name in the same folder. After an error,
    /// nothing is left of it, and a file that was there before is the same.
    ///
    /// Pictures that cannot be decoded are left out, with those that need them, and the one before stays on the screen.
    ///
    /// `progress` is called first with 0, then several times per second, and at the end. [`ControlFlow::Break`] cancels.
    ///
    /// # Errors
    ///
    /// Fails with [`RewriteError::Container`] when the format cannot have the codec, before anything is read or written, with
    /// [`RewriteError::Cancelled`] when the caller cancels, with [`EncodeError::Unsupported`] when the codec does not
    /// support the size of a picture, and for the reasons of [`rewrite_file`].
    pub fn run(
        &mut self,
        output: impl AsRef<Path>,
        mut settings: ConverterSettings,
        progress: impl FnMut(Progress) -> ControlFlow<()>,
    ) -> Result<(), RewriteError> {
        settings
            .container
            .get_or_insert_with(|| Container::for_output(Some(output.as_ref()), settings.codec));
        self.convert(settings, progress, |source, conversion| {
            rewrite_file(source, output, conversion).map(|summary| ((), summary))
        })
    }

    /// Does the same as [`run`](Self::run), but writes the new file to `output`, which it returns. This is for browsers, which have no
    /// paths.
    ///
    /// # Errors
    ///
    /// Fails in the cases of [`run`](Self::run) and [`rewrite_to`].
    pub fn run_to<W: Read + Write + Seek + Send + 'static>(
        &mut self,
        output: W,
        settings: ConverterSettings,
        progress: impl FnMut(Progress) -> ControlFlow<()>,
    ) -> Result<W, RewriteError> {
        self.convert(settings, progress, |source, conversion| {
            rewrite_to(source, output, conversion)
        })
    }

    fn convert<T, P: FnMut(Progress) -> ControlFlow<()>>(
        &mut self,
        settings: ConverterSettings,
        progress: P,
        rewrite: impl FnOnce(FileSource, &mut Conversion<P>) -> Result<(T, Summary), RewriteError>,
    ) -> Result<T, RewriteError> {
        self.lost_pictures = 0;
        let container = settings
            .container
            .unwrap_or_else(|| Container::for_output(None, settings.codec));
        if !container.supports(settings.codec) {
            return Err(RewriteError::Container);
        }
        let mut conversion = Conversion {
            encoders: Arc::new(ConversionEncoders {
                settings,
                videos: Mutex::default(),
            }),
            container,
            duration_ns: self.file.duration_ns(),
            is_from_mp4: matches!(self.file.source(), Source::Mp4(_)),
            progress,
            last_progress: ProgressTimer::default(),
        };
        let (output, summary) = rewrite(self.source.clone(), &mut conversion)?;
        self.lost_pictures = summary.lost_pictures;
        Ok(output)
    }
}

/// Decodes the first picture. If this fails, the conversion will tell why.
pub(crate) fn first_samples(file: &mut VideoFile) -> Option<(u8, ChromaFormat)> {
    let mut decoder = VideoDecoder::new(file.track().codec, 1);
    let packet = file.next_packet().ok()??;
    decoder.decode(packet.data, packet.time_ns).ok()?;
    decoder.flush();
    let picture = decoder.next_picture()?;
    Some((picture.bit_depth, picture.chroma))
}

fn video_settings(track: &Track) -> Option<&VideoSettings> {
    match &track.settings {
        TrackSettings::Video(video) => Some(video),
        _ => None,
    }
}

/// Creates the encoders of all the parts.
struct ConversionEncoders {
    settings: ConverterSettings,
    /// Size and colors of the first encoder of each part.
    videos: Mutex<BTreeMap<usize, (Dimensions, Colors)>>,
}

struct Conversion<F> {
    encoders: Arc<ConversionEncoders>,
    container: Container,
    /// Duration of the recording, only to choose the room for the cues.
    duration_ns: Option<u64>,
    /// Whether the recording is an MP4 file, which has no IDs.
    is_from_mp4: bool,
    progress: F,
    last_progress: ProgressTimer,
}

impl<F: FnMut(Progress) -> ControlFlow<()>> Rewrite for Conversion<F> {
    fn needs_encoding(&mut self, _: &Group) -> bool {
        true
    }

    fn accepts(&mut self, _: Loss) -> bool {
        // The caller knows them from `Converter::losses`.
        true
    }

    fn keeps_encoder(&self) -> bool {
        true
    }

    fn is_matroska(&self) -> bool {
        self.container == Container::Matroska
    }

    fn keeps_covers(&self) -> bool {
        self.container == Container::Mp4
    }

    fn parts(&self) -> Option<Parts> {
        Some(Parts {
            encoders: Arc::clone(&self.encoders) as Arc<dyn PartEncoders>,
            threads: self.encoders.settings.threads,
        })
    }

    fn create_encoder(&mut self, _: &Group, _: &PictureFormat) -> Result<Box<dyn PictureEncoder>, EncodeError> {
        // The parts have their own.
        Err(EncodeError::Failed)
    }

    fn header(&mut self, header: FileHeader, packet: &[u8]) -> Result<FileHeader, RewriteError> {
        // This is for the first packet, so the parts before it have no pictures.
        let first = self.encoders.videos().values().next().copied();
        let (size, colors) = first.ok_or(EncodeError::Failed)?;
        let codec = self.encoders.settings.codec;
        let mut known = primaries_and_transfer(&header);
        if codec == VideoCodec::Av1 && known.contains(&None) {
            known = usual_primaries_and_transfer(colors);
        }
        let [primaries, transfer] = known;
        if self.container == Container::Mp4 {
            let mut video = xmf_mp4::VideoTrack::new(codec.to_mp4());
            video.colour = colors.to_mp4().map(|mut colour| {
                keep_known(&mut colour.primaries, primaries);
                keep_known(&mut colour.transfer_characteristics, transfer);
                colour
            });
            return Ok(FileHeader::Mp4(match header {
                FileHeader::WebM(header) => {
                    let mut new = MovieHeader::new(video);
                    Mp4Extras::from_webm(&header).add_to(&mut new);
                    new.date_utc_ns = header.date_utc_ns;
                    new
                }
                FileHeader::Mp4(mut header) => {
                    header.video = video;
                    header
                }
            }));
        }
        let mut new = matroska_track(codec, size, packet, colors).ok_or(EncodeError::Failed)?;
        if let Some(colour) = new.video_settings_mut().and_then(|video| video.colour.as_mut()) {
            keep_known(colour.primaries.get_or_insert(UNKNOWN_COLOR.into()), primaries);
            keep_known(
                colour.transfer_characteristics.get_or_insert(UNKNOWN_COLOR.into()),
                transfer,
            );
        }
        let mut header = match header {
            FileHeader::WebM(mut header) => {
                let old = header.tracks.iter_mut().find(|track| track.is_video());
                change_track(old.ok_or(Error::NoVideo)?, new);
                header
            }
            FileHeader::Mp4(movie) => {
                let mut header = SegmentHeader::new("xmf");
                header.date_utc_ns = movie
                    .date_utc_ns
                    .or(self.encoders.settings.date_utc_ns)
                    .or_else(clock::date_utc_ns);
                header.add_track(new)?;
                add_to_webm(&movie, &mut header)?;
                Box::new(header)
            }
        };
        if let Some(first) = self.encoders.settings.first_track_uid.filter(|_| self.is_from_mp4) {
            let tracks = header.tracks.iter_mut().map(|track| &mut track.uid);
            let chapters = header.chapters.iter_mut().map(|chapter| &mut chapter.uid);
            for (uid, new) in tracks.chain(chapters).zip(u64::from(first.get())..) {
                *uid = Some(new);
            }
        }
        header.has_only_keyframe_cues = true;
        header.has_event_list = true;
        header.has_detailed_cues = false;
        header.is_matroska |= self.container == Container::Matroska;
        header.cues_room = Some(self.cues_room());
        Ok(FileHeader::WebM(header))
    }

    fn progress(&mut self, progress: Progress) -> ControlFlow<()> {
        let is_end = progress.done == progress.total;
        if self.last_progress.is_due(PROGRESS_INTERVAL) || is_end {
            (self.progress)(progress)
        } else {
            ControlFlow::Continue(())
        }
    }
}

impl ConversionEncoders {
    fn videos(&self) -> MutexGuard<'_, BTreeMap<usize, (Dimensions, Colors)>> {
        self.videos.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl PartEncoders for ConversionEncoders {
    fn create_encoder(&self, part: &Part, format: &PictureFormat) -> Result<Box<dyn PictureEncoder>, EncodeError> {
        /// Largest number of threads inside the encoder, which is for a recording with only one part. Its packets depend on this
        /// number, so it must not depend on the settings or on the computer. More would make the pictures larger.
        const AV1_TILE_THREADS: u32 = 4;

        let codec = self.settings.codec;
        // Some decoders cannot play odd sizes after others. The recorder does the same.
        let is_even = self.videos().contains_key(&part.index) || part.follows_other_size || codec == VideoCodec::H264;
        let side = |side: u32| match side.checked_next_multiple_of(2) {
            Some(even) if is_even => even,
            _ => side,
        };
        let (width, height) = (side(format.width), side(format.height));
        let mut settings = EncoderSettings {
            has_timed_key_frames: true,
            is_live: false,
            chroma: match format.chroma {
                ChromaFormat::I444 if codec == VideoCodec::Vp9 => Chroma::I444,
                _ => Chroma::I420,
            },
            colors: match format.known_colors() {
                // Older recordings of this library do not tell their colors.
                Colors::UNKNOWN => Colors::SCREEN,
                colors => colors,
            },
            threads: u32::try_from(part.encoder_threads).ok(),
            tile_threads: Some(if part.is_only { AV1_TILE_THREADS } else { 1 }),
            ..EncoderSettings::screen(width, height, self.settings.frame_rate, self.settings.quality)
        };
        let interval = Some(Duration::from_millis(self.settings.key_frame_interval.into()));

        let has_same_samples = format.bit_depth == 8
            && match format.chroma {
                ChromaFormat::I420 => true,
                ChromaFormat::I444 => settings.chroma == Chroma::I444,
                _ => false,
            };
        let copied = has_same_samples.then(|| CopyEncoder::new(codec, settings, interval));
        let encoder: Box<dyn PictureEncoder> = match copied {
            Some(Ok(encoder)) => Box::new(encoder),
            // It can also be that the codec cannot tell these colors.
            None | Some(Err(EncodeError::Unsupported(_))) => {
                settings.colors = Colors::SCREEN;
                let encoder = CopyEncoder::new(codec, settings, interval)?;
                Box::new(ConvertingEncoder::new(encoder, format, settings.chroma)?)
            }
            Some(Err(error)) => return Err(error),
        };
        self.videos()
            .entry(part.index)
            .or_insert((Dimensions { width, height }, settings.colors));
        Ok(encoder)
    }
}

impl<F> Conversion<F> {
    /// Returns enough room for the cues at the start, unless the size of the pictures changes all the time.
    fn cues_room(&self) -> usize {
        /// Shortest time of a part.
        const MIN_PART_MS: u64 = 60_000;
        /// Room for each cue, in bytes. They take 22 to 26.
        const CUE_ROOM: u64 = 26;
        /// Room for a short file, or when the duration is not known.
        const MIN_ROOM: u64 = 32 * 1024;
        /// A wrong duration must not give a huge file.
        const MAX_ROOM: u64 = 1024 * 1024;

        let duration = self.duration_ns.unwrap_or(0) / NS_PER_MS;
        let interval = u64::from(self.encoders.settings.key_frame_interval.max(1));
        // Each part of the conversion also starts with one.
        let key_frames = duration / interval + duration / MIN_PART_MS + 100;
        let room = key_frames.saturating_mul(CUE_ROOM).clamp(MIN_ROOM, MAX_ROOM);
        usize::try_from(room).unwrap_or(0)
    }
}

/// Code of H.273 for primaries and a transfer function that are not known.
const UNKNOWN_COLOR: u8 = 2;

/// Returns what the recording tells about its primaries and its transfer function. [`Colors`] does not have them.
fn primaries_and_transfer(header: &FileHeader) -> [Option<u16>; 2] {
    let codes = match header {
        FileHeader::WebM(header) => {
            let video = header.tracks.iter().find_map(video_settings);
            let colour = video.and_then(|video| video.colour.as_ref());
            [
                colour.and_then(|colour| colour.primaries),
                colour.and_then(|colour| colour.transfer_characteristics),
            ]
            .map(|code| code.and_then(|code| code.try_into().ok()))
        }
        FileHeader::Mp4(header) => {
            let colour = header.video.colour.as_ref();
            [
                colour.map(|colour| colour.primaries),
                colour.map(|colour| colour.transfer_characteristics),
            ]
        }
    };
    codes.map(|code| code.filter(|code| *code != UNKNOWN_COLOR.into()))
}

/// Returns the primaries and the transfer function that players assume for a matrix.
///
/// Chromium shows AV1 files that do not tell them as BT.709, even if they have another matrix.
fn usual_primaries_and_transfer(colors: Colors) -> [Option<u16>; 2] {
    match colors.matrix {
        1 => [Some(1); 2],
        5 => [Some(5), Some(6)],
        6 => [Some(6); 2],
        7 => [Some(7); 2],
        _ => [None; 2],
    }
}

/// Replaces a code that is not known.
fn keep_known<T: Copy + PartialEq + From<u16> + From<u8>>(code: &mut T, known: Option<u16>) {
    if let Some(known) = known.filter(|_| *code == UNKNOWN_COLOR.into()) {
        *code = known.into();
    }
}

/// Describes the new video in a track, which keeps its name, its language and so on.
fn change_track(track: &mut Track, new: Track) {
    track.codec_id = new.codec_id;
    track.codec_private = new.codec_private;
    track.codec_name = None;
    track.codec_delay_ns = 0;
    track.seek_pre_roll_ns = 0;
    track.default_duration_ns = None;
    track.max_block_addition_id = 0;
    track.block_addition_mappings.clear();
    if let (TrackSettings::Video(old), TrackSettings::Video(new)) = (&mut track.settings, new.settings) {
        old.size = new.size;
        old.colour = new.colour;
        old.has_alpha = false;
    }
}

/// Converts pictures that the encoder cannot take, such as those with 10 bits, to the colors of a recording.
struct ConvertingEncoder {
    encoder: CopyEncoder,
    /// The converted picture.
    input: EncoderInput,
    bgra: Vec<u8>,
}

impl ConvertingEncoder {
    fn new(encoder: CopyEncoder, format: &PictureFormat, chroma: Chroma) -> Result<Self, EncodeError> {
        let size = to_size(format.width, format.height).map_err(|_| EncodeError::OutOfMemory)?;
        let len = size.width.checked_mul(size.height);
        let len = len.and_then(|len| len.checked_mul(Picture::BYTES_PER_PIXEL));
        let len = len.ok_or(EncodeError::OutOfMemory)?;
        let mut bgra = Vec::new();
        bgra.try_reserve_exact(len).map_err(|_| EncodeError::OutOfMemory)?;
        bgra.resize(len, 0);
        Ok(Self {
            encoder,
            input: EncoderInput::with_chroma(size, chroma).ok_or(EncodeError::OutOfMemory)?,
            bgra,
        })
    }
}

impl PictureEncoder for ConvertingEncoder {
    fn encode(&mut self, picture: &PictureBuffer, shown: Range<u64>) -> Result<EncodedPicture<'_>, EncodeError> {
        let format = picture.format();
        let size = to_size(format.width, format.height).map_err(|_| EncodeError::OutOfMemory)?;
        let stride = size.width * Picture::BYTES_PER_PIXEL;
        picture
            .picture(0)
            .to_bgra(&mut self.bgra, stride)
            .map_err(|_| EncodeError::Unsupported("the colors are not known"))?;
        let frame = Plane {
            data: &self.bgra,
            stride,
        };
        if !self.input.update_all(frame, size) {
            return Err(EncodeError::Failed);
        }
        let converted = Picture {
            width: format.width,
            height: format.height,
            bit_depth: 8,
            chroma: match self.input.chroma() {
                Chroma::I420 => ChromaFormat::I420,
                Chroma::I444 => ChromaFormat::I444,
            },
            colors: Colors::SCREEN,
            time_ns: 0,
            planes: self.input.planes().map(|(data, stride)| Plane { data, stride }),
            alpha: None,
        };
        self.encoder
            .encode(&PictureBuffer::new(&converted, Colors::SCREEN), shown)
    }
}
