//! Reader for untrusted MP4 files, tolerant to a damaged end.
//!
//! Sizes and offsets are checked against the length of the file before they are used, every step moves forward, and the
//! samples cannot be larger than the file in total, so that memory and time stay proportional to the length of the file.

mod auxiliary;
mod fragments;
mod groups;
mod source;
mod tables;

use std::io::{self, Read, Seek};
use std::{error, fmt};

use crate::boxes::kind;
use crate::codec::Codec;
use crate::h264;
use crate::index::{NewSample, SampleCursor, SampleIndex};
use crate::movie::{rescale, TrackHeader};
use crate::mux::Track;
use auxiliary::{read_auxiliary, Place};
pub(crate) use auxiliary::{Auxiliary, HAS_SUBSAMPLES, SEIG, SUBSAMPLE_LEN};
pub(crate) use fragments::read_defaults as enable_fragments;
use fragments::{read_fragment, FragmentDefaults};
pub(crate) use groups::{GroupDescriptions, GroupRuns, SampleGroups};
pub(crate) use source::{Element, Source};
use tables::read_movie;
pub(crate) use tables::{read_edits, read_samples};

/// Error returned when a file cannot be read.
#[derive(Debug)]
#[non_exhaustive]
pub enum ParseError {
    /// The input failed.
    Io(io::Error),
    /// The file ends before its frames, or in the middle of what describes them.
    Truncated {
        /// Offset of the incomplete data.
        offset: u64,
    },
    /// The file is not a valid MP4 file, or it uses features that are not supported.
    Invalid {
        /// Offset of the invalid data.
        offset: u64,
        /// What is wrong.
        reason: &'static str,
    },
}

impl ParseError {
    pub(crate) fn invalid(offset: u64, reason: &'static str) -> Self {
        Self::Invalid { offset, reason }
    }
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(_) => write!(f, "failed to read the input"),
            Self::Truncated { offset } => write!(f, "the file is truncated at offset {offset}"),
            Self::Invalid { offset, reason } => write!(f, "invalid file at offset {offset}: {reason}"),
        }
    }
}

impl error::Error for ParseError {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for ParseError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

pub(crate) type Result<T, E = ParseError> = std::result::Result<T, E>;

/// The tracks of a file that can be read.
#[derive(Debug)]
pub(crate) struct Movie {
    /// Codec of the video.
    pub(crate) codec: Codec,
    pub(crate) video: RecordedTrack,
    /// The first sound track whose codec is supported.
    pub(crate) audio: Option<RecordedTrack>,
    pub(crate) events: Option<RecordedTrack>,
    /// Names and values.
    pub(crate) tags: Vec<(String, String)>,
    /// When the file was made, in seconds since 1904, or zero.
    pub(crate) date: u64,
}

impl Movie {
    /// Returns the tracks that have samples. The video is the first one, and it is always there.
    pub(crate) fn tracks(&self) -> impl Iterator<Item = &RecordedTrack> {
        let others = self.audio.iter().chain(&self.events);
        let others = others.filter(|track| !track.samples.index.is_empty());
        [&self.video].into_iter().chain(others)
    }

    fn tracks_mut(&mut self) -> impl Iterator<Item = &mut RecordedTrack> {
        [&mut self.video]
            .into_iter()
            .chain(&mut self.audio)
            .chain(&mut self.events)
    }

    /// Returns a track.
    pub(crate) fn track(&self, track: Track) -> Option<&RecordedTrack> {
        match track {
            Track::Video => Some(&self.video),
            Track::Audio => self.audio.as_ref(),
            Track::Events => self.events.as_ref(),
        }
    }

    /// Makes the times of the other tracks relative to the first frame.
    fn align_tracks(&mut self) {
        let Self {
            video, audio, events, ..
        } = self;
        let video_start = video.start();
        for track in [&mut *audio, &mut *events].into_iter().flatten() {
            let magnitude = video_start.unsigned_abs();
            let magnitude = rescale(magnitude, video.header.timescale, track.header.timescale);
            let video_start = i64::try_from(magnitude).unwrap_or(i64::MAX) * video_start.signum();
            track.header.start = track.start().saturating_sub(video_start);
        }
        // Like in a finished file, the last event lasts until the end of the video.
        if let Some(events) = events {
            let video_end = rescale(
                video.samples.index.duration(),
                video.header.timescale,
                events.header.timescale,
            );
            let end = i128::from(events.header.start) + i128::from(events.samples.index.duration());
            let missing = i128::from(video_end) - end;
            events
                .samples
                .index
                .extend_last_sample(u64::try_from(missing).unwrap_or(0));
        }
    }
}

impl Description for Movie {
    fn read<R: Read + Seek>(source: &mut Source<R>, element: Element) -> Result<Self> {
        read_movie(source, element)
    }

