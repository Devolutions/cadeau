//! Makes MP4 files from Matroska files.

use std::io::{Read, Seek};

use xmf_bitstream::aac;
use xmf_mp4::file::{
    AudioSettings, BuildError, Chapter, CodecName, Cover, CoverFormat, FormatError, MediaKind, Movie, MovieBuilder,
    NewPacket, NewTrack, TrackFormat,
};
use xmf_webm::{CodecId, Reader, TextKind, Track, TrackEncoding, TrackKind, TrackSettings, UnsupportedTracks};

use super::rate::{timescale_of, FrameTimes};
use super::sound::{opus_config, to_samples, SoundClock};
use super::{codecs, metadata, rescale, text, video, LeftOut, LeftOutReason, RepackageError};
use crate::rewrite::{cue_to_event, EVENT_DURATION_NS};

/// Time scale of the pictures until all their times are known.
const NANOSECONDS: u32 = 1_000_000_000;

/// How long a text is shown if nothing tells it, and if no other one follows.
const LAST_TEXT_NS: i64 = 5_000_000_000;

/// Limit on the size of a cover.
pub(crate) const MAX_COVER_LEN: u64 = 16 * 1024 * 1024;

/// Name of what handles the track of the events of a recording.
const EVENTS: &str = "Events";

/// Groups of tracks that are alternatives.
const SOUND_GROUP: u16 = 1;
const TEXT_GROUP: u16 = 2;

/// Prepares an MP4 file from a Matroska or WebM file, without decoding anything. Returns it, and what it does not have.
///
/// `reader` is best made with [`Reader::new_matroska`], which converts the texts in WebVTT, and `input` is the same file again. The movie takes
/// the packets from it when it is [written](Movie::write). This reads the whole file once, but keeps in memory only what is not in the file as it is:
/// texts, and the packets of tracks that were encrypted or compressed.
///
/// - The times of a video are rounded in most Matroska files. When they follow a usual frame rate, each picture gets its exact time. The
///   same is done for sound, from the length of its packets.
/// - Subtitles in SRT become timed text, which most players know. Those in WebVTT stay so. The events of a recording are also kept.
/// - Languages, names, chapters, tags, covers, the date, colours, shape and rotation are kept, except the tags that count what is in the file.
/// - Other files inside the input are left out, as the additional data of pictures.
///
/// This changes the position of the reader, and which of its tracks are enabled.
///
/// # Errors
///
/// - [`RepackageError::Unsupported`] when a video or a sound cannot be in an MP4 file, unless `unsupported` allows to leave it out.
/// - [`RepackageError::NothingToCopy`] when there is nothing else.
/// - The other ones when a file cannot be read, or when its times are not possible.
///
/// # Examples
///
/// ```no_run
/// use std::fs::File;
/// use std::io::BufWriter;
///
/// use xmf_media::matroska_to_movie;
/// use xmf_mp4::file::Layout;
/// use xmf_webm::{Reader, UnsupportedTracks};
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let mut reader = Reader::new_matroska(File::open("video.mkv")?)?;
/// let input = File::open("video.mkv")?;
/// let (mut movie, left_out) = matroska_to_movie(&mut reader, input, UnsupportedTracks::LeaveOut)?;
/// println!("{} things were left out", left_out.len());
/// movie.write(BufWriter::new(File::create("video.mp4")?), Layout::IndexFirst)?;
/// # Ok(())
/// # }
/// ```
pub fn matroska_to_movie<R: Read + Seek, I: Read + Seek>(
    reader: &mut Reader<R>,
    input: I,
    unsupported: UnsupportedTracks,
) -> Result<(Movie<I>, Vec<LeftOut>), RepackageError> {
    let mut copy = Copy::new(reader)?;
    if unsupported == UnsupportedTracks::Refuse && copy.left_out.iter().any(LeftOut::is_refused) {
        return Err(RepackageError::Unsupported(copy.left_out));
    }
    copy.copy_packets(reader)?;
    copy.finish(reader, input)
}

