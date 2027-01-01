//! Copies the tracks of a file.

use std::io::{self, Read, Seek, Write};
use std::{error, fmt};

use super::encode::{encode_file_type, encode_fragment, FragmentPart, OutputMovie, OutputTrack};
use super::order::{next_track, Position};
use super::{Edit, MediaKind, MovieInfo, Track};
use crate::boxes::{kind, large_box_header, put_u32, BOX_HEADER_LEN};
use crate::index::{Chunk, NewSample, Sample, SampleCursor, SampleIndex};
use crate::movie::rescale;
use crate::parse::{shift_of, Grouping, ParseError, SampleGroups, Source, TrackSamples};

/// Normal speed, in an edit list.
const NORMAL_SPEED: u32 = 1 << 16;

/// Longest chunk, in nanoseconds, unless its packets are longer. A player reads a chunk at once.
const MAX_CHUNK_NS: i64 = 1_000_000_000;

/// How many times the data of a copy can be larger than the input.
const MAX_GROWTH: u64 = 4;

/// How much data is copied at once.
const BUFFER_LEN: u64 = 256 * 1024;

/// How a file is organized.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Layout {
    /// The index, then all the packets: a player can start before it has the whole file.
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
    /// A track is encrypted.
    Encrypted,
}

impl fmt::Display for WriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read(_) => write!(f, "failed to read the input"),
            Self::Write(_) => write!(f, "failed to write the output"),
            Self::NoPackets => write!(f, "there is no packet to write"),
            Self::TooLarge => write!(f, "the file would be too large"),
            Self::External => write!(f, "the packets of a track are in another file"),
            Self::Encrypted => write!(f, "encrypted tracks cannot be copied"),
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
    source: Source<R>,
    info: MovieInfo,
    extras: Vec<Vec<u8>>,
    tracks: Vec<MovieTrack>,
}

/// A track with its packets.
#[derive(Debug)]
struct MovieTrack {
    track: Track,
    /// The times start at zero.
    index: SampleIndex,
    groups: SampleGroups,
    /// Present when the packets are made of samples that have no size and duration of their own in the file.
    grouping: Option<Grouping>,
}

/// Where the packets of a file go.
#[derive(Debug, Default)]
struct Plan {
    /// The track of each chunk, in the order of the file.
    order: Vec<usize>,
    /// For each track. The positions are relative to the start of the data.
    chunks: Vec<Vec<Chunk>>,
    data_len: u64,
}

