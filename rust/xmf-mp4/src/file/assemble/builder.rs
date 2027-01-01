//! Puts packets together into a movie.

use std::io::{Read, Seek};
use std::{error, fmt};

use super::text::{self, Cue};
use super::{FormatError, MediaSettings, TrackFormat};
use crate::file::movie::{common_timescale, Contents, Inputs, MovieTrack, Storage};
use crate::file::protection::Keys;
use crate::file::track::TrackExtras;
use crate::file::{CodecName, Display, Edit, MediaKind, Movie, MovieInfo, SampleEntry, Track, TrackRole};
use crate::index::{NewSample, SampleIndex, MAX_SAMPLES, MAX_SAMPLE_DURATION};
use crate::movie::rescale;
use crate::opus;
use crate::parse::{GroupDescriptions, GroupRuns, ParseError, SampleGroups, Source};

/// Limit on the times, so that no sum of a few of them overflows.
const MAX_TIME: i64 = i64::MAX / 8;

/// Limit on the number of descriptions of a track.
const MAX_ENTRIES: usize = 256;

const MAX_TRACKS: usize = 256;

/// Makes a [`Movie`] from packets that an application has, or that are in another type of file.
///
/// The packets must be in the form that MP4 files have:
///
/// - H.264, HEVC and VVC: units with their size in front of them, and not start codes;
/// - AV1: without temporal delimiters;
/// - AAC: without ADTS headers;
/// - Opus and Vorbis: without Ogg pages.
///
/// This is also how Matroska has them.
///
/// # Examples
///
/// ```
/// use std::io;
///
/// use xmf_mp4::file::{
///     AudioSettings, CodecName, Layout, MovieBuilder, NewPacket, NewTrack, PcmFormat, TrackFormat,
/// };
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// // One second of silence, at 48 kHz.
/// let format = TrackFormat::audio(
///     CodecName::Pcm(PcmFormat::new_integer(16, false)),
///     None,
///     AudioSettings::new(1, 48_000.0),
/// );
/// let mut builder = MovieBuilder::new();
/// let track = builder.add_track(NewTrack::new(format, 48_000))?;
/// builder.push(track, &NewPacket::new(0, &[0; 96_000]).with_duration(48_000))?;
///
/// // Nothing comes from a file here.
/// let file = builder.finish(io::empty())?.write(Vec::new(), Layout::IndexFirst)?;
/// # assert!(file.len() > 96_000);
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Default)]
pub struct MovieBuilder {
    /// The packets that are not in a file.
    memory: Vec<u8>,
    tracks: Vec<PendingTrack>,
}

/// A track to add to a [`MovieBuilder`].
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct NewTrack {
    /// Codec of the packets, and what a decoder must know.
    pub format: TrackFormat,
    /// Units per second of the times.
    pub timescale: u32,
    /// Language, as `eng` or as `en-US`.
    pub language: Option<String>,
    /// Name of the track, for people.
    pub name: Option<String>,
    /// Name of what handles the track, which few programs look at. Without it, it is a usual one. The [events](crate::Muxer::write_event)
    /// of a recording are a track of [`CodecName::TimedText`] for which this is `Events`.
    pub handler_name: Option<String>,
    /// Whether players should use this track by default.
    pub is_enabled: bool,
    /// Tracks of the same group, other than 0, are alternatives, such as languages.
    pub alternate_group: u16,
    /// How much the pictures must turn to the right: 0, 90, 180 or 270 degrees.
    pub rotation: u32,
    /// For whom the track is, or what for.
    pub roles: Vec<TrackRole>,
}

/// A packet to add to a track.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct NewPacket<'a> {
    /// When it is shown, in units of the track. What comes before zero is decoded, but not played.
    pub time: i64,
    /// How long it lasts, in units of the track. Without it, it lasts until the next one.
    pub duration: Option<u32>,
    /// Whether decoding can start here.
    pub is_keyframe: bool,
    /// The content, which must not be empty.
    pub data: &'a [u8],
    /// Where the same bytes are in the input that [`MovieBuilder::finish`] will get. They then do not stay in memory: the movie reads them again
    /// when it is written.
    pub position: Option<u64>,
}