/// What a track of the input becomes.
#[derive(Debug)]
struct Target {
    /// Its position in the builder.
    track: usize,
    /// How much earlier than in the input it is played.
    delay_ns: i64,
    content: Content,
    packet_count: usize,
}

#[derive(Debug)]
enum Content {
    Video {
        is_av1: bool,
        /// The times of the packets.
        times_ns: Vec<i64>,
        duration_ns: Option<u64>,
        /// Time of the last picture, and whether the file tells how long it is shown.
        last: (i64, bool),
    },
    Sound {
        clock: SoundClock,
        rate: u32,
        /// Whether all the packets can be decoded without the ones before, even if the file does not tell it.
        has_only_keyframes: bool,
        /// When the samples end that must not be played.
        end_ns: Option<i64>,
    },
    Text {
        codec: CodecId,
        timescale: u32,
        /// A text whose end is not known: its start, and its data.
        open: Option<(i64, Vec<u8>)>,
    },
    Events {
        timescale: u32,
        has_start: bool,
    },
}

struct Copy {
    builder: MovieBuilder,
    /// For each track of the input.
    targets: Vec<Option<Target>>,
    left_out: Vec<LeftOut>,
    precision_ns: u64,
}

impl Copy {
    fn new<R: Read + Seek>(reader: &mut Reader<R>) -> Result<Self, RepackageError> {
        let header = reader.header().clone();
        let to_left_out = |number, kind, codec_id: &[u8], reason| LeftOut::Track {
            number,
            kind,
            codec: String::from_utf8_lossy(codec_id).into_owned(),
            reason,
        };
        // The reader does not have the tracks with codecs that it does not know.
        let unknown = reader.tracks_without(|_| true).into_iter();
        let unknown = unknown.map(|track| to_left_out(track.number, track.kind, &track.codec_id, LeftOutReason::Codec));
        let mut copy = Self {
            builder: MovieBuilder::new(),
            targets: Vec::with_capacity(header.tracks.len()),
            left_out: unknown.collect(),
            precision_ns: header.timecode_scale_ns,
        };
        for (index, track) in header.tracks.iter().enumerate() {
            let Some(number) = header.track_number(index) else {
                break;
            };
            let input_number = reader.input_number(number).unwrap_or(0);
            let target = if track.is_signatures() {
                // They would not be right for a copy.
                None
            } else {
                let encoding = reader.track_encoding(number);
                match copy.add_track(track, encoding, &header.tracks) {
                    Ok(target) => Some(target),
                    Err(reason) => {
                        let codec_id = track.codec_id.as_bytes();
                        let left_out = to_left_out(input_number, kind_of(track), codec_id, reason);
                        copy.left_out.push(left_out);
                        None
                    }
                }
            };
            if target.is_some() && (track.max_block_addition_id > 0 || has_alpha(track)) {
                copy.left_out.push(LeftOut::Additions(input_number));
            }
            reader.set_track_enabled(number, target.is_some());
            copy.targets.push(target);
        }
        if copy.targets.iter().all(Option::is_none) && !copy.left_out.iter().any(LeftOut::is_refused) {
            return Err(RepackageError::NothingToCopy);
        }
        Ok(copy)
    }

