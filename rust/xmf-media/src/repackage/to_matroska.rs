//! Makes Matroska and WebM files from MP4 files.

use std::collections::BTreeMap;
use std::io::{Read, Seek, Write};
use std::num::NonZeroU32;

use xmf_bitstream::{aac, flac};
use xmf_mp4::file::{CodecName, Cover, CoverFormat, Cue, CueDecoder, MediaKind, Reader, Track as Mp4Track};
use xmf_webm::{
    Attachment, CodecId, Dimensions, Frame, Muxer, Packet, SegmentHeader, TextKind, Track, TrackKind, TrackNumber,
    TrackSettings, UnsupportedTracks,
};

use super::codecs::{Change, MatroskaCodec};
use super::{codecs, metadata, video, LeftOut, LeftOutReason, RepackageError};
use crate::rewrite::{event_to_cue, EVENT_DURATION_NS};

/// The MP4 reader gives the packets of several tracks in the order of their times, except for those that are less than this apart.
const MAX_DISORDER_NS: i64 = 1_000_000_000;

/// Times of the output are rounded to this.
const PRECISION_NS: i64 = 1_000_000;

/// Sound that a decoder needs before the first one that is right.
const MAX_PRE_ROLL_NS: i64 = 100_000_000;

/// Limit on the texts of all the tracks, which stay in memory.
const MAX_TEXT_LEN: usize = 64 * 1024 * 1024;

/// How many times the packets can be larger than the input.
const MAX_GROWTH: u64 = 4;

/// Sample rates that can be right.
const SAMPLE_RATES: std::ops::RangeInclusive<f64> = 1.0..=10_000_000.0;

/// How to make a Matroska file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct MatroskaOptions {
    /// Whether to make a WebM file, which can only have some codecs: VP8, VP9, AV1, Opus and Vorbis, and WebVTT for the texts.
    pub is_webm: bool,
    /// What to do with a video or a sound that the file cannot have.
    pub unsupported: UnsupportedTracks,
    /// Bytes to keep for the index at the start of the file, so that players can seek before they have all of it. See
    /// [`SegmentHeader::cues_room`].
    pub cues_room: Option<usize>,
    /// ID of the first track. The other tracks follow it, and then the chapters. It should be random, and is so by default, except in browsers:
    /// Rust has no random numbers there.
    pub first_track_uid: Option<NonZeroU32>,
}

/// Writes a Matroska or WebM file from an MP4 or QuickTime file, without decoding anything. Returns the output, and what it does not
/// have.
///
/// - Edit lists become what Matroska has: times, the delay of a sound, and pictures that are not shown. Players that do not know such
///   pictures show them for a moment.
/// - Timed text becomes SRT, or WebVTT in a WebM file. The events of a recording are also kept.
/// - Languages, names, chapters, tags, the date, colours, shape and rotation are kept. Covers become attached files, which a WebM file cannot
///   have.
/// - A codec that has no name in Matroska files is kept with its description of the MP4 file, which some programs know.
/// - Encrypted tracks are left out.
///
/// This changes the position of the reader, and which of its tracks are enabled.
///
/// # Errors
///
/// - [`RepackageError::Unsupported`] when a video or a sound cannot be in the output, unless the options allow to leave it out. Nothing is
///   written.
/// - [`RepackageError::NothingToCopy`] when there is nothing else.
/// - The other ones when a file cannot be read or written.
///
/// # Examples
///
/// ```no_run
/// use std::fs::File;
/// use std::io::BufWriter;
///
/// use xmf_media::{movie_to_matroska, MatroskaOptions};
/// use xmf_mp4::file::Reader;
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let mut reader = Reader::new(File::open("video.mp4")?)?;
/// let output = BufWriter::new(File::create("video.mkv")?);
/// let (_, left_out) = movie_to_matroska(&mut reader, output, MatroskaOptions::default())?;
/// println!("{} things were left out", left_out.len());
/// # Ok(())
/// # }
/// ```
pub fn movie_to_matroska<R: Read + Seek, W: Write + Seek>(
    reader: &mut Reader<R>,
    output: W,
    options: MatroskaOptions,
) -> Result<(W, Vec<LeftOut>), RepackageError> {
    Plan::new(reader, options)?.write(reader, output)
}

