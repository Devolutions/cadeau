//! Rewrites recordings as plain files whose index is at the start, and reads their frames.

use std::fs::File;
use std::io::{self, BufWriter, Read, Seek, Write};
use std::path::Path;
use std::{error, fmt};

use crate::boxes::{kind, large_box_header, put_u32, BOX_HEADER_LEN};
use crate::codec::{entry_colour, entry_opus_head, entry_size, Codec, Unpacker};
use crate::event;
use crate::file::{self, Layout, WriteError};
use crate::header::{AudioTrack, Colour, Dimensions};
use crate::index::{Sample, SampleCursor, SampleIndex};
use crate::movie::{encode_file_type, encode_movie, TrackHeader, TrackKind};
use crate::mux::{Frame, MuxError, Track};
use crate::opus;
use crate::parse::{read_recording, Movie, ParseError, RecordedTrack, Source};

/// Error returned when a recording cannot be rewritten.
#[derive(Debug)]
#[non_exhaustive]
pub enum RemuxError {
    /// The input or the output file could not be opened.
    Open(io::Error),
    /// The recording cannot be read.
    Parse(ParseError),
    /// The output cannot be written.
    Mux(MuxError),
}

impl fmt::Display for RemuxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Open(_) => write!(f, "failed to open a file"),
            Self::Parse(_) => write!(f, "failed to read the recording"),
            Self::Mux(_) => write!(f, "failed to write the recording"),
        }
    }
}

impl error::Error for RemuxError {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        match self {
            Self::Open(error) => Some(error),
            Self::Parse(error) => Some(error),
            Self::Mux(error) => Some(error),
        }
    }
}

impl From<ParseError> for RemuxError {
    fn from(error: ParseError) -> Self {
        Self::Parse(error)
    }
}

impl From<MuxError> for RemuxError {
    fn from(error: MuxError) -> Self {
        Self::Mux(error)
    }
}

/// Existing MP4 file, whose end may be missing or damaged.
///
/// It can be what a [`Muxer`](crate::Muxer) wrote, finished or not, or a file from another writer, if its first video
/// track is supported and has no reordered frames. Its first sound track is read too, if it is supported. [`remux`](Self::remux) writes a copy without encoding the frames
/// again.
#[derive(Debug)]
pub struct Recording<R> {
    source: Source<R>,
    movie: Movie,
}

impl<R: Read + Seek> Recording<R> {
    /// Reads the index of a recording, from its fragments if needed.
    ///
    /// The file may stop anywhere after its description. An incomplete frame is dropped, and so is an incomplete `moof`.
    /// What comes after invalid data is ignored too.
    ///
    /// # Errors
    ///
    /// Fails when the input fails, or when it has no description of a supported video track.
    pub fn parse(reader: R) -> Result<Self, ParseError> {
        let mut source = Source::new(reader)?;
        let movie = read_recording(&mut source)?;
        Ok(Self { source, movie })
    }

    /// Returns the codec of the frames.
    pub fn codec(&self) -> Codec {
        self.movie.codec
    }

    /// Returns the description of the sound, if the file has some that can be read.
    pub fn audio(&self) -> Option<AudioTrack> {
        let entry = self.movie.audio.as_ref()?.header.descriptions.first()?;
        Some(AudioTrack::opus(entry_opus_head(entry)?.to_bytes()))
    }

    /// Returns the size of the first frames, in pixels. It may change later in the recording.
    pub fn dimensions(&self) -> Dimensions {
        let entry = self.movie.video.header.descriptions.first();
        entry
            .and_then(|entry| entry_size(entry))
            .unwrap_or(Dimensions::new(0, 0))
    }

    /// Returns the colour description of the first frames, if the file has one. The frames can have another one.
    pub fn colour(&self) -> Option<Colour> {
        entry_colour(self.movie.video.header.descriptions.first()?)
    }

    /// Returns whether there are [events](Frame::event).
    pub fn has_events(&self) -> bool {
        self.movie
            .events
            .as_ref()
            .is_some_and(|events| !events.samples.index.is_empty())
    }

    /// Returns the names and the values that tell what the file is. `TITLE` and `COMMENT` are the last ones.
    pub fn tags(&self) -> &[(String, String)] {
        &self.movie.tags
    }

    /// Returns the number of frames of the video that can be read.
    pub fn frame_count(&self) -> u32 {
        self.movie.video.samples.index.len()
    }

