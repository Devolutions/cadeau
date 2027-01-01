//! Copies the tracks of a file.

use std::io::{self, Read, Seek, Write};
use std::{error, fmt};

use super::encode::{encode_file_type, encode_fragment, FragmentPart, OutputMovie, OutputTrack};
use super::encryption::{Change, OutputAuxiliary};
use super::order::{next_track, NextPacket, Position};
use super::protection::{Keys, NewProtection};
use super::timeline::{Timeline, NORMAL_SPEED};
use super::{chapters, metadata, Chapter, Cover, Edit, KeyId, MediaKind, MovieInfo, Track};
use crate::boxes::{kind, large_box_header, put_u32, BOX_HEADER_LEN};
use crate::index::{Chunk, NewSample, Sample, SampleCursor, SampleIndex};
use crate::movie::rescale;
use crate::parse::{Auxiliary, Grouping, ParseError, SampleGroups, Source, TrackSamples};

/// Longest chunk, in nanoseconds, unless its packets are longer. A player reads a chunk at once.
const MAX_CHUNK_NS: i64 = 1_000_000_000;

/// How many times the data of a copy can be larger than the input.
const MAX_GROWTH: u64 = 4;

/// How much data is copied at once.
const BUFFER_LEN: u64 = 256 * 1024;

/// How a file is organized.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum Layout {
    /// The index, then all the packets: a player can start before it has the whole file.
    #[default]
    IndexFirst,
    /// All the packets, then the index.
    IndexLast,
    /// Fragments that have their own index, as for a live stream.
    ///
    /// They start with a key frame of the first video, if there is one.
    Fragments {
        /// Shortest duration of a fragment, in nanoseconds. It can be zero: each key frame then starts one, or each second of a
        /// file without a video.
        min_duration_ns: u64,
    },
}

/// Error returned when a file cannot be written.
#[derive(Debug)]
#[non_exhaustive]
pub enum WriteError {
    /// The input cannot be read.
    Read(ParseError),
    /// The output cannot be written.
    Write(io::Error),
    /// There is no packet to write.
    NoPackets,
    /// The index does not fit in a file, or a fragment is larger than 2 GiB.
    TooLarge,
    /// A track is in another file.
    External,
    /// A track is encrypted in a way that is not supported, or the file does not have all that its encryption needs.
    Encrypted,
    /// The key with this ID is needed.
    MissingKey(KeyId),
}

impl fmt::Display for WriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read(_) => write!(f, "failed to read the input"),
            Self::Write(_) => write!(f, "failed to write the output"),
            Self::NoPackets => write!(f, "there is no packet to write"),
            Self::TooLarge => write!(f, "the file would be too large"),
            Self::External => write!(f, "the packets of a track are in another file"),
            Self::Encrypted => write!(f, "the encryption of a track is not supported, or it is damaged"),
            Self::MissingKey(id) => {
                write!(f, "the packets are encrypted, and need the key ")?;
                id.iter().try_for_each(|byte| write!(f, "{byte:02x}"))
            }
        }
    }
}

impl error::Error for WriteError {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        match self {
            Self::Read(error) => Some(error),
            Self::Write(error) => Some(error),
            _ => None,
        }
    }
}

impl From<ParseError> for WriteError {
    fn from(error: ParseError) -> Self {
        Self::Read(error)
    }
}

/// The tracks of a file with their packets, to write them again without changing the packets.
///
/// Everything that describes the file and its tracks is copied: names, languages, dates, edit lists, tags, covers, chapters, and what this
/// crate does not know.
///
/// # Examples
///
/// ```no_run
/// use std::fs::File;
/// use std::io::BufWriter;
///
/// use xmf_mp4::file::{Layout, MediaKind, Reader};
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// // Makes a file with the sound only, in fragments.
/// let mut movie = Reader::new(File::open("film.mp4")?)?.into_movie();
/// movie.retain_tracks(|track| track.kind == MediaKind::Audio);
/// let output = BufWriter::new(File::create("sound.mp4")?);
/// movie.write(output, Layout::Fragments { min_duration_ns: 2_000_000_000 })?;
/// # Ok(())
/// # }
/// ```
#[derive(Debug)]
pub struct Movie<R> {
    pub(super) inputs: Inputs<R>,
    pub(super) contents: Contents,
}

/// The files that have the packets. Their positions follow each other, as if they were a single file.
#[derive(Debug)]
pub(super) struct Inputs<R> {
    /// With the position where each one starts.
    sources: Vec<(u64, Storage<R>)>,
}

/// Where packets are.
#[derive(Debug)]
pub(super) enum Storage<R> {
    File(Source<R>),
    Memory(Vec<u8>),
}