    fn has_samples(&self) -> bool {
        self.tracks().any(|track| !track.samples.index.is_empty())
    }

    fn track_mut(&mut self, id: u32) -> Option<&mut TrackSamples> {
        self.tracks_mut()
            .map(|track| &mut track.samples)
            .find(|track| track.id == id)
    }
}

/// A track of a [`Movie`].
#[derive(Debug)]
pub(crate) struct RecordedTrack {
    pub(crate) header: TrackHeader,
    pub(crate) samples: TrackSamples,
    /// What the edit list adds to the times, in units of the track.
    shift: i64,
}

impl RecordedTrack {
    /// Returns when the first sample is played, in units of the track. The delay of the decoder does not count.
    fn start(&self) -> i64 {
        i64::try_from(self.samples.first_time())
            .unwrap_or(i64::MAX)
            .saturating_add(self.shift)
    }
}

/// What a `moov` gives.
pub(crate) trait Description: Sized {
    /// Reads a `moov`, with the samples that are in its tables.
    fn read<R: Read + Seek>(source: &mut Source<R>, element: Element) -> Result<Self>;

    fn has_samples(&self) -> bool;

    /// Returns the track that has this number in the file, if its samples are needed.
    fn track_mut(&mut self, id: u32) -> Option<&mut TrackSamples>;

    /// Keeps a box of a fragment that is about the whole file, such as how to get a key.
    fn keep_box(&mut self, _bytes: Vec<u8>) {}
}

/// Which samples can be read. The others are errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Rules {
    /// Those of a [`Movie`]: none is empty, and they are shown in the order in which they are decoded.
    Recording,
    Any,
}

/// The samples of a track that are entirely in the file.
#[derive(Debug)]
pub(crate) struct TrackSamples {
    pub(crate) index: SampleIndex,
    /// Number of the track in the file.
    pub(crate) id: u32,
    rules: Rules,
    /// Number of sample entries.
    description_count: usize,
    /// How sound without compression is grouped.
    pub(crate) grouping: Option<Grouping>,
    /// Whether some samples were grouped.
    pub(crate) is_grouped: bool,
    /// Those that a [`Movie`] does not need are not read.
    pub(crate) groups: SampleGroups,
    /// Present when fragments may follow.
    defaults: Option<FragmentDefaults>,
    /// Time of the first sample, since fragments may start at any time.
    first_time: Option<u64>,
    has_fragments: bool,
    /// For each sample entry whose samples are encrypted, the size of their initialization vectors. Empty if there is none.
    iv_sizes: Vec<Option<u8>>,
    /// What the encryption of each sample needs.
    pub(crate) auxiliary: Auxiliary,
}

/// How a constant number of bytes makes a constant number of samples of sound.
///
/// In these tracks, each sample is only a few bytes, so that a packet has many of them. There is no other table for them than their
/// count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Grouping {
    /// Bytes that cannot be separated. The size of a sample in the tables is not always right.
    pub(crate) unit_len: u32,
    /// Samples in a unit: more than one if the sound is compressed.
    pub(crate) unit_samples: u32,
}

impl Grouping {
    /// Returns whether a packet has whole units, with the right duration.
    pub(crate) fn is_for(&self, len: u32, duration: u32) -> bool {
        len % self.unit_len == 0 && u64::from(len / self.unit_len) * u64::from(self.unit_samples) == duration.into()
    }

    /// Returns the number of samples of sound in some units.
    pub(crate) fn samples_in(&self, len: u64) -> u32 {
        let samples = len / u64::from(self.unit_len) * u64::from(self.unit_samples);
        u32::try_from(samples).unwrap_or(u32::MAX)
    }
}

impl TrackSamples {
    pub(crate) fn new(id: u32, description_count: usize, rules: Rules, grouping: Option<Grouping>) -> Self {
        Self {
            index: SampleIndex::default(),
            id,
            rules,
            description_count,
            grouping,
            is_grouped: false,
            groups: SampleGroups::default(),
            defaults: None,
            first_time: None,
            has_fragments: false,
            iv_sizes: Vec::new(),
            auxiliary: Auxiliary::default(),
        }
    }

    /// Returns the time of the first sample.
    pub(crate) fn first_time(&self) -> u64 {
        self.first_time.unwrap_or(0)
    }

    /// Returns whether some of the samples are in fragments.
    pub(crate) fn has_fragments(&self) -> bool {
        self.has_fragments
    }

    /// Reads the groups of samples. They are not needed to read the samples, so damaged ones are ignored.
    fn read_groups<R: Read + Seek>(
        &mut self,
        source: &mut Source<R>,
        parent: Element,
        sample_count: u32,
        is_fragment: bool,
    ) -> Result<()> {
        if self.rules == Rules::Recording {
            return Ok(());
        }
        match self.groups.read(source, parent, sample_count, is_fragment) {
            Err(error @ ParseError::Io(_)) => Err(error),
            _ => Ok(()),
        }
    }