    /// Returns the time at which the last frame ends, or the sound if it is longer, in nanoseconds.
    pub fn duration_ns(&self) -> u64 {
        let video = &self.movie.video;
        let video_end = to_ns(video.samples.index.duration(), video.header.timescale);
        let audio_end = self.movie.audio.as_ref().map_or(0, |audio| {
            // The delay of the decoder makes the sound end earlier.
            let duration = audio.samples.index.duration().saturating_sub(audio.header.delay.into());
            track_time_ns(&audio.header, duration).unwrap_or(0)
        });
        video_end.max(audio_end)
    }

    /// Writes a copy of the recording to `output`, which is returned.
    ///
    /// The copy is a plain MP4 file with its index at the start, so that players can begin before they have all of it.
    /// Frames, sound, events, tags and times are the same as in the input. Other tracks and metadata are not copied.
    ///
    /// # Errors
    ///
    /// Fails when there are no frames, or when the input or the output fails.
    pub fn remux<W: Write>(mut self, mut output: W) -> Result<W, RemuxError> {
        if self.movie.video.samples.index.is_empty() {
            return Err(MuxError::NoFrames.into());
        }
        let tracks: Vec<_> = self.movie.tracks().collect();
        let order = chunk_order(&tracks);
        let mut copies: Vec<_> = tracks
            .iter()
            .map(|track| (&track.header, track.samples.index.clone()))
            .collect();
        let start =
            encode_start(self.movie.codec, &mut copies, &order, &self.movie.tags).ok_or(MuxError::TooManyFrames)?;
        drop(copies);
        output.write_all(&start).map_err(MuxError::Io)?;

        let mut buffer = Vec::new();
        for place in order {
            let chunk = tracks[place.track].samples.index.chunks()[place.chunk];
            let end = chunk.offset + chunk.len;
            let mut position = chunk.offset;
            while position < end {
                const BUFFER_LEN: u64 = 256 * 1024;
                let len = BUFFER_LEN.min(end - position);
                self.source.read_to(position, len, &mut buffer)?;
                output.write_all(&buffer).map_err(MuxError::Io)?;
                position += len;
            }
        }
        output.flush().map_err(MuxError::Io)?;
        Ok(output)
    }

    /// Returns whether the file comes from a [`Muxer`](crate::Muxer), and this has all that is in `movie`.
    fn has_all(&self, movie: &file::Movie<R>) -> bool {
        let indexes = self.movie.tracks().map(|track| &track.samples.index);
        let totals = indexes.fold((0, 0), |sum, index| {
            (sum.0 + u64::from(index.len()), sum.1 + index.data_len())
        });
        movie.has_file_type(&encode_file_type(self.movie.codec)) && movie.totals() == totals
    }

    /// Reads the frames, for instance to decode them.
    pub fn into_frames(self) -> Frames<R> {
        let unpackers = self
            .movie
            .video
            .header
            .descriptions
            .iter()
            .map(|entry| Unpacker::from_entry(self.movie.codec, entry))
            .collect();
        Frames {
            recording: self,
            unpackers,
            positions: Default::default(),
            last_track: None,
            sample: Vec::new(),
            data: Vec::new(),
        }
    }
}

/// A chunk of a file with several tracks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Place {
    track: usize,
    chunk: usize,
}

/// Returns all the chunks, in the order of the input. Those of a track stay in order.
fn chunk_order(tracks: &[&RecordedTrack]) -> Vec<Place> {
    let chunk_count = tracks.iter().map(|track| track.samples.index.chunks().len()).sum();
    let mut next = vec![0; tracks.len()];
    let mut order = Vec::with_capacity(chunk_count);
    loop {
        let waiting = tracks.iter().zip(&next).enumerate();
        let offsets = waiting.filter_map(|(track, (recorded, chunk))| {
            let offset = recorded.samples.index.chunks().get(*chunk)?.offset;
            Some((offset, Place { track, chunk: *chunk }))
        });
        let Some((_, place)) = offsets.min_by_key(|(offset, _)| *offset) else {
            return order;
        };
        next[place.track] += 1;
        order.push(place);
    }
}