/// What to write, besides the data of the packets.
#[derive(Debug, Clone)]
pub(super) struct Contents {
    pub(super) info: MovieInfo,
    pub(super) extras: Vec<Vec<u8>>,
    pub(super) tracks: Vec<MovieTrack>,
    /// Those of the input.
    pub(super) keys: Keys,
    /// How to encrypt the copies.
    pub(super) new_protection: Option<NewProtection>,
}

/// A track with its packets.
#[derive(Debug, Clone)]
pub(super) struct MovieTrack {
    pub(super) track: Track,
    /// The times start at zero.
    pub(super) index: SampleIndex,
    pub(super) groups: SampleGroups,
    /// Present when the packets are made of samples that have no size and duration of their own in the file.
    pub(super) grouping: Option<Grouping>,
    /// What the encryption of each packet needs in the input.
    pub(super) auxiliary: Auxiliary,
    /// The same for the copies, when they have another encryption. It must be made again when this is absent.
    pub(super) new_auxiliary: Option<Auxiliary>,
}

/// Where the packets of a file go.
#[derive(Debug, Default)]
pub(super) struct Plan {
    /// The track of each chunk, in the order of the file.
    order: Vec<usize>,
    /// For each track. The positions are relative to the start of the data.
    chunks: Vec<Vec<Chunk>>,
    data_len: u64,
}

/// Returns whether all the packets have whole units.
fn fits(grouping: Grouping, index: &SampleIndex) -> bool {
    let mut packets = index.sizes().iter().zip(index.durations());
    packets.all(|(len, duration)| grouping.is_for(*len, duration))
}

impl MovieTrack {
    /// Groups the parts of a track that is not encrypted, and whose packets have their size and their duration.
    pub(super) fn new(track: Track, index: SampleIndex, groups: SampleGroups) -> Self {
        Self {
            track,
            index,
            groups,
            grouping: None,
            auxiliary: Auxiliary::default(),
            new_auxiliary: None,
        }
    }

    fn read(track: Track, samples: TrackSamples) -> Self {
        let grouping = samples.grouping.filter(|_| samples.is_grouped);
        let grouping = grouping.filter(|grouping| fits(*grouping, &samples.index));
        Self {
            track,
            index: samples.index,
            // Their numbers of samples are not those of the packets.
            groups: if samples.is_grouped {
                SampleGroups::default()
            } else {
                samples.groups
            },
            grouping,
            auxiliary: samples.auxiliary,
            new_auxiliary: None,
        }
    }

    /// Chooses how the sound is grouped, after a change of the entries.
    pub(super) fn group(&mut self) {
        let grouping = self.track.grouping();
        self.grouping = grouping.filter(|grouping| fits(*grouping, &self.index));
        if self.grouping.is_some() {
            self.groups = SampleGroups::default();
        }
    }

    /// Returns the start of the track.
    pub(super) fn position(&self, timescale: u32) -> Position {
        let Track {
            edits, timescale: own, ..
        } = &self.track;
        Position::new(&self.index, Timeline::new(edits, timescale, *own, 0, false))
    }

    /// Returns when the track ends, in units of the movie.
    pub(super) fn end(&self, timescale: u32) -> u64 {
        if self.track.edits.is_empty() {
            return rescale(self.index.presentation_end(), self.track.timescale, timescale);
        }
        let edits = self.track.edits.iter();
        edits.fold(0, |sum, edit| sum.saturating_add(edit.duration))
    }

    /// Changes the edit list so that it is right without fragments, and when the times start at zero instead of `first_time`.
    fn normalize_edits(&mut self, first_time: u64, has_fragments: bool, timescale: u32) {
        let track = &mut self.track;
        let to_movie = |time| rescale(time, track.timescale, timescale);
        let end = self.index.presentation_end();
        if track.edits.is_empty() && first_time > 0 {
            track.edits = vec![Edit::nothing(to_movie(first_time)), Edit::new(0, 0)];
        } else if first_time > 0 {
            track.edits = shift_edits(&track.edits, first_time, to_movie);
        }
        // The edit list of a file with fragments does not know when they end.
        if let Some(last) = track
            .edits
            .last_mut()
            .filter(|edit| edit.duration == 0 || has_fragments)
        {
            if let Some(time) = last.media_time {
                last.duration = to_movie(end.saturating_sub(time)).max(1);
            }
        }
    }