/// What a track of the input becomes.
#[derive(Debug, Clone, Copy)]
struct Target {
    track: TrackNumber,
    change: Change,
    content: Content,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Content {
    Video {
        /// Whether pictures can come after later ones, which WebM does not allow.
        is_reordered: bool,
    },
    Sound {
        /// How much earlier than in the output it is played.
        delay_ns: i64,
    },
    Text(CodecName),
    Events,
    /// A video whose packets come from elsewhere.
    Replaced,
}

/// Why a track is not in the output, or that it should not be there.
enum Refusal {
    Reason(LeftOutReason),
    /// It is a track of chapters, which are copied in another way.
    Chapters,
}

impl From<LeftOutReason> for Refusal {
    fn from(reason: LeftOutReason) -> Self {
        Self::Reason(reason)
    }
}

/// What is known before the output is created.
#[derive(Debug)]
pub(crate) struct Plan {
    pub(crate) header: SegmentHeader,
    targets: Vec<Option<Target>>,
    pub(crate) left_out: Vec<LeftOut>,
}

impl Plan {
    pub(super) fn new<R: Read + Seek>(
        reader: &mut Reader<R>,
        options: MatroskaOptions,
    ) -> Result<Self, RepackageError> {
        Self::with_video(reader, options, None)
    }

    /// Does the same, but leaves out the packets of the track with the ID `replaced`, which must be a video. Its codec in the header has
    /// to be replaced too.
    pub(crate) fn with_video<R: Read + Seek>(
        reader: &mut Reader<R>,
        options: MatroskaOptions,
        replaced: Option<u32>,
    ) -> Result<Self, RepackageError> {
        let mut header = SegmentHeader::new("Devolutions Cadeau");
        header.is_matroska = !options.is_webm;
        header.cues_room = options.cues_room;
        header.has_only_keyframe_cues = true;
        header.has_sorted_blocks = true;
        header.has_event_list = true;
        header.date_utc_ns = reader.info().created.and_then(metadata::date_to_matroska);
        metadata::add_tags(&mut header, reader.tags());
        for chapter in reader.read_chapters()? {
            header
                .chapters
                .push(xmf_webm::Chapter::new(chapter.start_ns, &chapter.title));
        }
        let mut left_out = Vec::new();
        let mut targets = Vec::with_capacity(reader.tracks().len());
        let mut uids = options.first_track_uid.map(|first| u64::from(first.get())..);
        let mut next_uid = || uids.as_mut().and_then(Iterator::next);
        for position in 0..reader.tracks().len() {
            let track = if replaced == Some(reader.tracks()[position].id) {
                replaced_track(reader, position)
            } else {
                let first = first_packet(reader, position)?;
                new_track(reader, position, &first, options.is_webm)
            };
            let target = match track {
                Ok((mut track, change, content)) => {
                    track.uid = next_uid();
                    Some(Target {
                        track: header.add_track(track)?,
                        change,
                        content,
                    })
                }
                Err(Refusal::Chapters) => None,
                Err(Refusal::Reason(reason)) => {
                    let track = &reader.tracks()[position];
                    left_out.push(LeftOut::Track {
                        number: track.id.into(),
                        kind: kind_of(track),
                        codec: name_of(track),
                        reason,
                    });
                    None
                }
            };
            targets.push(target);
        }
        for chapter in &mut header.chapters {
            chapter.uid = next_uid();
        }
        if options.is_webm && !reader.covers().is_empty() {
            left_out.push(LeftOut::Covers);
        }
        if options.unsupported == UnsupportedTracks::Refuse && left_out.iter().any(LeftOut::is_refused) {
            return Err(RepackageError::Unsupported(left_out));
        }
        if targets.iter().all(Option::is_none) {
            return Err(RepackageError::NothingToCopy);
        }
        Ok(Self {
            header,
            targets,
            left_out,
        })
    }