    fn add_track(
        &mut self,
        track: &Track,
        encoding: Option<TrackEncoding>,
        all: &[Track],
    ) -> Result<Target, LeftOutReason> {
        match encoding {
            Some(TrackEncoding::Encrypted) => return Err(LeftOutReason::Encrypted),
            Some(_) => return Err(LeftOutReason::Compressed),
            None => {}
        }
        let text_timescale = timescale_of(self.precision_ns);
        let (format, timescale, content, rotation) = match &track.settings {
            TrackSettings::Video(settings) => {
                let (settings, rotation) = video::to_mp4(settings);
                let format = match stored_format(track, MediaKind::Video)? {
                    Some(format) => format,
                    None => {
                        let private_data = track.codec_private.as_deref();
                        let (codec, config) = codecs::from_matroska(track.codec_id.as_bytes(), private_data, [0; 3])
                            .ok_or(LeftOutReason::Codec)?;
                        TrackFormat::video(codec, config, settings)
                    }
                };
                let content = Content::Video {
                    is_av1: format.codec == CodecName::Av1,
                    times_ns: Vec::new(),
                    duration_ns: track.default_duration_ns,
                    last: (0, true),
                };
                (format, NANOSECONDS, content, rotation)
            }
            TrackSettings::Audio(settings) => {
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // It stops at the limits.
                let mut rate = settings.sampling_frequency.round() as u32;
                let channels = settings.channels;
                let stored = stored_format(track, MediaKind::Audio)?;
                let (codec, mut config) = match &stored {
                    Some(format) => (format.codec, format.config.clone()),
                    None => codecs::from_matroska(
                        track.codec_id.as_bytes(),
                        track.codec_private.as_deref(),
                        [channels, rate, settings.bit_depth.unwrap_or(0)],
                    )
                    .ok_or(LeftOutReason::Codec)?,
                };
                match codec {
                    CodecName::Opus => {
                        config = config.or_else(|| opus_config(channels, rate, track.codec_delay_ns));
                        rate = 48_000;
                    }
                    CodecName::Aac => {
                        rate = config
                            .as_deref()
                            .and_then(aac::Config::parse)
                            .map_or(rate, |aac| aac.sample_rate)
                    }
                    _ => {}
                }
                let clock = SoundClock::new(codec, config.as_deref(), channels, rate, self.precision_ns);
                let mut audio = AudioSettings::new(channels, rate.into());
                audio.bits_per_sample = settings.bit_depth.unwrap_or(audio.bits_per_sample);
                let content = Content::Sound {
                    clock,
                    rate,
                    has_only_keyframes: codec != CodecName::TrueHd,
                    end_ns: None,
                };
                let format = stored.unwrap_or_else(|| TrackFormat::audio(codec, config, audio));
                (format, rate, content, 0)
            }
            TrackSettings::Text => {
                let content = Content::Text {
                    codec: track.codec_id.clone(),
                    timescale: text_timescale,
                    open: None,
                };
                match &track.codec_id {
                    CodecId::Srt => (
                        TrackFormat::text(CodecName::TimedText, None),
                        text_timescale,
                        content,
                        0,
                    ),
                    CodecId::WebVtt(TextKind::Metadata) => {
                        let content = Content::Events {
                            timescale: text_timescale,
                            has_start: false,
                        };
                        (
                            TrackFormat::text(CodecName::TimedText, None),
                            text_timescale,
                            content,
                            0,
                        )
                    }
                    CodecId::WebVtt(_) => (
                        TrackFormat::text(CodecName::WebVtt, webvtt_config(track)),
                        text_timescale,
                        content,
                        0,
                    ),
                    _ => return Err(LeftOutReason::Codec),
                }
            }
            _ => return Err(LeftOutReason::Codec),
        };
        let mut new = NewTrack::new(format, timescale);
        new.language = metadata::language_to_mp4(track);
        new.name = track
            .name
            .as_deref()
            .map(|name| String::from_utf8_lossy(name).into_owned());
        new.rotation = rotation;
        new.roles = metadata::roles_to_mp4(track);
        new.is_enabled = track.is_enabled && track.is_default;
        let same_kind = all.iter().filter(|other| kind_of(other) == kind_of(track)).count();
        new.alternate_group = match content {
            Content::Sound { .. } if same_kind > 1 => SOUND_GROUP,
            Content::Text { .. } => TEXT_GROUP,
            _ => 0,
        };
        if matches!(content, Content::Events { .. }) {
            new.handler_name = Some(EVENTS.to_owned());
        }
        let track = self.builder.add_track(new).map_err(|error| match error {
            BuildError::Format(FormatError::Unsupported(_)) => LeftOutReason::Codec,
            _ => LeftOutReason::Settings,
        })?;
        Ok(Target {
            track,
            delay_ns: 0,
            content,
            packet_count: 0,
        })
    }