    /// Returns when the first packet is decoded in a file with fragments, and its edit list.
    ///
    /// Many players do not support times without a packet in the edit list, so the packets start later instead. The last part lasts
    /// up to the end of the fragments.
    fn edits_for_fragments(&self, timescale: u32) -> (u64, Vec<Edit>) {
        let edits = &self.track.edits;
        let gaps = edits.iter().take_while(|edit| edit.media_time.is_none()).count();
        let (gaps, others) = edits.split_at(gaps);
        let gap = gaps.iter().fold(0u64, |sum, edit| sum.saturating_add(edit.duration));
        let gap = rescale(gap, timescale, self.track.timescale);
        let mut others = others.to_vec();
        if let [Edit {
            duration,
            media_time: Some(time),
            ..
        }] = &mut others[..]
        {
            let end = self.index.presentation_end();
            let full = rescale(end.saturating_sub(*time), self.track.timescale, timescale);
            if *duration >= full {
                *duration = 0;
                if *time == 0 {
                    others.clear();
                }
            }
        }
        (gap, others)
    }
}

/// Changes an edit list for packets that start at zero instead of `first_time`. `to_movie` converts a duration of the track.
pub(super) fn shift_edits(edits: &[Edit], first_time: u64, to_movie: impl Fn(u64) -> u64) -> Vec<Edit> {
    let mut shifted = Vec::with_capacity(edits.len() + 1);
    for mut edit in edits.iter().copied() {
        if let Some(time) = edit.media_time {
            // This part plays nothing until the first packet.
            let missing = to_movie(first_time.saturating_sub(time));
            if missing > 0 {
                shifted.push(Edit::nothing(missing));
                // Zero means up to the end.
                edit.duration = match edit.duration {
                    0 => 0,
                    duration => duration.saturating_sub(missing).max(1),
                };
            }
            edit.media_time = Some(time.saturating_sub(first_time));
        }
        shifted.push(edit);
    }
    shifted
}

impl Edit {
    pub(super) fn new(duration: u64, media_time: u64) -> Self {
        Self {
            duration,
            media_time: Some(media_time),
            rate: NORMAL_SPEED,
        }
    }

    pub(super) fn nothing(duration: u64) -> Self {
        Self {
            duration,
            media_time: None,
            rate: NORMAL_SPEED,
        }
    }
}

/// Returns the lowest number that all the time scales divide. Those that would make it too large are left out, except the first one.
pub(super) fn common_timescale(timescales: impl Iterator<Item = u32>) -> u32 {
    /// Durations of seven minutes still fit in 32 bits.
    const MAX_TIMESCALE: u64 = 10_000_000;

    fn divisor(mut a: u64, mut b: u64) -> u64 {
        while b > 0 {
            (a, b) = (b, a % b);
        }
        a
    }
    let timescales = timescales.map(u64::from).filter(|timescale| *timescale > 0);
    let common = timescales.reduce(|common, timescale| {
        let next = common / divisor(common, timescale) * timescale;
        if next > MAX_TIMESCALE {
            common
        } else {
            next
        }
    });
    u32::try_from(common.unwrap_or(1)).unwrap_or(1)
}

impl<R: Read + Seek> Movie<R> {
    pub(super) fn new(
        source: Source<R>,
        info: MovieInfo,
        extras: Vec<Vec<u8>>,
        tracks: Vec<(Track, TrackSamples)>,
        keys: Keys,
    ) -> Self {
        let mut movie = Contents {
            info,
            extras,
            tracks: Vec::with_capacity(tracks.len()),
            keys,
            new_protection: None,
        };
        // Tracks that do not start at zero get an edit list, which must be exact.
        let starts_later = tracks.iter().any(|(_, samples)| samples.first_time() > 0);
        let old_timescale = movie.info.timescale;
        if old_timescale == 0 || starts_later {
            let timescales = tracks.iter().map(|(track, _)| track.timescale);
            movie.info.timescale = common_timescale([old_timescale].into_iter().chain(timescales));
        }
        let timescale = movie.info.timescale;
        for (mut track, samples) in tracks {
            rescale_edits(&mut track.edits, old_timescale, timescale);
            // Two tracks cannot have the same number.
            let is_used = |id: u32| id == 0 || movie.tracks.iter().any(|other| other.track.id == id);
            if is_used(track.id) {
                track.id = movie.free_id();
            }
            let (first_time, has_fragments) = (samples.first_time(), samples.has_fragments());
            let mut track = MovieTrack::read(track, samples);
            track.normalize_edits(first_time, has_fragments, timescale);
            movie.tracks.push(track);
        }
        Self {
            inputs: Inputs {
                sources: vec![(0, Storage::File(source))],
            },
            contents: movie,
        }
    }

    /// Returns the tracks.
    pub fn tracks(&self) -> impl ExactSizeIterator<Item = &Track> {
        self.contents.tracks.iter().map(|track| &track.track)
    }