    pub(super) fn write<R: Read + Seek, W: Write + Seek>(
        self,
        reader: &mut Reader<R>,
        output: W,
    ) -> Result<(W, Vec<LeftOut>), RepackageError> {
        let texts = self.read_texts(reader)?;
        let is_matroska = self.header.is_matroska;
        let mut muxer = Muxer::new_seekable(output, self.header.clone())?;
        if is_matroska {
            let files = cover_files(reader);
            let attachments: Vec<_> = files.iter().map(|(attachment, _)| attachment.clone()).collect();
            muxer.write_attachments(&attachments, |index, offset, buffer| {
                Ok(read_file(&files, index, offset, buffer))
            })?;
        }
        let mut count = 0u64;
        self.read_all(reader, texts, |packet| {
            count += 1;
            Ok::<_, RepackageError>(muxer.write_packet(packet)?)
        })?;
        if count == 0 {
            return Err(RepackageError::NothingToCopy);
        }
        muxer.set_end(reader.duration_ns());
        Ok((muxer.finalize()?, self.left_out))
    }

    /// Returns the number of the track whose packets come from elsewhere.
    pub(crate) fn replaced_track(&self) -> Option<TrackNumber> {
        let mut targets = self.targets.iter().flatten();
        let replaced = targets.find(|target| target.content == Content::Replaced);
        replaced.map(|target| target.track)
    }