/// Error returned when a movie cannot be made.
#[derive(Debug)]
#[non_exhaustive]
pub enum BuildError {
    /// A track cannot be described.
    Format(FormatError),
    /// The input cannot be read.
    Read(ParseError),
    /// What was given is not valid, for this reason.
    Invalid(&'static str),
}

impl fmt::Display for BuildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Format(_) => write!(f, "a track cannot be in an MP4 file"),
            Self::Read(_) => write!(f, "failed to read the input"),
            Self::Invalid(reason) => write!(f, "cannot make an MP4 file: {reason}"),
        }
    }
}

impl error::Error for BuildError {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        match self {
            Self::Format(error) => Some(error),
            Self::Read(error) => Some(error),
            Self::Invalid(_) => None,
        }
    }
}

impl From<FormatError> for BuildError {
    fn from(error: FormatError) -> Self {
        Self::Format(error)
    }
}

impl From<ParseError> for BuildError {
    fn from(error: ParseError) -> Self {
        Self::Read(error)
    }
}

impl NewTrack {
    /// Creates a track that players use by default, for which nothing else is known.
    #[must_use]
    pub const fn new(format: TrackFormat, timescale: u32) -> Self {
        Self {
            format,
            timescale,
            language: None,
            name: None,
            handler_name: None,
            is_enabled: true,
            alternate_group: 0,
            rotation: 0,
            roles: Vec::new(),
        }
    }
}

impl<'a> NewPacket<'a> {
    /// Creates a packet with which decoding can start.
    #[must_use]
    pub const fn new(time: i64, data: &'a [u8]) -> Self {
        Self {
            time,
            duration: None,
            is_keyframe: true,
            data,
            position: None,
        }
    }

    /// Tells where the packet is in the input.
    #[must_use]
    pub const fn with_position(mut self, position: u64) -> Self {
        self.position = Some(position);
        self
    }

    /// Tells how long it lasts.
    #[must_use]
    pub const fn with_duration(mut self, duration: u32) -> Self {
        self.duration = Some(duration);
        self
    }

    /// Tells whether decoding can start here.
    #[must_use]
    pub const fn with_keyframe(mut self, is_keyframe: bool) -> Self {
        self.is_keyframe = is_keyframe;
        self
    }
}

/// A track whose packets are not all known.
#[derive(Debug)]
struct PendingTrack {
    settings: NewTrack,
    entries: Vec<SampleEntry>,
    packets: Vec<PendingPacket>,
    cues: Vec<Cue>,
    /// The duration of the packet that is shown last, if it is known, and its time.
    last: Option<(i64, Option<u32>)>,
    /// When the track ends, if this is not after its last packet.
    end: Option<i64>,
}

#[derive(Debug, Clone, Copy)]
struct PendingPacket {
    time: i64,
    place: Place,
    len: u32,
    entry: u16,
    is_keyframe: bool,
}

/// Where a packet is.
#[derive(Debug, Clone, Copy)]
enum Place {
    Input(u64),
    /// From the start of the memory of the builder.
    Memory(usize),
}

impl PendingPacket {
    /// Returns the position among the sources of a movie, where the memory follows the input with a byte between them.
    ///
    /// Returns `None` if the packet is not in the input.
    fn position(&self, input_len: u64) -> Option<u64> {
        match self.place {
            Place::Input(position) => {
                let end = position.checked_add(self.len.into())?;
                (end <= input_len).then_some(position)
            }
            Place::Memory(position) => Some(input_len + 1 + position as u64),
        }
    }
}

impl MovieBuilder {
    /// Starts a movie.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a track. Returns its position, which the other functions need.
    ///
    /// # Errors
    ///
    /// Fails for a codec that an MP4 file cannot have, or when its settings are not valid. For some codecs, this is only known with
    /// the first packet.
    pub fn add_track(&mut self, track: NewTrack) -> Result<usize, BuildError> {
        check_timescale(track.timescale)?;
        if self.tracks.len() == MAX_TRACKS {
            return Err(BuildError::Invalid("there are too many tracks"));
        }
        let entries = if track.format.needs_packet() {
            Vec::new()
        } else {
            vec![track.format.entry(&[])?]
        };
        self.tracks.push(PendingTrack {
            settings: track,
            entries,
            packets: Vec::new(),
            cues: Vec::new(),
            last: None,
            end: None,
        });
        Ok(self.tracks.len() - 1)
    }