    /// Returns when the last track ends, in nanoseconds.
    #[must_use]
    pub fn duration_ns(&self) -> u64 {
        self.contents.duration_ns()
    }

    /// Removes the tracks for which `is_kept` returns `false`.
    pub fn retain_tracks(&mut self, mut is_kept: impl FnMut(&Track) -> bool) {
        self.contents.tracks.retain(|track| is_kept(&track.track));
    }

    /// Returns the names and the values that tell what the file is.
    #[must_use]
    pub fn tags(&self) -> Vec<(String, String)> {
        metadata::read_tags(&self.contents.extras)
    }

    /// Replaces all the tags. The names can be anything. Those that iTunes has are `TITLE`, `ARTIST`, `ALBUM`, `ALBUM_ARTIST`,
    /// `COMPOSER`, `GENRE`, `DATE`, `TRACK` and `DISC` (such as `3/12`), `COMMENT`, `DESCRIPTION`, `COPYRIGHT`, `LYRICS` and `ENCODER`,
    /// among others.
    pub fn set_tags(&mut self, tags: &[(String, String)]) {
        metadata::replace(&mut self.contents.extras, Some(tags), None);
    }

    /// Returns the pictures that programs show for the file.
    #[must_use]
    pub fn covers(&self) -> Vec<Cover<'_>> {
        metadata::read_covers(&self.contents.extras)
    }

    /// Replaces these pictures. Programs show the first one.
    pub fn set_covers(&mut self, covers: &[Cover<'_>]) {
        metadata::replace(&mut self.contents.extras, None, Some(covers));
    }

    /// Reads the chapters, which are in a track or in a list.
    ///
    /// # Errors
    ///
    /// Fails when the input fails.
    pub fn read_chapters(&mut self) -> Result<Vec<Chapter>, ParseError> {
        let Self { inputs, contents } = self;
        let timescale = contents.info.timescale;
        let tracks = contents.tracks.iter();
        let tracks = tracks.map(|track| (&track.track, &track.index, track.position(timescale)));
        chapters::read_all(&contents.extras, tracks, |position, len, buffer| {
            inputs.read_to(position, len, buffer)
        })
    }

    /// Replaces the chapters. They are written both as a track, which Apple programs need, and as a list, which has the first 255 ones.
    ///
    /// Those that start after the end are left out.
    pub fn set_chapters(&mut self, chapters: &[Chapter]) {
        let Self { inputs, contents } = self;
        let old = chapters::track_ids(contents.tracks.iter().map(|track| &track.track));
        contents.tracks.retain(|track| !old.contains(&track.track.id));
        chapters::forget(&mut contents.tracks);
        let end_ns = contents.duration_ns();
        let mut sorted = chapters.to_vec();
        sorted.retain(|chapter| chapter.start_ns < end_ns);
        sorted.sort_by_key(|chapter| chapter.start_ns);
        chapters::replace(&mut contents.extras, &sorted);
        let id = contents.free_id();
        let mut memory = Vec::new();
        if let Some(track) = chapters::track(&sorted, end_ns, id, &mut memory, inputs.end()) {
            inputs.append(Inputs::new(vec![(0, Storage::Memory(memory))]));
            chapters::refer(&mut contents.tracks, id);
            contents.tracks.push(track);
        }
    }

    /// Sets when the file was made, in seconds since 1970.
    pub fn set_date(&mut self, created: Option<i64>) {
        self.contents.info.created = created;
    }

    /// Returns the number of packets of all the tracks, and the size of their data.
    pub(crate) fn totals(&self) -> (u64, u64) {
        self.contents.totals()
    }

    /// Returns whether the file tells that it is of this type.
    pub(crate) fn has_file_type(&self, file_type: &[u8]) -> bool {
        encode_file_type(&self.contents.info, false) == file_type
    }

    /// Returns whether all that the video and the sound have is played, except what is before the start of the sound.
    pub(crate) fn plays_everything(&self) -> bool {
        self.contents.plays_everything()
    }

    /// Must be called when something else has moved the input.
    pub(crate) fn forget_position(&mut self) {
        for (_, source) in &mut self.inputs.sources {
            if let Storage::File(source) = source {
                source.forget_position();
            }
        }
    }

    /// Returns why the tracks cannot be written.
    pub(crate) fn check(&self) -> Result<(), WriteError> {
        self.contents.check(self.inputs.len())
    }

    /// Writes a file, and returns `output`.
    ///
    /// The packets are written in the same order as [`Reader::next_packet`](super::Reader::next_packet) returns them. An input that was cut short gives a complete
    /// file with the packets that it has.
    ///
    /// # Errors
    ///
    /// Fails when the input or the output fails, and for tracks that cannot be copied: see [`WriteError`]. Nothing is written
    /// in this last case, which [`retain_tracks`](Self::retain_tracks) can avoid.
    pub fn write<W: Write>(&mut self, output: W, layout: Layout) -> Result<W, WriteError> {
        self.contents.prepare(&mut self.inputs)?;
        self.contents.write(&mut self.inputs, output, layout)
    }
}