    /// Gives all the packets of the output, in their order.
    pub(crate) fn read_packets<R: Read + Seek, E: From<RepackageError>>(
        &self,
        reader: &mut Reader<R>,
        take: impl FnMut(Packet<'_>) -> Result<(), E>,
    ) -> Result<(), E> {
        let texts = self.read_texts(reader)?;
        self.read_all(reader, texts, take)
    }

    /// Reads the texts, and fails if the output would be too large.
    fn read_texts<R: Read + Seek>(&self, reader: &mut Reader<R>) -> Result<Waiting, RepackageError> {
        let copied = self
            .targets
            .iter()
            .zip(reader.tracks())
            .filter(|(target, _)| target.is_some());
        let len = copied.fold(0u64, |sum, (_, track)| sum.saturating_add(track.data_len()));
        if len > reader.input_len().saturating_mul(MAX_GROWTH) {
            return Err(RepackageError::TooLarge);
        }
        let mut waiting = Waiting::default();
        for (target, text) in read_texts(reader, &self.targets)? {
            waiting.push(text.start_ns, target, text.into_packet(&self.header, target));
        }
        Ok(waiting)
    }

    fn read_all<R: Read + Seek, E: From<RepackageError>>(
        &self,
        reader: &mut Reader<R>,
        mut waiting: Waiting,
        take: impl FnMut(Packet<'_>) -> Result<(), E>,
    ) -> Result<(), E> {
        let mut output = Output { take, last_ns: 0 };
        for (position, target) in self.targets.iter().enumerate() {
            let has_packets = matches!(
                target.map(|target| target.content),
                Some(Content::Video { .. } | Content::Sound { .. })
            );
            reader.set_track_enabled(position, has_packets);
        }
        let track_ends: Vec<_> = (0..self.targets.len())
            .map(|track| reader.end_ns(track).unwrap_or(i64::MAX))
            .collect();
        // The durations of an edit list are rounded.
        let edit_precision_ns = 2_000_000_000 / i64::from(reader.info().timescale.max(1)) + 1;
        reader.rewind();
        loop {
            let Some(packet) = reader.next_packet().map_err(RepackageError::from)? else {
                break;
            };
            let Some(target) = self.targets.get(packet.track).copied().flatten() else {
                continue;
            };
            let time_ns = packet.presentation_ns;
            let end_ns = track_ends[packet.track];
            let mut new = OwnedPacket {
                time_ns,
                duration_ns: None,
                is_keyframe: packet.is_keyframe,
                is_invisible: false,
                discard_ns: None,
                data: target.change.apply(packet.data),
            };
            let (track, duration) = (packet.track, packet.duration);
            let (presentation_time, decode_time) = (packet.presentation_time, packet.decode_time);
            let is_hidden = packet.is_hidden;
            let to_ns = |time: i64| reader.tracks()[track].to_ns(time);
            let decode_ns = to_ns(decode_time);
            let key_ns = match target.content {
                Content::Video { is_reordered } => {
                    if is_hidden && !is_reordered && time_ns >= end_ns {
                        continue;
                    }
                    new.is_invisible = is_hidden;
                    if is_reordered {
                        decode_ns
                    } else {
                        time_ns
                    }
                }
                Content::Sound { delay_ns } => {
                    new.time_ns = time_ns.saturating_add(delay_ns);
                    if new.time_ns < 0 || is_hidden && time_ns >= 0 {
                        continue;
                    }
                    let packet_end_ns = to_ns(presentation_time.saturating_add(duration.into()));
                    let discard_ns = packet_end_ns.saturating_sub(end_ns);
                    new.discard_ns = Some(discard_ns).filter(|discard| *discard > edit_precision_ns);
                    new.time_ns
                }
                Content::Text(_) | Content::Events | Content::Replaced => continue,
            };
            waiting.push(key_ns, target, new);
            waiting.write_until(decode_ns.saturating_sub(MAX_DISORDER_NS), &mut output)?;
        }
        waiting.write_until(i64::MAX, &mut output)
    }
}

/// Returns the start of the first packet of a track, if this tells what the file does not.
fn first_packet<R: Read + Seek>(reader: &mut Reader<R>, position: usize) -> Result<Vec<u8>, RepackageError> {
    const HEADER_LEN: usize = 4;

    let track = &reader.tracks()[position];
    let codec = track.entries.first().map(xmf_mp4::file::SampleEntry::codec);
    if track.is_external() || !matches!(codec, Some(CodecName::Mp3 | CodecName::Mp2)) {
        return Ok(Vec::new());
    }
    for other in 0..reader.tracks().len() {
        reader.set_track_enabled(other, other == position);
    }
    reader.rewind();
    let packet = reader.next_packet()?.map_or(&[][..], |packet| packet.data);
    Ok(packet[..packet.len().min(HEADER_LEN)].to_vec())
}

/// Returns the covers as Matroska files have them, with their content: the name tells programs which one to show.
pub(crate) fn cover_files<R: Read + Seek>(reader: &Reader<R>) -> Vec<(Attachment, Vec<u8>)> {
    let new = |(number, cover): (usize, Cover<'_>)| {
        let extension = match cover.format {
            CoverFormat::Png => "png",
            CoverFormat::Bmp => "bmp",
            _ => "jpg",
        };
        let name = match number {
            1 => format!("cover.{extension}"),
            _ => format!("cover_{number}.{extension}"),
        };
        let attachment = Attachment::new(&name, cover.format.mime_type(), cover.data.len() as u64);
        (attachment, cover.data.to_vec())
    };
    (1..).zip(reader.covers()).map(new).collect()
}

/// Reads a part of a file that is in memory, for a function that writes attached files. Returns its length.
pub(crate) fn read_file(files: &[(Attachment, Vec<u8>)], index: usize, offset: u64, buffer: &mut [u8]) -> usize {
    let start = usize::try_from(offset).unwrap_or(usize::MAX);
    let rest = files.get(index).and_then(|(_, data)| data.get(start..));
    let data = rest.unwrap_or_default();
    let len = data.len().min(buffer.len());
    buffer[..len].copy_from_slice(&data[..len]);
    len
}

/// Returns the track of the output for a track of the input.
fn new_track<R: Read + Seek>(
    reader: &Reader<R>,
    position: usize,
    first: &[u8],
    is_webm: bool,
) -> Result<(Track, Change, Content), Refusal> {
    let input = &reader.tracks()[position];
    if input.is_external() {
        return Err(LeftOutReason::External.into());
    }
    let entry = input.entries.first().ok_or(LeftOutReason::Settings)?;
    if input.entries.iter().any(xmf_mp4::file::SampleEntry::is_encrypted) {
        return Err(LeftOutReason::Encrypted.into());
    }
    let codec = entry.codec();
    if input.entries.iter().any(|other| other.codec() != codec) {
        return Err(LeftOutReason::Changes.into());
    }
    let (mut track, change, content) = match input.kind {
        MediaKind::Video => video_track(reader, position, codec)?,
        MediaKind::Audio => sound_track(reader, position, first, codec)?,
        _ => {
            let is_chapters = |(kind, tracks): &([u8; 4], Vec<u32>)| kind == b"chap" && tracks.contains(&input.id);
            if reader
                .tracks()
                .iter()
                .flat_map(|track| &track.references)
                .any(is_chapters)
            {
                return Err(Refusal::Chapters);
            }
            let (track, content) = match codec {
                CodecName::TimedText if input.handler_name == "Events" => {
                    (Track::text(TextKind::Metadata), Content::Events)
                }
                CodecName::TimedText | CodecName::QuickTimeText if !is_webm => (Track::srt(), Content::Text(codec)),
                CodecName::TimedText | CodecName::QuickTimeText | CodecName::WebVtt => {
                    (Track::text(TextKind::Subtitles), Content::Text(codec))
                }
                _ => return Err(LeftOutReason::Codec.into()),
            };
            (track, Change::Nothing, content)
        }
    };
    let is_for_webm = !matches!(track.codec_id, CodecId::Other(_) | CodecId::Srt);
    if is_webm && !is_for_webm {
        return Err(LeftOutReason::Codec.into());
    }
    describe(&mut track, input);
    Ok((track, change, content))
}

/// Sets what a track of any kind has.
fn describe(track: &mut Track, input: &Mp4Track) {
    metadata::set_language(track, input.language.as_deref());
    track.name = input.name.as_deref().map(|name| name.as_bytes().to_vec());
    track.is_default &= input.is_enabled;
    metadata::set_roles(track, &input.roles());
}

/// Returns a track for a video that will have another codec, and maybe another size.
fn replaced_track<R: Read + Seek>(reader: &Reader<R>, position: usize) -> Result<(Track, Change, Content), Refusal> {
    let input = &reader.tracks()[position];
    let entry = input.entries.first().ok_or(LeftOutReason::Settings)?;
    let size = entry.dimensions().filter(|size| size.width > 0 && size.height > 0);
    let size = size.ok_or(LeftOutReason::Settings)?;
    let mut track = Track::video(CodecId::Vp8, Dimensions::new(size.width, size.height));
    if let TrackSettings::Video(settings) = &mut track.settings {
        video::set_from_mp4(settings, input, entry);
    }
    describe(&mut track, input);
    Ok((track, Change::Nothing, Content::Replaced))
}

fn video_track<R: Read + Seek>(
    reader: &Reader<R>,
    position: usize,
    codec: CodecName,
) -> Result<(Track, Change, Content), LeftOutReason> {
    let input = &reader.tracks()[position];
    let entry = input.entries.first().ok_or(LeftOutReason::Settings)?;
    // These have all their settings in the key frames.
    let is_self_contained = matches!(codec, CodecName::Vp8 | CodecName::Vp9 | CodecName::Av1);
    let MatroskaCodec {
        id,
        private_data,
        change,
    } = matroska_codec(input, &[], is_self_contained)?;
    let size = entry.dimensions().filter(|size| size.width > 0 && size.height > 0);
    let size = size.ok_or(LeftOutReason::Settings)?;
    let mut track = Track::video(
        CodecId::from(id.as_bytes().to_vec()),
        Dimensions::new(size.width, size.height),
    );
    track.codec_private = private_data;
    if codec == CodecName::Av1 && track.codec_private.is_none() {
        return Err(LeftOutReason::Settings);
    }
    if let TrackSettings::Video(settings) = &mut track.settings {
        video::set_from_mp4(settings, input, entry);
    }
    track.default_duration_ns = packet_duration_ns(reader, position);
    let content = Content::Video {
        is_reordered: !is_self_contained,
    };
    Ok((track, change, content))
}

fn sound_track<R: Read + Seek>(
    reader: &Reader<R>,
    position: usize,
    first: &[u8],
    codec: CodecName,
) -> Result<(Track, Change, Content), LeftOutReason> {
    /// What Opus needs to decode before the sound is right.
    const OPUS_PRE_ROLL_NS: u64 = 80_000_000;

    let input = &reader.tracks()[position];
    let entry = input.entries.first().ok_or(LeftOutReason::Settings)?;
    let MatroskaCodec {
        id,
        private_data,
        change,
    } = matroska_codec(input, first, false)?;
    let settings = entry.audio().ok_or(LeftOutReason::Settings)?;
    let (mut rate, mut channels) = (settings.sample_rate, settings.channels);
    let mut output_rate = None;
    match codec {
        CodecName::Opus => rate = 48_000.0,
        CodecName::Aac => {
            if let Some(aac) = private_data.as_deref().and_then(aac::Config::parse) {
                let core = f64::from(aac.sample_rate);
                // An extension doubles it.
                let output = aac.output_sample_rate.map_or(rate, f64::from);
                output_rate = Some(output).filter(|rate| *rate > core && SAMPLE_RATES.contains(rate));
                rate = core;
                channels = aac.channels.map_or(channels, |count| channels.max(count.into()));
            }
        }
        CodecName::Flac => {
            // The field of the MP4 file is too small for some rates.
            if let Some(info) = private_data.as_deref().and_then(flac::StreamInfo::parse) {
                rate = info.sample_rate.into();
                channels = info.channels.into();
            }
        }
        _ => {}
    }
    if !SAMPLE_RATES.contains(&rate) {
        return Err(LeftOutReason::Settings);
    }
    #[allow(clippy::cast_possible_truncation)] // All the usual rates are exact.
    let to_f32 = |rate: f64| rate as f32;
    let id = CodecId::from(id.as_bytes().to_vec());
    let mut track = Track::audio(id, to_f32(rate), channels.max(1));
    if let TrackSettings::Audio(audio) = &mut track.settings {
        audio.output_sampling_frequency = output_rate.map(to_f32);
        audio.bit_depth = match codec {
            CodecName::ALaw | CodecName::MuLaw => Some(8),
            CodecName::Pcm(_) | CodecName::Flac | CodecName::Alac => {
                Some(settings.bits_per_sample).filter(|bits| *bits > 0)
            }
            _ => None,
        };
    }
    // What is before the start is decoded, and a player removes it.
    let mut times = reader.first_times(position).map(|time| input.to_ns(time));
    let first_ns = times.find(|time| *time >= -MAX_PRE_ROLL_NS).unwrap_or(0);
    let mut delay_ns = first_ns.saturating_neg().max(0);
    if codec == CodecName::Opus {
        let skipped = private_data.as_deref().and_then(|head| head.get(10..12));
        let skipped = skipped.map_or(0, |skipped| u16::from_le_bytes([skipped[0], skipped[1]]));
        // Browsers refuse a file where both are not the same.
        let skipped_ns = (i64::from(skipped) * 1_000_000 + 24) / 48;
        if delay_ns <= skipped_ns {
            delay_ns = skipped_ns;
        }
        track.seek_pre_roll_ns = OPUS_PRE_ROLL_NS;
    }
    track.codec_private = private_data;
    track.default_duration_ns = packet_duration_ns(reader, position);
    track.codec_delay_ns = delay_ns.unsigned_abs();
    Ok((track, change, Content::Sound { delay_ns }))
}

/// Returns how long the packets of a track last, if it is the same for all of them.
fn packet_duration_ns<R: Read + Seek>(reader: &Reader<R>, position: usize) -> Option<u64> {
    let duration = reader.packet_duration(position)?;
    let duration_ns = reader.tracks()[position].to_ns(duration.into());
    u64::try_from(duration_ns).ok()
}

/// Returns the codec as a Matroska file has it. Only the first settings are in the output.
fn matroska_codec(track: &Mp4Track, first: &[u8], is_self_contained: bool) -> Result<MatroskaCodec, LeftOutReason> {
    let entry = track.entries.first().ok_or(LeftOutReason::Settings)?;
    let codec = codecs::to_matroska(entry, first).ok_or(LeftOutReason::Settings)?;
    let has_changes = track
        .entries
        .iter()
        .any(|other| other.decoder_config() != entry.decoder_config());
    if has_changes && !is_self_contained {
        return Err(LeftOutReason::Changes);
    }
    Ok(codec)
}

pub(super) fn kind_of(track: &Mp4Track) -> TrackKind {
    match track.kind {
        MediaKind::Video => TrackKind::Video,
        MediaKind::Audio => TrackKind::Audio,
        MediaKind::Text => TrackKind::Text,
        _ => TrackKind::Other,
    }
}

/// Returns the name of the codec, or its type if it is not known.
pub(super) fn name_of(track: &Mp4Track) -> String {
    match track.entries.first() {
        Some(entry) if entry.codec() == CodecName::Unknown => String::from_utf8_lossy(&entry.format()).into_owned(),
        Some(entry) => entry.codec().to_string(),
        None => String::from_utf8_lossy(&track.handler).into_owned(),
    }
}

/// A text, whose end is known.
struct Text {
    start_ns: i64,
    end_ns: i64,
    codec: CodecName,
    cue: Cue,
    /// Whether the data is ready, for an event.
    event: Option<Vec<u8>>,
}

impl Text {
    fn into_packet(self, header: &SegmentHeader, target: Target) -> OwnedPacket {
        let is_srt = header
            .track(target.track)
            .is_some_and(|track| track.codec_id == CodecId::Srt);
        let data = match self.event {
            Some(data) => data,
            None if is_srt => self.cue.text.into_bytes(),
            None => {
                let to_line = |line: &str| line.replace(['\r', '\n'], " ");
                let text = self.cue.to_webvtt(self.codec);
                [&to_line(&self.cue.id), "\n", &to_line(&self.cue.settings), "\n", &text]
                    .concat()
                    .into_bytes()
            }
        };
        OwnedPacket {
            time_ns: self.start_ns,
            duration_ns: u64::try_from(self.end_ns - self.start_ns).ok(),
            is_keyframe: true,
            is_invisible: false,
            discard_ns: None,
            data,
        }
    }
}

/// Reads all the texts: they must be in the order of their starts, but their ends come later in the input.
fn read_texts<R: Read + Seek>(
    reader: &mut Reader<R>,
    targets: &[Option<Target>],
) -> Result<Vec<(Target, Text)>, RepackageError> {
    let mut decoders = Vec::with_capacity(targets.len());
    for (position, target) in targets.iter().enumerate() {
        let decoder = match target.map(|target| target.content) {
            Some(Content::Text(codec)) => CueDecoder::new(codec),
            _ => None,
        };
        let is_text = matches!(
            target.map(|target| target.content),
            Some(Content::Text(_) | Content::Events)
        );
        reader.set_track_enabled(position, is_text);
        decoders.push(decoder);
    }
    let mut texts = Vec::new();
    let mut len = 0;
    reader.rewind();
    while let Some(packet) = reader.next_packet()? {
        let track = packet.track;
        let Some(target) = targets.get(track).copied().flatten() else {
            continue;
        };
        if packet.is_hidden {
            continue;
        }
        let start = packet.presentation_time;
        let end = start.saturating_add(packet.duration.into());
        let (cues, codec) = match (&mut decoders[track], target.content) {
            (Some(decoder), Content::Text(codec)) => (decoder.push(start, end, packet.data), codec),
            _ => {
                if let Some((kind, text)) = event_of(packet.data) {
                    let data = event_to_cue(kind, text);
                    len += data.len();
                    let start_ns = packet.presentation_ns.max(0);
                    let text = Text {
                        start_ns,
                        end_ns: start_ns.saturating_add(i64::try_from(EVENT_DURATION_NS).unwrap_or(0)),
                        codec: CodecName::TimedText,
                        cue: Cue::default(),
                        event: Some(data),
                    };
                    texts.push((target, text));
                }
                continue;
            }
        };
        let track = &reader.tracks()[track];
        for cue in cues {
            len += cue.text.len();
            texts.extend(to_text(track, codec, cue).map(|text| (target, text)));
        }
        if len > MAX_TEXT_LEN {
            return Err(RepackageError::TooLarge);
        }
    }
    for ((track, target), decoder) in reader.tracks().iter().zip(targets).zip(&mut decoders) {
        if let (Some(target), Some(decoder)) = (target, decoder) {
            let Content::Text(codec) = target.content else {
                continue;
            };
            let cues = decoder.finish().into_iter();
            texts.extend(cues.filter_map(|cue| Some((*target, to_text(track, codec, cue)?))));
        }
    }
    Ok(texts)
}

/// Returns the kind and the text of an event of a recording.
fn event_of(sample: &[u8]) -> Option<(&str, &str)> {
    let (len, rest) = (sample.get(..2)?, sample.get(2..)?);
    let text = rest.get(..usize::from(u16::from_be_bytes([len[0], len[1]])))?;
    let (kind, text) = std::str::from_utf8(text).ok()?.split_once('\n')?;
    (!kind.is_empty() && !kind.contains('\r')).then_some((kind, text))
}

fn to_text(track: &Mp4Track, codec: CodecName, cue: Cue) -> Option<Text> {
    let start_ns = track.to_ns(cue.start).max(0);
    let end_ns = track.to_ns(cue.end);
    (end_ns > start_ns).then_some(Text {
        start_ns,
        end_ns,
        codec,
        cue,
        event: None,
    })
}

/// Packet that can be written once the other tracks are as far.
#[derive(Debug)]
struct OwnedPacket {
    time_ns: i64,
    duration_ns: Option<u64>,
    is_keyframe: bool,
    is_invisible: bool,
    discard_ns: Option<i64>,
    data: Vec<u8>,
}

/// Packets by their place in the output: a time, then the order in which they came.
#[derive(Debug, Default)]
struct Waiting {
    packets: BTreeMap<(i64, u64), (Target, OwnedPacket)>,
    count: u64,
}

impl Waiting {
    fn push(&mut self, key_ns: i64, target: Target, packet: OwnedPacket) {
        self.packets.insert((key_ns, self.count), (target, packet));
        self.count += 1;
    }

    fn write_until<E>(
        &mut self,
        time_ns: i64,
        output: &mut Output<impl FnMut(Packet<'_>) -> Result<(), E>>,
    ) -> Result<(), E> {
        while let Some(entry) = self.packets.first_entry() {
            if entry.key().0 > time_ns {
                break;
            }
            let (target, packet) = entry.remove();
            output.write(target, &packet)?;
        }
        Ok(())
    }
}

/// Gives the packets in the form that they have in the file.
struct Output<F> {
    take: F,
    /// Time of the last packet that had to be after the others.
    last_ns: i64,
}

impl<E, F: FnMut(Packet<'_>) -> Result<(), E>> Output<F> {
    fn write(&mut self, target: Target, packet: &OwnedPacket) -> Result<(), E> {
        let rounded = packet.time_ns.max(0).saturating_add(PRECISION_NS / 2) / PRECISION_NS * PRECISION_NS;
        let is_reordered = target.content == Content::Video { is_reordered: true };
        let time_ns = if is_reordered {
            rounded
        } else {
            self.last_ns = self.last_ns.max(rounded);
            self.last_ns
        };
        let mut output = Packet::new(Frame {
            track: target.track,
            timestamp_ns: time_ns.unsigned_abs(),
            is_keyframe: packet.is_keyframe,
            discard_padding_ns: packet.discard_ns,
            data: &packet.data,
        });
        output.duration_ns = packet.duration_ns;
        output.is_invisible = packet.is_invisible;
        (self.take)(output)
    }
}