    /// Adds a packet to a track. They must come in the order of decoding. Their times can go back, for pictures that need later ones.
    ///
    /// # Errors
    ///
    /// Fails if the packet cannot be in the file. The builder is then as before.
    pub fn push(&mut self, track: usize, packet: &NewPacket<'_>) -> Result<(), BuildError> {
        let pending = self.tracks.get_mut(track).ok_or(NO_TRACK)?;
        let Some(len) = u32::try_from(packet.data.len()).ok().filter(|len| *len > 0) else {
            return Err(BuildError::Invalid("a packet is empty or too large"));
        };
        if !(-MAX_TIME..=MAX_TIME).contains(&packet.time) {
            return Err(TIME_TOO_LARGE);
        }
        if pending.packets.len() == MAX_SAMPLES {
            return Err(BuildError::Invalid("there are too many packets"));
        }
        let format = &pending.settings.format;
        if pending.entries.is_empty() || packet.is_keyframe && format.follows_key_frames() {
            let entry = format.entry(packet.data)?;
            if pending.entries.last() != Some(&entry) {
                if pending.entries.len() == MAX_ENTRIES {
                    return Err(BuildError::Invalid("the settings of a track change too often"));
                }
                pending.entries.push(entry);
            }
        }
        let place = match packet.position {
            Some(position) => Place::Input(position),
            None => {
                let start = self.memory.len();
                self.memory.extend_from_slice(packet.data);
                Place::Memory(start)
            }
        };
        if pending.last.map_or(true, |(time, _)| packet.time >= time) {
            pending.last = Some((packet.time, packet.duration));
        }
        pending.packets.push(PendingPacket {
            time: packet.time,
            place,
            len,
            entry: u16::try_from(pending.entries.len() - 1).unwrap_or(0),
            is_keyframe: packet.is_keyframe,
        });
        Ok(())
    }

    /// Adds a text to a track of texts. They can be in any order, and at the same time.
    ///
    /// # Errors
    ///
    /// Fails if this is not a track of texts, or if the times are not valid.
    pub fn push_cue(&mut self, track: usize, cue: Cue) -> Result<(), BuildError> {
        let pending = self.tracks.get_mut(track).ok_or(NO_TRACK)?;
        if pending.settings.format.settings != MediaSettings::Text {
            return Err(BuildError::Invalid("only a track of texts can have texts"));
        }
        if !(0..=MAX_TIME).contains(&cue.start) || !(0..=MAX_TIME).contains(&cue.end) {
            return Err(BuildError::Invalid("the time of a text is not valid"));
        }
        pending.cues.push(cue);
        Ok(())
    }

    /// Tells when a track ends, in units of the track, when the end of its last packets must not be played, or when the last one has no duration.
    ///
    /// # Errors
    ///
    /// Fails if there is no such track.
    pub fn set_end(&mut self, track: usize, time: i64) -> Result<(), BuildError> {
        let pending = self.tracks.get_mut(track).ok_or(NO_TRACK)?;
        pending.end = Some(time.clamp(0, MAX_TIME));
        Ok(())
    }