/// Changes the units of the durations of an edit list.
pub(super) fn rescale_edits(edits: &mut [Edit], from: u32, to: u32) {
    for edit in edits {
        edit.duration = match from {
            0 => 0,
            _ => rescale(edit.duration, from, to),
        };
    }
}

impl<R> Storage<R> {
    fn len(&self) -> u64 {
        match self {
            Self::File(source) => source.len(),
            Self::Memory(bytes) => bytes.len() as u64,
        }
    }
}

impl<R: Read + Seek> Storage<R> {
    fn read_to(&mut self, offset: u64, len: u64, buffer: &mut Vec<u8>) -> Result<(), ParseError> {
        let bytes = match self {
            Self::File(source) => return source.read_to(offset, len, buffer),
            Self::Memory(bytes) => bytes,
        };
        let start = usize::try_from(offset).ok();
        let end = offset.checked_add(len).and_then(|end| usize::try_from(end).ok());
        let range = start.zip(end).and_then(|(start, end)| bytes.get(start..end));
        buffer.clear();
        buffer.extend_from_slice(range.ok_or(ParseError::Truncated { offset })?);
        Ok(())
    }
}

impl<R: Read + Seek> Inputs<R> {
    /// The positions must follow each other, with at least a byte between two sources.
    pub(super) fn new(sources: Vec<(u64, Storage<R>)>) -> Self {
        Self { sources }
    }

    /// Returns the size of all the files.
    pub(super) fn len(&self) -> u64 {
        self.sources.iter().map(|(_, source)| source.len()).sum()
    }

    /// Returns where the next source starts. The data of two files is never contiguous: at least a byte is between them.
    fn end(&self) -> u64 {
        let ends = self.sources.iter().map(|(start, source)| start + source.len() + 1);
        ends.max().unwrap_or(0)
    }

    /// Adds the files of another movie. Returns what to add to its positions.
    pub(super) fn append(&mut self, other: Self) -> u64 {
        let end = self.end();
        let sources = other.sources.into_iter();
        self.sources
            .extend(sources.map(|(start, source)| (start + end, source)));
        end
    }

    pub(super) fn read_to(&mut self, position: u64, len: u64, buffer: &mut Vec<u8>) -> Result<(), ParseError> {
        let next = self.sources.partition_point(|(start, _)| *start <= position);
        match self.sources.get_mut(next.saturating_sub(1)) {
            Some((start, source)) => source.read_to(position - *start, len, buffer),
            None => Err(ParseError::Truncated { offset: position }),
        }
    }
}

impl Contents {
    /// Returns a number that no track has.
    pub(super) fn free_id(&self) -> u32 {
        let is_used = |id: &u32| self.tracks.iter().any(|other| other.track.id == *id);
        (1..).find(|id| !is_used(id)).unwrap_or(0)
    }

    /// Returns when the last track ends, in units of the movie.
    pub(super) fn duration(&self) -> u64 {
        let ends = self.tracks.iter().map(|track| track.end(self.info.timescale));
        ends.max().unwrap_or(0)
    }

    pub(super) fn duration_ns(&self) -> u64 {
        rescale(self.duration(), self.info.timescale, 1_000_000_000)
    }

    /// Returns the number of packets of all the tracks, and the size of their data.
    pub(super) fn totals(&self) -> (u64, u64) {
        let totals = self
            .tracks
            .iter()
            .map(|MovieTrack { index, .. }| (u64::from(index.len()), index.data_len()));
        totals.fold((0, 0), |sum, track| (sum.0 + track.0, sum.1 + track.1))
    }

    fn plays_everything(&self) -> bool {
        let plays_all = |MovieTrack { track, index, .. }: &MovieTrack| {
            let start = track.edits.iter().position(|edit| edit.media_time.is_some());
            let played = &track.edits[start.unwrap_or(track.edits.len())..];
            match (played, track.edits.is_empty()) {
                ([], is_empty) => is_empty,
                ([edit], _) => {
                    let start = edit.media_time.unwrap_or(0);
                    let len = rescale(edit.duration, self.info.timescale, track.timescale);
                    // The duration is rounded to the units of the movie.
                    let precision = rescale(1, self.info.timescale, track.timescale) + 1;
                    let end = start.saturating_add(len).saturating_add(precision);
                    let is_from_start = start == 0 || track.kind != MediaKind::Video;
                    is_from_start && end >= index.presentation_end()
                }
                _ => false,
            }
        };
        let is_played = |track: &&MovieTrack| matches!(track.track.kind, MediaKind::Video | MediaKind::Audio);
        self.tracks.iter().filter(is_played).all(plays_all)
    }