    /// Reads what the encryption of the samples needs, also in the fragments. It is not read without this.
    ///
    /// `iv_sizes` has the size of the initialization vectors for each sample entry whose samples are encrypted.
    pub(crate) fn set_iv_sizes(&mut self, iv_sizes: Vec<Option<u8>>) {
        self.iv_sizes = iv_sizes;
    }

    /// Reads what the encryption needs for the samples from `first` on. The positions in `parent` are relative to `base`.
    ///
    /// Damaged data is ignored: the samples can be read, but not decrypted.
    pub(crate) fn read_auxiliary<R: Read + Seek>(
        &mut self,
        source: &mut Source<R>,
        parent: Element,
        base: u64,
        first: u32,
    ) -> Result<()> {
        if self.iv_sizes.is_empty() {
            return Ok(());
        }
        let place = Place { parent, base, first };
        let Self {
            index,
            groups,
            iv_sizes,
            auxiliary,
            ..
        } = self;
        match read_auxiliary(source, place, index, groups, iv_sizes, auxiliary) {
            Err(error @ ParseError::Io(_)) => Err(error),
            _ => Ok(()),
        }
    }

    /// Accepts samples in fragments, whose defaults can come next.
    pub(crate) fn allow_fragments(&mut self) {
        self.defaults = Some(FragmentDefaults::NONE);
    }

    /// Checks the number of a sample entry, which starts at 1, and returns its position.
    fn check_description(&self, number: u32, offset: u64) -> Result<u32> {
        number
            .checked_sub(1)
            .filter(|position| usize::try_from(*position).is_ok_and(|position| position < self.description_count))
            .ok_or_else(|| ParseError::invalid(offset, "samples have no sample entry"))
    }

    /// Adds a sample to the last chunk, unless its data is not entirely in the file, which is where reading stops.
    fn push_sample<R>(&mut self, source: &mut Source<R>, offset: u64, sample: NewSample) -> Result<Pushed> {
        let file_len = source.len();
        let len = sample.len;
        if self.rules == Rules::Recording {
            if len == 0 {
                return Err(ParseError::invalid(offset, "a sample is empty"));
            }
            if sample.composition_offset != 0 {
                return Err(ParseError::invalid(offset, REORDERED));
            }
        }
        if offset > file_len || u64::from(len) > file_len - offset {
            return Ok(Pushed::OutOfFile);
        }
        if self.index.data_len() + u64::from(len) > file_len {
            return Err(ParseError::invalid(offset, "the samples are larger than the file"));
        }
        if !source.count_sample() || !self.index.push(sample) {
            return Err(ParseError::invalid(offset, "there are too many samples"));
        }
        Ok(Pushed::Added)
    }
}

/// Result of [`TrackSamples::push_sample`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pushed {
    Added,
    OutOfFile,
}

/// What reading a sequence of top level boxes gives.
#[derive(Debug)]
struct Scan<T> {
    movie: Option<T>,
    /// Start of the payload of the first `mdat`, and its end when it is in the file.
    media_data: Option<(u64, u64)>,
    /// Why reading stopped before the end, or why a `moov` was ignored.
    damage: Option<ParseError>,
}

/// Why the frames of a recording cannot be read.
const REORDERED: &str = "reordered frames are not supported";

/// Reads the tracks of a recording.
///
/// A file that was interrupted, or damaged, gives the samples that come before the damage.
pub(crate) fn read_recording<R: Read + Seek>(source: &mut Source<R>) -> Result<Movie> {
    let (mut movie, damage) = read_file::<Movie, _>(source)?;
    // This is not damage: without an error, the file would seem to have no frames.
    if let Some(error @ ParseError::Invalid { reason: REORDERED, .. }) = damage {
        if movie.video.samples.index.is_empty() {
            return Err(error);
        }
    }
    movie.align_tracks();
    if movie.video.samples.has_fragments {
        detect_parameter_sets(source, &mut movie.video)?;
    }
    Ok(movie)
}

/// Reads the description and the samples of a file. Also returns why some of it was not read.
pub(crate) fn read_file<T: Description, R: Read + Seek>(source: &mut Source<R>) -> Result<(T, Option<ParseError>)> {
    let len = source.len();
    let mut scan = scan::<T, R>(source, 0, len)?;
    if !scan.movie.as_ref().is_some_and(T::has_samples) {
        // A file that lost its index, or whose finalization was interrupted, still has its fragments in its media data.
        if let Some((start, end)) = scan.media_data {
            let first = match source.element(start, end) {
                Err(error @ ParseError::Io(_)) => return Err(error),
                element => element.ok().flatten(),
            };
            if first.is_some_and(|element| element.kind == kind::MOOV) {
                let nested = self::scan::<T, R>(source, start, end)?;
                if nested.movie.is_some() {
                    scan = nested;
                }
            }
        }
    }
    match scan.movie {
        Some(movie) => Ok((movie, scan.damage)),
        None => Err(scan.damage.unwrap_or(ParseError::Truncated { offset: len })),
    }
}