    /// Changes the time scale of a track, and all the times that were given for it.
    ///
    /// This allows to choose them once the times of all the packets are known. `change` gets each time in the old units, and returns it in the new
    /// ones. It must keep their order.
    ///
    /// # Errors
    ///
    /// Fails if there is no such track, or if the new time scale or a new time is not valid. The track is then as before.
    pub fn change_times(
        &mut self,
        track: usize,
        timescale: u32,
        mut change: impl FnMut(i64) -> i64,
    ) -> Result<(), BuildError> {
        check_timescale(timescale)?;
        let pending = self.tracks.get_mut(track).ok_or(NO_TRACK)?;
        let mut change = |time: i64| {
            let time = change(time);
            let is_valid = (-MAX_TIME..=MAX_TIME).contains(&time);
            is_valid.then_some(time).ok_or(TIME_TOO_LARGE)
        };
        let change_all = |times: &mut dyn Iterator<Item = i64>,
                          change: &mut dyn FnMut(i64) -> Result<i64, BuildError>| {
            times.map(change).collect::<Result<Vec<_>, _>>()
        };
        let times = change_all(&mut pending.packets.iter().map(|packet| packet.time), &mut change)?;
        let cues = pending.cues.iter().flat_map(|cue| [cue.start, cue.end]);
        let cue_times = change_all(&mut cues.into_iter(), &mut change)?;
        let last = match pending.last {
            Some((time, duration)) => {
                let (start, end) = (
                    change(time)?,
                    change(time.saturating_add(duration.unwrap_or(0).into()))?,
                );
                let duration = duration.map(|_| u32::try_from(end - start).map_err(|_| TIMES_TOO_FAR));
                Some((start, duration.transpose()?))
            }
            None => None,
        };
        let end = pending.end.map(change).transpose()?;

        for (packet, time) in pending.packets.iter_mut().zip(times) {
            packet.time = time;
        }
        for (cue, times) in pending.cues.iter_mut().zip(cue_times.chunks_exact(2)) {
            (cue.start, cue.end) = (times[0].max(0), times[1].max(0));
        }
        (pending.last, pending.end) = (last, end);
        pending.settings.timescale = timescale;
        Ok(())
    }

    /// Returns the movie, which can be written. The tracks without packets are left out, except those of texts.
    ///
    /// # Errors
    ///
    /// Fails if the times are too far from each other, if the texts are too long, and if a packet is not in the input.
    pub fn finish<R: Read + Seek>(mut self, input: R) -> Result<Movie<R>, BuildError> {
        let source = Source::new(input)?;
        for track in &mut self.tracks {
            if !track.cues.is_empty() {
                track.add_texts(&mut self.memory)?;
            }
        }
        let is_used =
            |track: &PendingTrack| !track.packets.is_empty() || track.settings.format.settings == MediaSettings::Text;
        self.tracks.retain(is_used);
        let timescale = common_timescale(self.tracks.iter().map(|track| track.settings.timescale));
        let screen = self.tracks.iter().find_map(PendingTrack::display_size);
        let mut info = MovieInfo {
            major_brand: Some(*b"isom"),
            compatible_brands: vec![*b"isom", *b"iso2"],
            timescale,
            ..MovieInfo::default()
        };
        let mut tracks = Vec::with_capacity(self.tracks.len());
        for (number, track) in (1..).zip(self.tracks) {
            let brand = match track.settings.format.codec {
                CodecName::H264 => Some(*b"avc1"),
                CodecName::Av1 => Some(*b"av01"),
                _ => None,
            };
            let brands = &mut info.compatible_brands;
            brands.extend(brand.filter(|brand| !brands.contains(brand)));
            tracks.push(track.finish(number, timescale, screen, source.len())?);
        }
        info.compatible_brands.push(*b"mp41");
        let memory_start = source.len() + 1;
        let mut sources = vec![(0, Storage::File(source))];
        if !self.memory.is_empty() {
            sources.push((memory_start, Storage::Memory(self.memory)));
        }
        let contents = Contents {
            info,
            extras: Vec::new(),
            tracks,
            keys: Keys::default(),
            new_protection: None,
        };
        Ok(Movie {
            inputs: Inputs::new(sources),
            contents,
        })
    }
}

fn check_timescale(timescale: u32) -> Result<(), BuildError> {
    if timescale == 0 || i32::try_from(timescale).is_err() {
        return Err(BuildError::Invalid("the time scale of a track is not valid"));
    }
    Ok(())
}

const TIME_TOO_LARGE: BuildError = BuildError::Invalid("the time of a packet is too large");

const NO_TRACK: BuildError = BuildError::Invalid("there is no such track");

const TIMES_TOO_FAR: BuildError = BuildError::Invalid("two packets are too far from each other");

impl PendingTrack {
    /// Adds the packets that show the texts. Those of the format are made in `memory`.
    fn add_texts(&mut self, memory: &mut Vec<u8>) -> Result<(), BuildError> {
        let codec = self.settings.format.codec;
        let packets = text::packets(codec, std::mem::take(&mut self.cues));
        let packets = packets.ok_or(BuildError::Invalid("the texts are too long"))?;
        for (start, end, packet) in packets {
            self.last = Some((start, u32::try_from(end - start).ok()));
            self.packets.push(PendingPacket {
                time: start,
                place: Place::Memory(memory.len()),
                len: u32::try_from(packet.len()).map_err(|_| TIMES_TOO_FAR)?,
                entry: 0,
                is_keyframe: true,
            });
            memory.extend_from_slice(&packet);
        }
        Ok(())
    }