/// Encodes everything that comes before the frames, and moves the chunks to where they will be: one after the other, in
/// the given order.
fn encode_start(
    codec: Codec,
    tracks: &mut [(&TrackHeader, SampleIndex)],
    order: &[Place],
    tags: &[(String, String)],
) -> Option<Vec<u8>> {
    let mut start = encode_file_type(codec);
    let data_len = tracks.iter().map(|(_, index)| index.data_len()).sum();
    let data_header = match u32::try_from(data_len + BOX_HEADER_LEN as u64) {
        Ok(size) => {
            let mut header = Vec::new();
            put_u32(&mut header, size);
            header.extend_from_slice(&kind::MDAT);
            header
        }
        Err(_) => large_box_header(kind::MDAT, data_len).to_vec(),
    };

    let mut encode_at = |mut offset: u64| {
        for place in order {
            let (_, index) = &mut tracks[place.track];
            let len = index.chunks()[place.chunk].len;
            index.move_chunk(place.chunk, offset);
            offset += len;
        }
        let tracks: Vec<_> = tracks.iter().map(|(track, index)| (*track, index)).collect();
        encode_movie(&tracks, tags)
    };
    let mut movie = encode_at(0)?;
    // The size of the index depends on whether offsets need 64 bits, and they depend on the size of the index. It can
    // only grow, and only once for each track.
    loop {
        let len = movie.len();
        movie = encode_at((start.len() + len + data_header.len()) as u64)?;
        if movie.len() == len {
            break;
        }
    }
    start.extend_from_slice(&movie);
    start.extend_from_slice(&data_header);
    Some(start)
}

/// Returns the time in the file of a time of a track besides the video, or `None` if it is before the start.
fn track_time_ns(header: &TrackHeader, time: u64) -> Option<u64> {
    let time = i128::from(time) + i128::from(header.start);
    let time = u64::try_from(time.max(-1)).ok()?;
    Some(to_ns(time, header.timescale))
}

fn to_ns(time: u64, timescale: u32) -> u64 {
    let timescale = u128::from(timescale);
    let ns = (u128::from(time) * 1_000_000_000 + timescale / 2) / timescale;
    u64::try_from(ns).unwrap_or(u64::MAX)
}

/// Returns the last time for which [`to_ns`] does not give more than `ns`.
fn from_ns(ns: u64, timescale: u32) -> u64 {
    let timescale = u128::from(timescale);
    let time = ((u128::from(ns) + 1) * timescale - timescale / 2 - 1) / 1_000_000_000;
    u64::try_from(time).unwrap_or(u64::MAX)
}

/// The frames of a [`Recording`], with its sound and its events.
#[derive(Debug)]
pub struct Frames<R> {
    recording: Recording<R>,
    /// For each description of the video.
    unpackers: Vec<Option<Unpacker>>,
    /// For each of [`TRACKS`].
    positions: [Position; TRACKS.len()],
    last_track: Option<Track>,
    sample: Vec<u8>,
    /// The last frame.
    data: Vec<u8>,
}

/// The tracks, in the order of the frames that have the same time.
const TRACKS: [Track; 3] = [Track::Video, Track::Audio, Track::Events];

/// What comes next in a track.
#[derive(Debug, Default)]
struct Position {
    cursor: SampleCursor,
    /// The next sample, which is no longer in the cursor, and its time in nanoseconds.
    next: Option<(Sample, u64)>,
    is_disabled: bool,
}

impl Position {
    /// Returns the time of the next sample, or `None` at the end.
    fn peek(&mut self, track: &RecordedTrack) -> Option<u64> {
        if self.is_disabled {
            return None;
        }
        while self.next.is_none() {
            let sample = self.cursor.next(&track.samples.index)?;
            // Text tracks have samples without a text where there is nothing.
            if track.header.kind == TrackKind::Events && usize::try_from(sample.len) == Ok(event::EMPTY_SAMPLE.len()) {
                continue;
            }
            // What is before the first frame cannot have a time.
            self.next = track_time_ns(&track.header, sample.time).map(|time_ns| (sample, time_ns));
        }
        self.next.map(|(_, time_ns)| time_ns)
    }

    fn move_to(&mut self, index: &SampleIndex, position: u32) {
        self.cursor = SampleCursor::at(index, position);
        self.next = None;
    }
}

impl<R: Read + Seek> Frames<R> {
    /// Returns the track of the last frame, also when [`next_frame`](Self::next_frame) failed because this frame is damaged.
    pub fn last_track(&self) -> Option<Track> {
        self.last_track
    }