    fn copy_packets<R: Read + Seek>(&mut self, reader: &mut Reader<R>) -> Result<(), RepackageError> {
        for (target, track) in self.targets.iter_mut().zip(&reader.header().tracks) {
            if let Some(target) = target {
                target.delay_ns = i64::try_from(track.codec_delay_ns).unwrap_or(i64::MAX);
            }
        }
        reader.rewind();
        loop {
            let packet = match reader.next_frame() {
                Ok(Some(packet)) => packet,
                Ok(None) => return Ok(()),
                // The other ones of the file can be good.
                Err(xmf_webm::ParseError::Invalid { .. }) => continue,
                Err(error) => return Err(error.into()),
            };
            let info = PacketInfo {
                time_ns: i64::try_from(packet.frame.timestamp_ns).unwrap_or(i64::MAX),
                duration_ns: packet.duration_ns.and_then(|duration| i64::try_from(duration).ok()),
                is_keyframe: packet.frame.is_keyframe,
                discard_ns: packet.frame.discard_padding_ns.unwrap_or(0),
            };
            let index = usize::from(packet.frame.track.get()) - 1;
            let (data, range) = reader.last_frame();
            if let Some(Some(target)) = self.targets.get_mut(index) {
                target.push(&mut self.builder, info, data, range.map(|range| range.start))?;
            }
        }
    }

    fn finish<R: Read + Seek, I: Read + Seek>(
        mut self,
        reader: &mut Reader<R>,
        input: I,
    ) -> Result<(Movie<I>, Vec<LeftOut>), RepackageError> {
        let end_ns = reader.duration_ns().and_then(|duration| i64::try_from(duration).ok());
        for target in self.targets.iter_mut().flatten() {
            target.finish(&mut self.builder, self.precision_ns, end_ns)?;
        }
        if self.targets.iter().flatten().all(|target| target.packet_count == 0) {
            return Err(RepackageError::NothingToCopy);
        }
        let mut movie = self.builder.finish(input)?;
        let header = reader.header();
        movie.set_tags(&metadata::tags_to_mp4(header));
        movie.set_date(header.date_utc_ns.map(metadata::date_to_mp4));
        let mut chapters = Vec::new();
        add_chapters(&mut chapters, &header.chapters);
        if !chapters.is_empty() {
            movie.set_chapters(&chapters);
        }
        let covers = read_covers(reader, &mut self.left_out)?;
        if !covers.is_empty() {
            let covers: Vec<_> = covers
                .iter()
                .map(|(format, data)| Cover { format: *format, data })
                .collect();
            movie.set_covers(&covers);
        }
        Ok((movie, self.left_out))
    }
}

/// What the input tells about a packet.
#[derive(Debug, Clone, Copy)]
struct PacketInfo {
    time_ns: i64,
    duration_ns: Option<i64>,
    is_keyframe: bool,
    /// How much of its end must not be played.
    discard_ns: i64,
}