    /// Returns why the tracks cannot be written. `input_len` is the size of the files that have the data.
    pub(super) fn check(&self, input_len: u64) -> Result<(), WriteError> {
        if self.tracks.iter().all(|track| track.index.is_empty()) {
            return Err(WriteError::NoPackets);
        }
        if self.tracks.iter().any(|track| track.track.is_external) {
            return Err(WriteError::External);
        }
        // Several tracks can have the same data, but a small file must not become a very large one.
        let (_, data_len) = self.totals();
        if data_len / MAX_GROWTH > input_len {
            return Err(WriteError::TooLarge);
        }
        self.check_protection()
    }

    /// Writes the file. [`prepare`](Self::prepare) must be called before.
    pub(super) fn write<R: Read + Seek, W: Write>(
        &self,
        inputs: &mut Inputs<R>,
        mut output: W,
        layout: Layout,
    ) -> Result<W, WriteError> {
        self.check(inputs.len())?;
        match layout {
            Layout::Fragments { min_duration_ns } => self.write_fragments(inputs, &mut output, min_duration_ns)?,
            _ => self.write_with_index(inputs, &mut output, layout == Layout::IndexFirst)?,
        }
        output.flush().map_err(WriteError::Write)?;
        Ok(output)
    }

    /// Returns where the packets go, and everything that comes before them: the start of the file, the index, and the header of the data. The index
    /// comes after the data if `is_first` is false.
    fn encode_start(&self, is_first: bool) -> Result<(Plan, [Vec<u8>; 3]), WriteError> {
        let mut plan = self.plan();
        let start = encode_file_type(&self.info, false);
        let data_header = match u32::try_from(plan.data_len + BOX_HEADER_LEN as u64) {
            Ok(size) => {
                let mut header = Vec::new();
                put_u32(&mut header, size);
                header.extend_from_slice(&kind::MDAT);
                header
            }
            Err(_) => large_box_header(kind::MDAT, plan.data_len).to_vec(),
        };
        let data_start = (start.len() + data_header.len()) as u64;
        plan.move_to(data_start);
        let position = if is_first {
            start.len() as u64
        } else {
            data_start + plan.data_len
        };
        let mut index = self.encode_index(&plan, position)?;
        if is_first {
            // Its size depends on whether offsets need 64 bits, and they depend on its size. It can only grow, and only once
            // for each track.
            loop {
                let len = index.len();
                plan.move_to(data_start + len as u64);
                index = self.encode_index(&plan, position)?;
                if index.len() == len {
                    break;
                }
            }
        }
        Ok((plan, [start, index, data_header]))
    }

    /// Returns the size of the file with its index at the start.
    pub(super) fn encoded_len(&self) -> Result<u64, WriteError> {
        let (plan, start) = self.encode_start(true)?;
        let start_len: usize = start.iter().map(Vec::len).sum();
        Ok(start_len as u64 + plan.data_len)
    }

    fn write_with_index<R: Read + Seek>(
        &self,
        inputs: &mut Inputs<R>,
        output: &mut impl Write,
        is_first: bool,
    ) -> Result<(), WriteError> {
        let (plan, [start, index, data_header]) = self.encode_start(is_first)?;
        let mut write = |bytes: &[u8]| output.write_all(bytes).map_err(WriteError::Write);
        write(&start)?;
        if is_first {
            write(&index)?;
        }
        write(&data_header)?;
        let mut cursors = vec![(SampleCursor::default(), 0); self.tracks.len()];
        let mut numbers = vec![0; self.tracks.len()];
        let changes = self.changes();
        let mut data = DataCopy::default();
        for track in &plan.order {
            let (cursor, chunk) = &mut cursors[*track];
            let sample_count = plan.chunks[*track][*chunk].sample_count;
            *chunk += 1;
            for _ in 0..sample_count {
                if let Some(sample) = cursor.next(&self.tracks[*track].index) {
                    let number = numbers[*track];
                    numbers[*track] += 1;
                    data.push(&sample, number, changes[*track].as_ref(), inputs, output)?;
                }
            }
        }
        data.finish(inputs, output)?;
        if !is_first {
            output.write_all(&index).map_err(WriteError::Write)?;
        }
        Ok(())
    }