    /// Returns the recording, for its description.
    pub fn recording(&self) -> &Recording<R> {
        &self.recording
    }

    /// Chooses whether [`next_frame`](Self::next_frame) returns the frames of a track. By default, it returns all of them.
    pub fn set_track_enabled(&mut self, track: Track, is_enabled: bool) {
        for (other, position) in TRACKS.iter().zip(&mut self.positions) {
            if *other == track {
                position.is_disabled = !is_enabled;
            }
        }
    }

    /// Moves to the last key frame at `time_ns` or before, or to the first one if they all come later.
    ///
    /// The other tracks move to what is there at the time of this frame: the packet of sound that is played, and the last
    /// event before it. These come first if they start before.
    ///
    /// Returns the time of the key frame. Without any key frame, this returns `None` and moves nothing.
    pub fn seek(&mut self, time_ns: u64) -> Option<u64> {
        let movie = &self.recording.movie;
        let timescale = movie.video.header.timescale;
        let keyframe = movie.video.samples.index.find_keyframe(from_ns(time_ns, timescale))?;
        let sample = SampleCursor::at(&movie.video.samples.index, keyframe).next(&movie.video.samples.index)?;
        let keyframe_ns = to_ns(sample.time, timescale);
        for (track, position) in TRACKS.iter().zip(&mut self.positions) {
            let Some(recorded) = movie.track(*track) else {
                continue;
            };
            let TrackHeader { timescale, start, .. } = recorded.header;
            let number = if *track == Track::Video {
                keyframe
            } else {
                let time = i128::from(from_ns(keyframe_ns, timescale)) - i128::from(start);
                let time = u64::try_from(time.max(0)).unwrap_or(u64::MAX);
                recorded.samples.index.find_end_after(time)
            };
            position.move_to(&recorded.samples.index, number);
        }
        Some(keyframe_ns)
    }

    /// Moves back to the first frame.
    pub fn rewind(&mut self) {
        for position in &mut self.positions {
            position.cursor = SampleCursor::default();
            position.next = None;
        }
    }

    /// Returns the next frame, packet of sound or event, or `None` at the end. It is also the end where the file is cut short.
    ///
    /// They are in the order of their times, and in the form that a [`Muxer`](crate::Muxer) takes: H.264 has start codes,
    /// and parameter sets in front of key frames. The timestamp of the first frame of the video is always zero.
    ///
    /// # Errors
    ///
    /// - When the frame is invalid. The next call returns the frame that follows.
    /// - When the input fails. The next call tries to read the same frame again, so a program that ignores this error may
    ///   never end.
    pub fn next_frame(&mut self) -> Result<Option<Frame<'_>>, ParseError> {
        let movie = &self.recording.movie;
        let positions = TRACKS.iter().zip(&mut self.positions);
        let next = positions.filter_map(|(track, position)| {
            let recorded = movie.track(*track)?;
            Some((position.peek(recorded)?, *track, recorded, position))
        });
        let Some((time_ns, track, recorded, position)) = next.min_by_key(|(time_ns, ..)| *time_ns) else {
            return Ok(None);
        };
        let Some((sample, _)) = position.next else {
            return Ok(None);
        };
        self.last_track = Some(track);
        let invalid = |reason| ParseError::Invalid {
            offset: sample.offset,
            reason,
        };
        let read = self
            .recording
            .source
            .read_to(sample.offset, sample.len.into(), &mut self.sample);
        // The frame is still the next one after an error of the input.
        if !matches!(read, Err(ParseError::Io(_))) {
            position.next = None;
        }
        read?;
        let mut frame = Frame {
            track,
            timestamp_ns: time_ns,
            is_keyframe: true,
            discard_padding_ns: 0,
            data: &self.sample,
        };
        match track {
            Track::Video => {
                let description = usize::try_from(sample.description).unwrap_or(usize::MAX);
                let unpacker = self.unpackers.get(description).and_then(Option::as_ref);
                unpacker
                    .and_then(|unpacker| unpacker.unpack(&self.sample, sample.is_keyframe, &mut self.data))
                    .ok_or_else(|| invalid("a frame is invalid"))?;
                frame.is_keyframe = sample.is_keyframe;
                frame.data = &self.data;
            }
            Track::Audio => {
                let len = opus::packet_len(&self.sample).ok_or_else(|| invalid("a packet of sound is invalid"))?;
                // The last packet is shorter when its end is not played.
                if position.cursor.is_at_end(&recorded.samples.index) {
                    let duration = recorded.samples.index.duration() - sample.time;
                    let padding = u64::from(len).saturating_sub(duration);
                    frame.discard_padding_ns = to_ns(padding, opus::TIMESCALE);
                }
            }
            Track::Events => {
                frame.data = event::from_sample(&self.sample)
                    .filter(|data| event::split(data).is_some())
                    .ok_or_else(|| invalid("an event is invalid"))?;
            }
        }
        Ok(Some(frame))
    }
}