impl Target {
    /// Adds a packet. `position` is where its data is in the input.
    fn push(
        &mut self,
        builder: &mut MovieBuilder,
        packet: PacketInfo,
        mut data: &[u8],
        mut position: Option<u64>,
    ) -> Result<(), BuildError> {
        /// A temporal delimiter of AV1, which files should not have.
        const DELIMITER: [u8; 2] = [0x12, 0];

        let time_ns = packet.time_ns.saturating_sub(self.delay_ns);
        let mut new = match &mut self.content {
            Content::Video { is_av1, .. } => {
                while let Some(rest) = data.strip_prefix(&DELIMITER).filter(|_| *is_av1) {
                    data = rest;
                    position = position.map(|position| position + DELIMITER.len() as u64);
                }
                let mut new = NewPacket::new(time_ns, data);
                new.duration = packet.duration_ns.and_then(|duration| u32::try_from(duration).ok());
                new
            }
            Content::Sound {
                clock, rate, end_ns, ..
            } => {
                let (time, duration) = clock.next(time_ns, data);
                let mut new = NewPacket::new(time, data);
                new.duration = duration.or_else(|| {
                    // Programs write the part of the last packet that is played.
                    let duration = packet.duration_ns?.saturating_add(packet.discard_ns.max(0));
                    let duration = to_samples(duration, *rate);
                    u32::try_from(duration).ok().filter(|duration| *duration > 0)
                });
                // Only the end of the last packet can be left out.
                *end_ns = new.duration.filter(|_| packet.discard_ns > 0).map(|duration| {
                    let end = rescale(time + i64::from(duration), *rate, NANOSECONDS);
                    end.saturating_sub(packet.discard_ns)
                });
                new
            }
            Content::Text { codec, timescale, open } => {
                let start = rescale(packet.time_ns, NANOSECONDS, *timescale);
                if let Some((open_start, data)) = open.take() {
                    push_cue(builder, self.track, codec, &data, [open_start, start])?;
                }
                match packet.duration_ns {
                    Some(duration) => {
                        let end = packet.time_ns.saturating_add(duration);
                        let end = rescale(end, NANOSECONDS, *timescale);
                        push_cue(builder, self.track, codec, data, [start, end])?;
                    }
                    None => *open = Some((start, data.to_vec())),
                }
                self.packet_count += 1;
                return Ok(());
            }
            Content::Events { timescale, has_start } => {
                let start = rescale(packet.time_ns, NANOSECONDS, *timescale);
                // Each event lasts until the next one, and nothing happens before the first one.
                if !*has_start && start > 0 {
                    builder.push(self.track, &NewPacket::new(0, &[0; 2]))?;
                }
                *has_start = true;
                let Some(sample) = cue_to_event(data).and_then(|(kind, text)| to_event_sample(kind, text)) else {
                    return Ok(());
                };
                let duration = rescale(i64::try_from(EVENT_DURATION_NS).unwrap_or(0), NANOSECONDS, *timescale);
                let duration = u32::try_from(duration).unwrap_or(1);
                builder.push(self.track, &NewPacket::new(start, &sample).with_duration(duration))?;
                self.packet_count += 1;
                return Ok(());
            }
        };
        if data.is_empty() {
            return Ok(());
        }
        new.position = position;
        let has_only_keyframes = matches!(
            self.content,
            Content::Sound {
                has_only_keyframes: true,
                ..
            }
        );
        new.is_keyframe = packet.is_keyframe || has_only_keyframes;
        let mut result = builder.push(self.track, &new);
        if matches!(result, Err(BuildError::Format(FormatError::InvalidPacket(_)))) {
            if self.packet_count == 0 {
                // Nothing can be decoded before a packet that is valid.
                return Ok(());
            }
            new.is_keyframe = false;
            result = builder.push(self.track, &new);
        }
        result?;
        if let Content::Video { times_ns, last, .. } = &mut self.content {
            times_ns.push(time_ns);
            *last = (*last).max((time_ns, packet.duration_ns.is_some()));
        }
        self.packet_count += 1;
        Ok(())
    }

    /// Does what needs all the packets. `end_ns` is when the input ends.
    fn finish(&mut self, builder: &mut MovieBuilder, precision_ns: u64, end_ns: Option<i64>) -> Result<(), BuildError> {
        match &mut self.content {
            Content::Video {
                times_ns,
                duration_ns,
                last,
                ..
            } => {
                let times = FrameTimes::new(times_ns, *duration_ns, precision_ns);
                builder.change_times(self.track, times.timescale, |time| times.convert(time))?;
                match (end_ns, *last) {
                    // A recording can end long after its last picture.
                    (Some(end_ns), (last_ns, false)) if end_ns > last_ns => {
                        builder.set_end(self.track, rescale(end_ns, NANOSECONDS, times.timescale))
                    }
                    _ => Ok(()),
                }
            }
            Content::Sound { rate, end_ns, .. } => match end_ns {
                Some(end_ns) => builder.set_end(self.track, to_samples(*end_ns, *rate)),
                None => Ok(()),
            },
            Content::Text { codec, timescale, open } => match open.take() {
                Some((start, data)) => {
                    let end = start.saturating_add(rescale(LAST_TEXT_NS, NANOSECONDS, *timescale));
                    push_cue(builder, self.track, codec, &data, [start, end])
                }
                None => Ok(()),
            },
            Content::Events { .. } => Ok(()),
        }
    }
}