impl MovieTrack {
    fn new(track: Track, samples: TrackSamples) -> Self {
        let grouping = samples.grouping.filter(|grouping| {
            let sizes = samples.index.sizes().iter();
            let has_same = || {
                sizes
                    .zip(samples.index.durations())
                    .all(|(len, duration)| grouping.is_for(*len, duration))
            };
            samples.is_grouped && has_same()
        });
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
        }
    }

    /// Returns when a sample is decoded, in nanoseconds and without the edit list.
    fn position(&self, timescale: u32) -> Position {
        let shift = shift_of(&self.track.edits, timescale, self.track.timescale);
        Position::new(&self.index, shift.unwrap_or(0))
    }

    /// Changes the edit list so that it is right without fragments, and when the times start at zero instead of `first_time`.
    fn normalize_edits(&mut self, first_time: u64, has_fragments: bool, timescale: u32) {
        let track = &mut self.track;
        let to_movie = |time| rescale(time, track.timescale, timescale);
        let end = self.index.presentation_end();
        if track.edits.is_empty() && first_time > 0 {
            track.edits = vec![Edit::nothing(to_movie(first_time)), Edit::new(0, 0)];
        } else if first_time > 0 {
            let mut edits = Vec::with_capacity(track.edits.len() + 1);
            for mut edit in track.edits.drain(..) {
                if let Some(time) = edit.media_time {
                    // This part plays nothing until the first packet.
                    let missing = to_movie(first_time.saturating_sub(time));
                    if missing > 0 {
                        edits.push(Edit::nothing(missing));
                        // Zero means up to the end.
                        edit.duration = match edit.duration {
                            0 => 0,
                            duration => duration.saturating_sub(missing).max(1),
                        };
                    }
                    edit.media_time = Some(time.saturating_sub(first_time));
                }
                edits.push(edit);
            }
            track.edits = edits;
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

impl Edit {
    fn new(duration: u64, media_time: u64) -> Self {
        Self {
            duration,
            media_time: Some(media_time),
            rate: NORMAL_SPEED,
        }
    }

    fn nothing(duration: u64) -> Self {
        Self {
            duration,
            media_time: None,
            rate: NORMAL_SPEED,
        }
    }
}

/// Returns the lowest number that all the time scales divide, or the first one if it is too large.
fn common_timescale(timescales: impl Iterator<Item = u32>) -> u32 {
    fn divisor(mut a: u64, mut b: u64) -> u64 {
        while b > 0 {
            (a, b) = (b, a % b);
        }
        a
    }
    let mut first = None;
    let mut common = 1;
    for timescale in timescales.map(u64::from).filter(|timescale| *timescale > 0) {
        first.get_or_insert(timescale);
        common = common / divisor(common, timescale) * timescale;
        if i32::try_from(common).is_err() {
            common = first.unwrap_or(1);
            break;
        }
    }
    u32::try_from(common).unwrap_or(1)
}

impl<R: Read + Seek> Movie<R> {
    pub(super) fn new(
        source: Source<R>,
        info: MovieInfo,
        extras: Vec<Vec<u8>>,
        tracks: Vec<(Track, TrackSamples)>,
    ) -> Self {
        let mut movie = Self {
            source,
            info,
            extras,
            tracks: Vec::with_capacity(tracks.len()),
        };
        let old_timescale = movie.info.timescale;
        // Tracks that do not start at zero get an edit list, which must be exact.
        let starts_later = tracks.iter().any(|(_, samples)| samples.first_time() > 0);
        if old_timescale == 0 || starts_later {
            let timescales = tracks.iter().map(|(track, _)| track.timescale);
            movie.info.timescale = common_timescale([old_timescale].into_iter().chain(timescales));
        }
        let timescale = movie.info.timescale;
        for (mut track, samples) in tracks {
            for edit in &mut track.edits {
                edit.duration = match old_timescale {
                    0 => 0,
                    _ => rescale(edit.duration, old_timescale, timescale),
                };
            }
            // Two tracks cannot have the same number.
            let is_used = |id: u32| id == 0 || movie.tracks.iter().any(|other| other.track.id == id);
            if is_used(track.id) {
                track.id = (1..).find(|id| !is_used(*id)).unwrap_or(0);
            }
            let (first_time, has_fragments) = (samples.first_time(), samples.has_fragments());
            let mut track = MovieTrack::new(track, samples);
            track.normalize_edits(first_time, has_fragments, timescale);
            movie.tracks.push(track);
        }
        movie
    }

    /// Returns the tracks.
    pub fn tracks(&self) -> impl ExactSizeIterator<Item = &Track> {
        self.tracks.iter().map(|track| &track.track)
    }

    /// Removes the tracks for which `is_kept` returns `false`.
    pub fn retain_tracks(&mut self, mut is_kept: impl FnMut(&Track) -> bool) {
        self.tracks.retain(|track| is_kept(&track.track));
    }

    /// Returns the number of packets of all the tracks, and the size of their data.
    pub(crate) fn totals(&self) -> (u64, u64) {
        let totals = self
            .tracks
            .iter()
            .map(|MovieTrack { index, .. }| (u64::from(index.len()), index.data_len()));
        totals.fold((0, 0), |sum, track| (sum.0 + track.0, sum.1 + track.1))
    }

    /// Returns whether the file tells that it is of this type.
    pub(crate) fn has_file_type(&self, file_type: &[u8]) -> bool {
        encode_file_type(&self.info, false) == file_type
    }

    /// Must be called when something else has moved the input.
    pub(crate) fn forget_position(&mut self) {
        self.source.forget_position();
    }

    /// Returns why the tracks cannot be written.
    pub(crate) fn check(&self) -> Result<(), WriteError> {
        if self.tracks.iter().all(|track| track.index.is_empty()) {
            return Err(WriteError::NoPackets);
        }
        if self.tracks.iter().any(|track| track.track.is_external) {
            return Err(WriteError::External);
        }
        // Several tracks can have the same data, but a small file must not become a very large one.
        let (_, data_len) = self.totals();
        if data_len / MAX_GROWTH > self.source.len() {
            return Err(WriteError::TooLarge);
        }
        let mut entries = self.tracks.iter().flat_map(|track| &track.track.entries);
        if entries.any(super::SampleEntry::is_encrypted) {
            return Err(WriteError::Encrypted);
        }
        Ok(())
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
    pub fn write<W: Write>(&mut self, mut output: W, layout: Layout) -> Result<W, WriteError> {
        self.check()?;
        match layout {
            Layout::Fragments { min_duration_ns } => self.write_fragments(&mut output, min_duration_ns)?,
            _ => self.write_with_index(&mut output, layout == Layout::IndexFirst)?,
        }
        output.flush().map_err(WriteError::Write)?;
        Ok(output)
    }

    fn write_with_index(&mut self, output: &mut impl Write, is_first: bool) -> Result<(), WriteError> {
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
        let mut index = self.encode_index(&plan)?;
        if is_first {
            // Its size depends on whether offsets need 64 bits, and they depend on its size. It can only grow, and only once
            // for each track.
            loop {
                let len = index.len();
                plan.move_to(data_start + len as u64);
                index = self.encode_index(&plan)?;
                if index.len() == len {
                    break;
                }
            }
        }

        let mut write = |bytes: &[u8]| output.write_all(bytes).map_err(WriteError::Write);
        write(&start)?;
        if is_first {
            write(&index)?;
        }
        write(&data_header)?;
        let mut cursors = vec![(SampleCursor::default(), 0); self.tracks.len()];
        let mut data = DataCopy::default();
        for track in &plan.order {
            let (cursor, chunk) = &mut cursors[*track];
            let sample_count = plan.chunks[*track][*chunk].sample_count;
            *chunk += 1;
            for _ in 0..sample_count {
                if let Some(sample) = cursor.next(&self.tracks[*track].index) {
                    data.push(&sample, &mut self.source, output)?;
                }
            }
        }
        data.finish(&mut self.source, output)?;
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
            let Some((sample, time_ns)) = positions[track].next.take() else {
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

    fn encode_index(&self, plan: &Plan) -> Result<Vec<u8>, WriteError> {
        let tracks = self.tracks.iter().zip(&plan.chunks).map(|(track, chunks)| OutputTrack {
            track: &track.track,
            index: &track.index,
            chunks,
            edits: &track.track.edits,
            grouping: track.grouping,
            group_descriptions: &track.groups.descriptions,
            groups: track.groups.slice(0, track.index.len()),
        });
        let movie = OutputMovie {
            info: &self.info,
            tracks: tracks.collect(),
            extras: &self.extras,
            fragmented_duration: None,
        };
        movie.encode().ok_or(WriteError::TooLarge)
    }

    fn write_fragments(&mut self, output: &mut impl Write, min_duration_ns: u64) -> Result<(), WriteError> {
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
                index: &empty,
                chunks: &[],
                edits,
                grouping: None,
                group_descriptions: &track.groups.descriptions,
                groups: Vec::new(),
            });
        let ends = self.tracks.iter().zip(&schedules).map(|(track, (start, _))| {
            let end = track.index.presentation_end().saturating_add(*start);
            rescale(end, track.track.timescale, timescale)
        });
        let movie = OutputMovie {
            info: &self.info,
            fragmented_duration: Some(ends.max().unwrap_or(0)),
            tracks: tracks.collect(),
            extras: &self.extras,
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
        let mut data = DataCopy::default();
        for sequence_number in 1u32.. {
            let waiting = self.tracks.iter().zip(&mut positions);
            let waiting = waiting.filter_map(|(track, position)| Some(position.peek(&track.track, &track.index)?.1));
            let Some(start_ns) = waiting.min() else {
                break;
            };
            let next_ns = start_ns.saturating_add(min_duration_ns);
            // The fragment ends where the next one can start. It has at least one packet.
            let without_video = next_ns.max(start_ns.saturating_add(DEFAULT_DURATION_NS));
            let end_of = |main: usize| {
                let (_, video_ns) = positions[main].next?;
                if video_ns >= without_video {
                    return None;
                }
                let MovieTrack { track, index, .. } = &self.tracks[main];
                let keyframe = positions[main].next_keyframe(track, index, next_ns.max(start_ns.saturating_add(1)));
                Some(keyframe.unwrap_or(i64::MAX))
            };
            let end = main.and_then(end_of).unwrap_or(without_video);
            let mut parts = Vec::new();
            let mut samples = Vec::new();
            for (number, track) in self.tracks.iter().enumerate() {
                let start = schedules[number].0;
                while let Some((sample, _)) = positions[number]
                    .peek(&track.track, &track.index)
                    .filter(|(_, time_ns)| *time_ns < end || end == i64::MAX)
                {
                    positions[number].next = None;
                    let part = parts.last_mut().filter(|part: &&mut FragmentPart| {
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
                                grouping: track.grouping,
                                groups: Vec::new(),
                            });
                            let last = parts.len() - 1;
                            &mut parts[last]
                        }
                    };
                    part.samples.push(NewSample::from(&sample));
                    samples.push(sample);
                }
                for part in parts.iter_mut().filter(|part| part.track_id == track.track.id) {
                    let count = u32::try_from(part.samples.len()).unwrap_or(u32::MAX);
                    part.groups = track.groups.slice(numbers[number], count);
                    numbers[number] += count;
                }
            }
            let header = encode_fragment(sequence_number, &parts).ok_or(WriteError::TooLarge)?;
            output.write_all(&header).map_err(WriteError::Write)?;
            for sample in &samples {
                data.push(sample, &mut self.source, output)?;
            }
            data.finish(&mut self.source, output)?;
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
    fn push<R: Read + Seek>(
        &mut self,
        sample: &Sample,
        source: &mut Source<R>,
        output: &mut impl Write,
    ) -> Result<(), WriteError> {
        let len = u64::from(sample.len);
        if self.start + self.len != sample.offset || self.len + len > BUFFER_LEN {
            self.finish(source, output)?;
            self.start = sample.offset;
        }
        self.len += len;
        Ok(())
    }

    fn finish<R: Read + Seek>(&mut self, source: &mut Source<R>, output: &mut impl Write) -> Result<(), WriteError> {
        // A packet can be larger than the buffer.
        while self.len > 0 {
            let len = self.len.min(BUFFER_LEN);
            source.read_to(self.start, len, &mut self.buffer)?;
            output.write_all(&self.buffer).map_err(WriteError::Write)?;
            self.start += len;
            self.len -= len;
        }
        Ok(())
    }
}