    /// Returns the size at which the pictures are shown, before they turn.
    fn display_size(&self) -> Option<(u32, u32)> {
        let MediaSettings::Video(settings) = &self.settings.format.settings else {
            return None;
        };
        let (width, height) = (settings.size.width, settings.size.height);
        let width = match settings.pixel_aspect_ratio {
            Some((x, y)) if y > 0 => rescale(width.into(), y, x),
            _ => width.into(),
        };
        let limit = |size: u64| u32::try_from(size.min(u16::MAX.into())).unwrap_or(0);
        Some((limit(width), limit(height.into())))
    }

    fn display(&self, screen: Option<(u32, u32)>) -> Display {
        const ONE: i32 = 1 << 16;
        const LAST_ONE: i32 = 1 << 30;

        let fixed = |size: u32| i32::try_from(size << 15).unwrap_or(0).saturating_mul(2);
        let (size, matrix) = match (self.display_size(), screen, self.settings.format.codec) {
            (Some((width, height)), ..) => {
                let (w, h) = (fixed(width), fixed(height));
                let matrix = match self.settings.rotation {
                    90 => [0, ONE, 0, -ONE, 0, 0, h, 0, LAST_ONE],
                    180 => [-ONE, 0, 0, 0, -ONE, 0, w, h, LAST_ONE],
                    270 => [0, -ONE, 0, ONE, 0, 0, 0, w, LAST_ONE],
                    _ => [ONE, 0, 0, 0, ONE, 0, 0, 0, LAST_ONE],
                };
                ((width, height), matrix)
            }
            // Some players need to know where the texts are: here, at the bottom of the pictures.
            (None, Some((width, height)), CodecName::TimedText) => {
                let text_height = (height / 6).max(height.min(60));
                let top = fixed(height - text_height);
                ((width, text_height), [ONE, 0, 0, 0, ONE, 0, 0, top, LAST_ONE])
            }
            _ => ((0, 0), [ONE, 0, 0, 0, ONE, 0, 0, 0, LAST_ONE]),
        };
        Display {
            matrix,
            width: size.0 << 16,
            height: size.1 << 16,
        }
    }

    fn finish(
        self,
        number: u32,
        movie_timescale: u32,
        screen: Option<(u32, u32)>,
        input_len: u64,
    ) -> Result<MovieTrack, BuildError> {
        let kind = self.settings.format.kind();
        let codec = self.settings.format.codec;
        let (index, schedule) = self.index(input_len)?;
        let to_movie = |time: i64| rescale(time.unsigned_abs(), self.settings.timescale, movie_timescale);
        let mut edits = Vec::new();
        if let Some(Schedule { start, media_time, end }) = schedule {
            if start > 0 {
                edits.push(Edit::nothing(to_movie(start)));
            }
            if start > 0 || media_time > 0 || self.end.is_some() {
                edits.push(Edit::new(to_movie(end - start).max(1), media_time));
            }
        }
        let (handler, handler_name) = match (kind, codec) {
            (MediaKind::Video, _) => (*b"vide", "VideoHandler"),
            (MediaKind::Audio, _) => (*b"soun", "SoundHandler"),
            (_, CodecName::TimedText) => (*b"sbtl", "SubtitleHandler"),
            _ => (*b"text", "SubtitleHandler"),
        };
        let track = Track {
            id: number,
            kind,
            handler,
            timescale: self.settings.timescale,
            edits,
            is_enabled: self.settings.is_enabled,
            alternate_group: self.settings.alternate_group,
            display: self.display(screen),
            layer: 0,
            volume: u16::from(kind == MediaKind::Audio) << 8,
            handler_name: self.settings.handler_name.unwrap_or_else(|| handler_name.to_owned()),
            references: Vec::new(),
            created: None,
            packet_count: index.len(),
            duration: index.duration(),
            data_len: index.data_len(),
            has_only_key_frames: index.keyframes().is_none(),
            is_external: false,
            extras: TrackExtras {
                flags: IS_IN_MOVIE,
                entries_version: self.settings.format.entries_version(),
                data: self.settings.roles.iter().map(|role| role.to_box()).collect(),
                ..TrackExtras::default()
            },
            entries: self.entries,
            language: self.settings.language.filter(|language| !language.is_empty()),
            name: self.settings.name,
        };
        let groups = pre_roll(codec, &index);
        Ok(MovieTrack::new(track, index, groups))
    }