    /// Groups the packets into chunks.
    fn plan(&self) -> Plan {
        let mut plan = Plan {
            chunks: vec![Vec::new(); self.tracks.len()],
            ..Plan::default()
        };
        let mut positions = self.positions();
        // The track of the last chunk, and when it ends at the latest.
        let mut current = None;
        while let Some(track) = next_track(
            self.tracks.iter().map(|track| (&track.track, &track.index)),
            &mut positions,
        ) {
            let Some(NextPacket { sample, time_ns, .. }) = positions[track].next.take() else {
                break;
            };
            let chunks = &mut plan.chunks[track];
            let is_same = |chunk: &&mut Chunk| {
                chunk.description == sample.description
                    && current.is_some_and(|(other, end_ns)| other == track && time_ns < end_ns)
            };
            match chunks.last_mut().filter(is_same) {
                Some(chunk) => {
                    chunk.len += u64::from(sample.len);
                    chunk.sample_count += 1;
                }
                None => {
                    chunks.push(Chunk {
                        offset: plan.data_len,
                        len: sample.len.into(),
                        sample_count: 1,
                        description: sample.description,
                    });
                    plan.order.push(track);
                    current = Some((track, time_ns.saturating_add(MAX_CHUNK_NS)));
                }
            }
            plan.data_len += u64::from(sample.len);
        }
        plan
    }

    fn positions(&self) -> Vec<Position> {
        let timescale = self.info.timescale;
        self.tracks.iter().map(|track| track.position(timescale)).collect()
    }

    /// Encodes the index, which will be at `position` in the file.
    fn encode_index(&self, plan: &Plan, position: u64) -> Result<Vec<u8>, WriteError> {
        let tracks = self.tracks.iter().zip(&plan.chunks).map(|(track, chunks)| OutputTrack {
            track: &track.track,
            entries: self.output_entries(track),
            index: &track.index,
            chunks,
            edits: &track.track.edits,
            grouping: self.output_grouping(track),
            group_descriptions: self.output_group_descriptions(track),
            groups: self.output_groups(track, 0, track.index.len()),
            auxiliary: self.output_auxiliary(track),
        });
        let movie = OutputMovie {
            info: &self.info,
            tracks: tracks.collect(),
            extras: self.output_extras(),
            fragmented_duration: None,
            position,
        };
        movie.encode().ok_or(WriteError::TooLarge)
    }