/// Rewrites the file at `input` as a plain MP4 file at `output`, which is created or replaced.
///
/// A file that a [`Muxer`](crate::Muxer) wrote is copied like [`Recording::remux`] does. The copy of another file has all its tracks, with any codec,
/// and what the file tells about them: see [`Movie`](file::Movie). Tracks that cannot be copied, such as encrypted ones, are only left
/// out when `Recording::remux` can copy the others.
///
/// The input is never modified. The output is not touched when the input is invalid or when it is the same file. When
/// the copy fails later, what the output contained is lost, and it is left incomplete.
///
/// # Errors
///
/// - [`RemuxError::Open`] when a file cannot be opened, or when both paths lead to the same file. On Windows, this
///   includes an input that is open for writing elsewhere.
/// - [`RemuxError::Parse`] when the input is not a valid MP4 file, or when it cannot be copied.
/// - [`RemuxError::Mux`] when there is nothing to copy, or when the output fails.
pub fn remux_file(input: impl AsRef<Path>, output: impl AsRef<Path>) -> Result<(), RemuxError> {
    let input = open_input(input.as_ref()).map_err(RemuxError::Open)?;
    #[cfg(unix)]
    let input_metadata = input.metadata().map_err(RemuxError::Open)?;
    let copy = FileCopy::new(input)?;
    #[cfg(unix)]
    check_is_another_file(&input_metadata, output.as_ref()).map_err(RemuxError::Open)?;
    let output = BufWriter::new(File::create(output).map_err(RemuxError::Open)?);
    match copy {
        FileCopy::Recording(recording) => drop(recording.remux(output)?),
        FileCopy::Movie(mut movie) => drop(movie.write(output, Layout::IndexFirst)?),
    }
    Ok(())
}

/// How to copy a file.
enum FileCopy {
    Recording(Box<Recording<File>>),
    Movie(Box<file::Movie<File>>),
}

impl FileCopy {
    /// Reads the file in both ways, and returns the one that keeps the most.
    fn new(input: File) -> Result<Self, RemuxError> {
        let other_input = input.try_clone().map_err(RemuxError::Open)?;
        let recording = Recording::parse(input);
        let movie = file::Reader::new(other_input).map(file::Reader::into_movie);
        let refusal = match movie {
            Ok(mut movie) => match movie.check() {
                Ok(()) if !recording.as_ref().is_ok_and(|recording| recording.has_all(&movie)) => {
                    movie.forget_position();
                    return Ok(Self::Movie(Box::new(movie)));
                }
                result => result.err(),
            },
            Err(_) => None,
        };
        let mut recording = match (recording, refusal) {
            (Ok(recording), _) => recording,
            (Err(_), Some(refusal)) => return Err(refusal.into()),
            (Err(error), None) => return Err(error.into()),
        };
        if recording.movie.video.samples.index.is_empty() {
            return Err(MuxError::NoFrames.into());
        }
        recording.source.forget_position();
        Ok(Self::Recording(Box::new(recording)))
    }
}

impl From<WriteError> for RemuxError {
    fn from(error: WriteError) -> Self {
        let unsupported = |reason| Self::Parse(ParseError::Invalid { offset: 0, reason });
        match error {
            WriteError::Read(error) => Self::Parse(error),
            WriteError::Write(error) => Self::Mux(MuxError::Io(error)),
            WriteError::NoPackets => Self::Mux(MuxError::NoFrames),
            WriteError::TooLarge => Self::Mux(MuxError::TooManyFrames),
            WriteError::External => unsupported("the packets of a track are in another file"),
            WriteError::Encrypted => unsupported("encrypted tracks cannot be copied"),
        }
    }
}