/// Reads the boxes from `position` to `stop`. Only the errors of the input are returned.
fn scan<T: Description, R: Read + Seek>(source: &mut Source<R>, mut position: u64, stop: u64) -> Result<Scan<T>> {
    source.reset_sample_budget();
    let mut scan = Scan {
        movie: None,
        media_data: None,
        damage: None,
    };
    while position < stop {
        let element = match source.element(position, stop) {
            Ok(Some(element)) => element,
            Ok(None) => {
                scan.damage.get_or_insert(ParseError::Truncated { offset: position });
                break;
            }
            Err(error @ ParseError::Io(_)) => return Err(error),
            Err(error) => {
                scan.damage.get_or_insert(error);
                break;
            }
        };
        if element.kind == kind::MDAT && scan.media_data.is_none() {
            scan.media_data = Some((element.start, element.end.min(stop)));
        }
        if element.end > stop {
            scan.damage.get_or_insert(ParseError::Truncated { offset: position });
            break;
        }
        let result = match element.kind {
            kind::MOOV => T::read(source, element).map(|movie| replace_movie(&mut scan.movie, movie)),
            kind::MOOF => match &mut scan.movie {
                Some(movie) => read_fragment(source, element, movie),
                None => Ok(()),
            },
            _ => Ok(()),
        };
        match result {
            Ok(()) => {}
            Err(error @ ParseError::Io(_)) => return Err(error),
            Err(error) => {
                scan.damage.get_or_insert(error);
                // What follows a damaged fragment depends on it. A `moov` may be followed by a better one.
                if element.kind == kind::MOOF {
                    break;
                }
            }
        }
        position = element.end;
    }
    Ok(scan)
}

/// Keeps the best of two descriptions of the same file.
///
/// A live stream may repeat the description that it starts with. A file whose finalization was interrupted has the one
/// of its fragments, then the final one, which has all the samples.
fn replace_movie<T: Description>(current: &mut Option<T>, new: T) {
    if current.is_none() || new.has_samples() {
        *current = Some(new);
    }
}

/// Changes the sample entry when the key frames have parameter sets that it does not have.
///
/// The fragments of an interrupted recording still refer to the description of its first frame, although the size of the
/// video may have changed since. An index that comes after all the frames has the right type of sample entry, so that
/// opening a complete file does not read its key frames.
fn detect_parameter_sets<R: Read + Seek>(source: &mut Source<R>, video: &mut RecordedTrack) -> Result<()> {
    let [entry] = video.header.descriptions.as_slice() else {
        return Ok(());
    };
    let Some(config) = h264::DecoderConfig::from_entry(entry) else {
        return Ok(());
    };
    let mut cursor = SampleCursor::default();
    for chunk in video.samples.index.chunks() {
        // Each key frame starts a chunk in the files of this crate.
        let first = cursor.next(&video.samples.index);
        for _ in 1..chunk.sample_count {
            cursor.next(&video.samples.index);
        }
        if let Some(first) = first.filter(|sample| sample.is_keyframe) {
            if has_other_parameter_sets(source, first.offset, first.len, &config)? {
                video.header.set_format(h264::FORMAT_WITH_SETS);
                break;
            }
        }
    }
    Ok(())
}

/// Returns whether a sample begins with parameter sets that are not in `config`. Stops at invalid data.
fn has_other_parameter_sets<R: Read + Seek>(
    source: &mut Source<R>,
    mut offset: u64,
    len: u32,
    config: &h264::DecoderConfig,
) -> Result<bool> {
    let length_size = config.length_size();
    let end = offset + u64::from(len);
    let mut unit = Vec::new();
    loop {
        let start = offset + length_size as u64;
        if start >= end {
            return Ok(false);
        }
        let mut unit_len = [0; 8];
        source.read_at(offset, &mut unit_len[8 - length_size..])?;
        let unit_len = u64::from_be_bytes(unit_len);
        if unit_len == 0 || unit_len > end - start {
            return Ok(false);
        }
        let [first_byte] = source.read_array(start)?;
        match h264::is_parameter_set(first_byte) {
            None => return Ok(false),
            Some(false) => {}
            Some(true) => {
                source.read_to(start, unit_len, &mut unit)?;
                if !config.contains(&unit) {
                    return Ok(true);
                }
            }
        }
        offset = start + unit_len;
    }
}