    /// Returns the table of the packets, and when they are played.
    fn index(&self, input_len: u64) -> Result<(SampleIndex, Option<Schedule>), BuildError> {
        let mut index = SampleIndex::default();
        // The pictures are decoded at the same pace as they are shown, but early enough for those that come after a later one.
        let mut sorted: Vec<_> = self.packets.iter().map(|packet| packet.time).collect();
        sorted.sort_unstable();
        let (Some(first), Some(last)) = (sorted.first().copied(), sorted.last().copied()) else {
            return Ok((index, None));
        };
        let delays = sorted
            .iter()
            .zip(&self.packets)
            .map(|(decoded, packet)| decoded - packet.time);
        let delay = delays.max().unwrap_or(0);
        // Without a duration, the last packet lasts as long as the one before.
        let previous = sorted.iter().rev().find(|time| **time < last);
        let last_duration = match self.last {
            Some((_, Some(duration))) => i64::from(duration),
            _ if self.end > Some(last) => self.end.map_or(1, |end| (end - last).min(i32::MAX.into())),
            _ => previous.map_or(1, |previous| last - previous),
        };
        let ends = sorted.iter().skip(1).copied().chain([last + last_duration]);
        let mut next_position = None;
        let mut entry = 0;
        for ((packet, decoded), end) in self.packets.iter().zip(&sorted).zip(ends) {
            let position = packet.position(input_len);
            let position = position.ok_or(BuildError::Invalid("a packet is not in the input"))?;
            if next_position != Some(position) || entry != packet.entry {
                index.push_chunk(position, packet.entry.into());
                entry = packet.entry;
            }
            next_position = Some(position + u64::from(packet.len));
            let duration = u32::try_from(end - decoded).ok();
            let duration = duration.filter(|duration| u64::from(*duration) <= MAX_SAMPLE_DURATION);
            let sample = NewSample {
                len: packet.len,
                duration: duration.ok_or(TIMES_TOO_FAR)?,
                composition_offset: i32::try_from(packet.time - decoded + delay).map_err(|_| TIMES_TOO_FAR)?,
                is_keyframe: packet.is_keyframe,
                dependencies: 0,
            };
            if !index.push(sample) {
                return Err(BuildError::Invalid("there are too many packets"));
            }
        }
        let start = first.max(0);
        let end = last + last_duration;
        let schedule = Schedule {
            start,
            media_time: (start - first + delay).unsigned_abs(),
            end: self.end.map_or(end, |limit| limit.min(end)).max(start),
        };
        Ok((index, Some(schedule)))
    }
}

/// When a track is played.
#[derive(Debug, Clone, Copy)]
struct Schedule {
    /// When it starts to be played.
    start: i64,
    /// The time in the track of what is played first.
    media_time: u64,
    end: i64,
}

/// Flag of a track that is played, and not only there for a preview.
const IS_IN_MOVIE: u32 = 2;

/// Tells how many packets a player must decode before the one where it starts.
fn pre_roll(codec: CodecName, index: &SampleIndex) -> SampleGroups {
    const KIND: [u8; 4] = *b"roll";

    let usual = index.runs().iter().max_by_key(|run| run.count);
    let usual = usual.map_or(0, |run| run.duration).max(1);
    let count = match codec {
        CodecName::Opus => opus::PRE_ROLL.div_ceil(usual),
        CodecName::Aac => 1,
        _ => return SampleGroups::default(),
    };
    if index.is_empty() {
        return SampleGroups::default();
    }
    let count = i16::try_from(count).unwrap_or(i16::MAX);
    SampleGroups {
        descriptions: vec![GroupDescriptions {
            kind: KIND,
            entries: vec![(-count).to_be_bytes().to_vec()],
        }],
        assignments: vec![GroupRuns::for_all(KIND, index.len())],
    }
}