/// Opens a file so that it cannot be opened for writing until it is closed, whatever path is used.
#[cfg(windows)]
fn open_input(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;

    const FILE_SHARE_READ: u32 = 1;

    File::options().read(true).share_mode(FILE_SHARE_READ).open(path)
}

#[cfg(not(windows))]
fn open_input(path: &Path) -> io::Result<File> {
    File::open(path)
}

/// Fails when `path` leads to the file that has the given metadata, since creating it again would erase it.
#[cfg(unix)]
fn check_is_another_file(metadata: &std::fs::Metadata, path: &Path) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;

    match std::fs::metadata(path) {
        Ok(other) if (other.dev(), other.ino()) == (metadata.dev(), metadata.ino()) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the input and the output are the same file",
        )),
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::boxes::boxes;

    /// Returns the positions of the chunks in a file that has two of them, and the length of what comes before them.
    fn place_chunks(first_len: u32, count: u32) -> (Vec<u64>, Vec<u8>) {
        let track = TrackHeader::video(Codec::H264, 1000, vec![0; 86]);
        let mut index = SampleIndex::default();
        index.push_chunk(0, 0);
        for _ in 0..count {
            assert!(index.push_sample(first_len, 40, true));
        }
        index.push_chunk(0, 0);
        assert!(index.push_sample(10, 40, true));
        let mut tracks = [(&track, index)];
        let order = [Place { track: 0, chunk: 0 }, Place { track: 0, chunk: 1 }];
        let start = encode_start(Codec::H264, &mut tracks, &order, &[]).expect("start");
        let [(_, index)] = &tracks;
        (index.chunks().iter().map(|chunk| chunk.offset).collect(), start)
    }

    fn contains(bytes: &[u8], kind: &[u8; 4]) -> bool {
        bytes.windows(4).any(|window| window == kind)
    }

    #[test]
    fn offsets_have_64_bits_only_when_they_need_to() {
        let (_, start) = place_chunks(1000, 1);
        let start_len = start.len() as u64;
        // The largest file whose offsets are on 32 bits.
        let largest = u32::try_from(u64::from(u32::MAX) - start_len).expect("32 bits");
        for (first_len, count, is_large) in [
            (1000, 1, false),
            (largest, 1, false),
            (largest + 1, 1, true),
            (u32::MAX, 1, true),
            (u32::MAX, 10, true),
        ] {
            let (offsets, start) = place_chunks(first_len, count);
            assert_eq!(contains(&start, b"co64"), is_large, "{first_len} x {count}");
            assert_eq!(contains(&start, b"stco"), !is_large);
            let data_len = u64::from(first_len) * u64::from(count);
            assert_eq!(offsets, [start.len() as u64, start.len() as u64 + data_len]);
        }
    }

    #[test]
    fn times_are_converted_back() {
        for timescale in [1, 7, 1000, 30_000, 90_000, 999_999_999, 1_000_000_000, u32::MAX] {
            for time in (0..200).chain([12_345_678, 1 << 32]) {
                let ns = to_ns(time, timescale);
                let last = from_ns(ns, timescale);
                assert!(last >= time && to_ns(last, timescale) == ns, "{time} / {timescale}");
                assert!(to_ns(last + 1, timescale) > ns);
            }
        }
        assert_eq!(from_ns(u64::MAX, 1_000_000_000), u64::MAX);
    }

    #[test]
    fn media_data_has_a_64_bit_size_only_when_it_needs_to() {
        for (first_len, header_len) in [(u32::MAX - 18, 8), (u32::MAX - 17, 16)] {
            let (offsets, start) = place_chunks(first_len, 1);
            let (_, header) = start.split_at(start.len() - header_len);
            assert_eq!(header[4..8], kind::MDAT);
            let size = match header.get(8..) {
                Some(size) if header_len == 16 => u64::from_be_bytes(size.try_into().expect("8 bytes")),
                _ => u32::from_be_bytes(header[..4].try_into().expect("4 bytes")).into(),
            };
            assert_eq!(size, header_len as u64 + u64::from(first_len) + 10);
            assert_eq!(offsets[0], start.len() as u64);
            let kinds: Vec<_> = boxes(&start).map(|(kind, _)| kind).collect();
            assert_eq!(kinds, [kind::FTYP, kind::MOOV]);
        }
    }
}