    fn write_fragments<R: Read + Seek>(
        &self,
        inputs: &mut Inputs<R>,
        output: &mut impl Write,
        min_duration_ns: u64,
    ) -> Result<(), WriteError> {
        const DEFAULT_DURATION_NS: i64 = 1_000_000_000;

        let timescale = self.info.timescale;
        let empty = SampleIndex::default();
        let schedules: Vec<_> = self
            .tracks
            .iter()
            .map(|track| track.edits_for_fragments(timescale))
            .collect();
        let tracks = self
            .tracks
            .iter()
            .zip(&schedules)
            .map(|(track, (_, edits))| OutputTrack {
                track: &track.track,
                entries: self.output_entries(track),
                index: &empty,
                chunks: &[],
                edits,
                grouping: None,
                group_descriptions: self.output_group_descriptions(track),
                groups: Vec::new(),
                auxiliary: OutputAuxiliary::None,
            });
        let ends = self.tracks.iter().zip(&schedules).map(|(track, (start, _))| {
            let end = track.index.presentation_end().saturating_add(*start);
            rescale(end, track.track.timescale, timescale)
        });
        let movie = OutputMovie {
            info: &self.info,
            fragmented_duration: Some(ends.max().unwrap_or(0)),
            tracks: tracks.collect(),
            extras: self.output_extras(),
            position: 0,
        };
        let index = movie.encode().ok_or(WriteError::TooLarge)?;
        output
            .write_all(&encode_file_type(&self.info, true))
            .map_err(WriteError::Write)?;
        output.write_all(&index).map_err(WriteError::Write)?;

        let min_duration_ns = i64::try_from(min_duration_ns).unwrap_or(i64::MAX);
        let is_main = |track: &MovieTrack| track.track.kind == MediaKind::Video && !track.index.is_empty();
        let main = self.tracks.iter().position(is_main);
        let mut positions = self.positions();
        let mut numbers = vec![0; self.tracks.len()];
        let changes = self.changes();
        let auxiliaries: Vec<_> = self.tracks.iter().map(|track| self.output_auxiliary(track)).collect();
        let mut data = DataCopy::default();
        for sequence_number in 1u32.. {
            let waiting = self.tracks.iter().zip(&mut positions);
            let waiting =
                waiting.filter_map(|(track, position)| Some(position.peek(&track.track, &track.index)?.time_ns));
            let Some(start_ns) = waiting.min() else {
                break;
            };
            let next_ns = start_ns.saturating_add(min_duration_ns);
            // The fragment ends where the next one can start. It has at least one packet.
            let without_video = next_ns.max(start_ns.saturating_add(DEFAULT_DURATION_NS));
            let end_of = |main: usize| {
                if positions[main].next?.time_ns >= without_video {
                    return None;
                }
                let MovieTrack { track, index, .. } = &self.tracks[main];
                let keyframe = positions[main].next_keyframe(track, index, next_ns.max(start_ns.saturating_add(1)));
                Some(keyframe.unwrap_or(i64::MAX))
            };
            let end = main.and_then(end_of).unwrap_or(without_video);
            let mut parts = Vec::new();
            let mut samples = Vec::new();
            let mut counts = vec![0u32; self.tracks.len()];
            for (number, track) in self.tracks.iter().enumerate() {
                let start = schedules[number].0;
                while let Some(NextPacket { sample, .. }) = positions[number]
                    .peek(&track.track, &track.index)
                    .filter(|next| next.time_ns < end || end == i64::MAX)
                {
                    positions[number].next = None;
                    let part = parts.last_mut().filter(|part: &&mut FragmentPart<'_>| {
                        (part.track_id, part.entry) == (track.track.id, sample.description)
                    });
                    let part = match part {
                        Some(part) => part,
                        None => {
                            parts.push(FragmentPart {
                                track_id: track.track.id,
                                start: sample.time.saturating_add(start),
                                entry: sample.description,
                                samples: Vec::new(),
                                grouping: self.output_grouping(track),
                                groups: Vec::new(),
                                auxiliary: Vec::new(),
                            });
                            let last = parts.len() - 1;
                            &mut parts[last]
                        }
                    };
                    part.samples.push(NewSample::from(&sample));
                    let position = numbers[number] + counts[number];
                    counts[number] += 1;
                    part.auxiliary.extend(auxiliaries[number].get(position, &sample));
                    samples.push((number, position, sample));
                }
                for part in parts.iter_mut().filter(|part| part.track_id == track.track.id) {
                    let count = u32::try_from(part.samples.len()).unwrap_or(u32::MAX);
                    part.groups = self.output_groups(track, numbers[number], count);
                    numbers[number] += count;
                }
            }
            let header = encode_fragment(sequence_number, &parts).ok_or(WriteError::TooLarge)?;
            output.write_all(&header).map_err(WriteError::Write)?;
            for (track, number, sample) in &samples {
                data.push(sample, *number, changes[*track].as_ref(), inputs, output)?;
            }
            data.finish(inputs, output)?;
        }
        Ok(())
    }
}

impl Plan {
    /// Moves the data, which now starts at `start`.
    fn move_to(&mut self, start: u64) {
        let first = |chunks: &Vec<Chunk>| chunks.first().map(|chunk| chunk.offset);
        let Some(old_start) = self.chunks.iter().filter_map(first).min() else {
            return;
        };
        for chunk in self.chunks.iter_mut().flatten() {
            chunk.offset = chunk.offset - old_start + start;
        }
    }
}

/// Copies the data of packets, those that follow each other in the input at once.
#[derive(Debug, Default)]
struct DataCopy {
    start: u64,
    len: u64,
    buffer: Vec<u8>,
}

impl DataCopy {
    /// Copies a packet, or what `change` makes of it. `number` is its position in the track.
    fn push<R: Read + Seek>(
        &mut self,
        sample: &Sample,
        number: u32,
        change: Option<&Change<'_>>,
        inputs: &mut Inputs<R>,
        output: &mut impl Write,
    ) -> Result<(), WriteError> {
        if let Some(change) = change {
            self.finish(inputs, output)?;
            change.read(sample, number, inputs, &mut self.buffer)?;
            change.encrypt(sample, number, &mut self.buffer)?;
            return output.write_all(&self.buffer).map_err(WriteError::Write);
        }
        let len = u64::from(sample.len);
        if self.start + self.len != sample.offset || self.len + len > BUFFER_LEN {
            self.finish(inputs, output)?;
            self.start = sample.offset;
        }
        self.len += len;
        Ok(())
    }

    fn finish<R: Read + Seek>(&mut self, inputs: &mut Inputs<R>, output: &mut impl Write) -> Result<(), WriteError> {
        // A packet can be larger than the buffer.
        while self.len > 0 {
            let len = self.len.min(BUFFER_LEN);
            inputs.read_to(self.start, len, &mut self.buffer)?;
            output.write_all(&self.buffer).map_err(WriteError::Write)?;
            self.start += len;
            self.len -= len;
        }
        Ok(())
    }
}