/// Adds a text, if there is something to show.
fn push_cue(
    builder: &mut MovieBuilder,
    track: usize,
    codec: &CodecId,
    data: &[u8],
    [start, end]: [i64; 2],
) -> Result<(), BuildError> {
    match text::to_cue(codec, data, start, end).filter(|_| end > start) {
        Some(cue) => builder.push_cue(track, cue),
        None => Ok(()),
    }
}

fn to_event_sample(kind: &str, text: &str) -> Option<Vec<u8>> {
    let text = [kind, "\n", text].concat();
    let len = u16::try_from(text.len()).ok()?;
    Some([&len.to_be_bytes(), text.as_bytes()].concat())
}

/// Returns the format of a codec without a name in Matroska files, which have its whole description instead.
fn stored_format(track: &Track, kind: MediaKind) -> Result<Option<TrackFormat>, LeftOutReason> {
    let Some(entry) = codecs::quicktime_entry(track.codec_id.as_bytes(), track.codec_private.as_deref()) else {
        return Ok(None);
    };
    let format = TrackFormat::from_entry(kind, entry.to_vec()).map_err(|_| LeftOutReason::Settings)?;
    Ok(Some(format))
}

/// Returns what comes before the texts of a WebVTT file: its name and its styles.
fn webvtt_config(track: &Track) -> Option<Vec<u8>> {
    let header = track.codec_private.as_deref().filter(|header| !header.is_empty())?;
    let has_name = header.starts_with(b"WEBVTT");
    let name: &[u8] = if has_name { b"" } else { b"WEBVTT\n\n" };
    Some([name, header].concat())
}

fn kind_of(track: &Track) -> TrackKind {
    match track.settings {
        TrackSettings::Video(_) => TrackKind::Video,
        TrackSettings::Audio(_) => TrackKind::Audio,
        TrackSettings::Text => TrackKind::Text,
        _ => TrackKind::Other,
    }
}

fn has_alpha(track: &Track) -> bool {
    matches!(&track.settings, TrackSettings::Video(video) if video.has_alpha)
}

/// Adds the chapters, each one followed by those inside it, which an MP4 file cannot have there.
fn add_chapters(list: &mut Vec<Chapter>, chapters: &[xmf_webm::Chapter]) {
    for chapter in chapters.iter().filter(|chapter| !chapter.is_hidden) {
        let title = chapter.titles.first().map(|title| String::from_utf8_lossy(&title.text));
        list.push(Chapter {
            start_ns: chapter.start_ns,
            title: title.unwrap_or_default().into_owned(),
        });
        add_chapters(list, &chapter.chapters);
    }
}

/// Reads the pictures among the files that are inside the input. The other ones are added to `left_out`.
pub(crate) fn read_covers<R: Read + Seek>(
    reader: &mut Reader<R>,
    left_out: &mut Vec<LeftOut>,
) -> Result<Vec<(CoverFormat, Vec<u8>)>, RepackageError> {
    let mut covers = Vec::new();
    let mut left = MAX_COVER_LEN;
    for index in 0..reader.attachments().len() {
        let attachment = &reader.attachments()[index];
        let name = String::from_utf8_lossy(&attachment.name).into_owned();
        let is_picture = attachment.media_type.starts_with(b"image/") && attachment.size <= left;
        let mut data = Vec::new();
        if is_picture {
            data.resize(usize::try_from(attachment.size).unwrap_or(0), 0);
            let len = reader.read_attachment(index, 0, &mut data)?;
            data.truncate(len);
        }
        match CoverFormat::detect(&data) {
            Some(format) => {
                left -= data.len() as u64;
                covers.push((format, data));
            }
            None => left_out.push(LeftOut::Attachment(name)),
        }
    }
    Ok(covers)
}
