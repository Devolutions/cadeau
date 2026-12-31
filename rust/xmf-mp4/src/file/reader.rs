//! Reads the packets of any file.

use std::io::{Read, Seek};

use super::movie::{FullMovie, FullTrack};
use super::{MovieInfo, Track};
use crate::boxes::kind;
use crate::index::{Sample, SampleCursor, SampleIndex};
use crate::movie::rescale;
use crate::parse::{read_file, ParseError, Source, TrackSamples};

/// How far apart the packets of the tracks can be while they are read in the order of the file.
const MAX_DISTANCE_NS: i64 = 1_000_000_000;

/// Reads the tracks and the packets of an MP4 or QuickTime file, which can be cut short.
///
/// The packets are as in the file: H.264 has the length of each unit, for example, and what the decoder must know is in the
/// [`SampleEntry`](super::SampleEntry).
///
/// # Examples
///
/// ```
/// use std::io::Cursor;
///
/// use xmf_mp4::file::Reader;
/// # use xmf_mp4::{Codec, Frame, MovieHeader, Muxer, VideoTrack};
/// #
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// # let keyframe = b"\0\0\0\x01\x67\x42\xC0\x0A\xDA\x71\0\0\0\x01\x68\xCE\x3C\x80\0\0\0\x01\x65\x88\x84";
/// # let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), MovieHeader::new(VideoTrack::new(Codec::H264)))?;
/// # muxer.write_frame(Frame::video(0, true, keyframe))?;
/// # let file = muxer.finalize_at(100_000_000)?;
///
/// let mut reader = Reader::new(file)?;
/// for track in reader.tracks() {
///     println!("{}: {} packets", track.id, track.packet_count());
/// }
/// while let Some(packet) = reader.next_packet()? {
///     println!("track {} at {} ns: {} bytes", packet.track, packet.presentation_ns, packet.data.len());
/// }
/// # Ok(())
/// # }
/// ```
#[derive(Debug)]
pub struct Reader<R> {
    source: Source<R>,
    info: MovieInfo,
    tags: Vec<(String, String)>,
    tracks: Vec<Track>,
    /// For each track.
    states: Vec<TrackState>,
    damage: Option<ParseError>,
    data: Vec<u8>,
}

/// The packets of a track, and which one is next.
#[derive(Debug)]
struct TrackState {
    index: SampleIndex,
    /// What to add to the time of a sample to get when it is decoded, and when it is shown.
    decode_shift: i64,
    presentation_shift: i64,
    cursor: SampleCursor,
    /// The next sample, which is no longer in the cursor, and when it is decoded in nanoseconds.
    next: Option<(Sample, i64)>,
    is_disabled: bool,
}

/// A packet of a track.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Packet<'data> {
    /// Position of its track in [`Reader::tracks`].
    pub track: usize,
    /// When it is decoded, in units of the track. It is never after its presentation. It can be negative.
    pub decode_time: i64,
    /// When it is shown or played, in units of the track. It is negative for what is before the start, such as the delay of a sound.
    pub presentation_time: i64,
    /// How long it lasts, in units of the track.
    pub duration: u32,
    /// [`presentation_time`](Self::presentation_time) in nanoseconds.
    pub presentation_ns: i64,
    /// Whether decoding can start here.
    pub is_keyframe: bool,
    /// What is known of the frames that need this one, or that this one needs: the byte that an `sdtp` box has, or zero.
    pub dependencies: u8,
    /// Position of its description in [`Track::entries`].
    pub entry: usize,
    /// Position of its data in the file.
    pub offset: u64,
    /// The packet, as in the file.
    pub data: &'data [u8],
}

impl TrackState {
    fn new(samples: TrackSamples, shift: i64) -> Self {
        let first = i64::try_from(samples.first_time()).unwrap_or(i64::MAX);
        let presentation_shift = shift.saturating_add(first);
        let index = samples.index;
        // Offsets can be negative. Everything is then decoded a little earlier.
        let lowest = index.offsets().iter().map(|run| run.offset).min().unwrap_or(0);
        Self {
            index,
            decode_shift: presentation_shift.saturating_add(lowest.min(0).into()),
            presentation_shift,
            cursor: SampleCursor::default(),
            next: None,
            is_disabled: false,
        }
    }

    /// Returns the next sample, and when it is decoded in nanoseconds.
    fn peek(&mut self, track: &Track) -> Option<(Sample, i64)> {
        if self.is_disabled {
            return None;
        }
        if self.next.is_none() {
            let sample = self.cursor.next(&self.index)?;
            self.next = Some((sample, track.to_ns(self.decode_time(&sample))));
        }
        self.next
    }

    fn decode_time(&self, sample: &Sample) -> i64 {
        let time = i64::try_from(sample.time).unwrap_or(i64::MAX);
        time.saturating_add(self.decode_shift)
    }

    fn presentation_time(&self, sample: &Sample) -> i64 {
        let time = i64::try_from(sample.time).unwrap_or(i64::MAX);
        time.saturating_add(self.presentation_shift)
            .saturating_add(sample.composition_offset.into())
    }

    fn sample(&self, position: u32) -> Option<Sample> {
        SampleCursor::at(&self.index, position).next(&self.index)
    }

    /// Returns the last key frame that is shown at `time` or before, or the first one, and when it is shown.
    fn find_keyframe(&self, time: i64) -> Option<(u32, i64)> {
        /// The order of decoding is only different for a few packets.
        const MAX_STEPS: usize = 16;

        let target = u64::try_from(time.saturating_sub(self.decode_shift)).unwrap_or(0);
        let mut position = self.index.find_keyframe(target)?;
        let mut shown = self.presentation_time(&self.sample(position)?);
        for _ in 0..MAX_STEPS {
            if shown <= time {
                break;
            }
            let Some(previous) = self.index.find_other_keyframe(position, true) else {
                break;
            };
            position = previous;
            shown = self.presentation_time(&self.sample(position)?);
        }
        Some((position, shown))
    }

    fn move_to(&mut self, position: u32) {
        self.cursor = SampleCursor::at(&self.index, position);
        self.next = None;
    }
}

impl<R: Read + Seek> Reader<R> {
    /// Reads the description of a file, and where its packets are.
    ///
    /// The file may stop anywhere after its description: the packets that are entirely in it can be read. So the index is best
    /// read again when the file grows.
    ///
    /// # Errors
    ///
    /// Fails when the input fails, or when the file has no description that can be read.
    pub fn new(reader: R) -> Result<Self, ParseError> {
        let mut source = Source::new(reader)?;
        let (movie, damage) = read_file::<FullMovie, _>(&mut source)?;
        let FullMovie {
            mut info,
            tracks: read_tracks,
            tags,
            damage: movie_damage,
            ..
        } = movie;
        read_brands(&mut source, &mut info)?;
        let mut tracks = Vec::with_capacity(read_tracks.len());
        let mut states = Vec::with_capacity(read_tracks.len());
        for FullTrack {
            mut track,
            samples,
            shift,
        } in read_tracks
        {
            let state = TrackState::new(samples, shift);
            track.packet_count = state.index.len();
            track.duration = state.index.duration();
            track.data_len = state.index.data_len();
            track.has_only_key_frames = state.index.keyframes().is_none();
            tracks.push(track);
            states.push(state);
        }
        Ok(Self {
            source,
            info,
            tags,
            tracks,
            states,
            damage: movie_damage.or(damage),
            data: Vec::new(),
        })
    }

    /// Returns what the file tells about itself.
    #[must_use]
    pub fn info(&self) -> &MovieInfo {
        &self.info
    }

    /// Returns the tracks, in the order of the file.
    #[must_use]
    pub fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    /// Returns the names and the values that tell what the file is.
    #[must_use]
    pub fn tags(&self) -> &[(String, String)] {
        &self.tags
    }

    /// Returns why a part of the file was not read, or `None` if it was read entirely.
    #[must_use]
    pub fn damage(&self) -> Option<&ParseError> {
        self.damage.as_ref()
    }

    /// Returns when the last track ends, in nanoseconds.
    ///
    /// This is where the last packet ends, or where the edit list stops before.
    #[must_use]
    pub fn duration_ns(&self) -> u64 {
        let end = |(track, state): (&Track, &TrackState)| {
            let duration = i64::try_from(state.index.duration()).unwrap_or(i64::MAX);
            let end = track.to_ns(duration.saturating_add(state.presentation_shift));
            let edits = track
                .edits
                .iter()
                .fold(0u64, |sum, edit| sum.saturating_add(edit.duration));
            // Fragments come after the edit list, whose durations are then zero or too small.
            if edits == 0 || self.info.is_fragmented || self.info.timescale == 0 {
                return end;
            }
            let edits = rescale(edits, self.info.timescale, 1_000_000_000);
            end.min(i64::try_from(edits).unwrap_or(i64::MAX))
        };
        let ends = self.tracks.iter().zip(&self.states).map(end);
        ends.max().and_then(|end| u64::try_from(end).ok()).unwrap_or(0)
    }

    /// Chooses whether [`next_packet`](Self::next_packet) returns the packets of a track. By default, it returns all of them.
    pub fn set_track_enabled(&mut self, track: usize, is_enabled: bool) {
        if let Some(state) = self.states.get_mut(track) {
            state.is_disabled = !is_enabled;
        }
    }

    /// Returns the next packet, or `None` at the end. It is also the end where the file is cut short.
    ///
    /// Those of a track are in the order in which they are decoded. Those of several tracks are in the order of the file when they are
    /// less than one second apart, and otherwise in the order of their times.
    ///
    /// # Errors
    ///
    /// Fails when the input fails. The next call tries to read the same packet again, so a program that ignores this error may
    /// never end.
    pub fn next_packet(&mut self) -> Result<Option<Packet<'_>>, ParseError> {
        let Some(position) = self.next_track() else {
            return Ok(None);
        };
        let state = &mut self.states[position];
        let Some((sample, _)) = state.next else {
            return Ok(None);
        };
        self.source.read_to(sample.offset, sample.len.into(), &mut self.data)?;
        state.next = None;
        let presentation_time = state.presentation_time(&sample);
        Ok(Some(Packet {
            track: position,
            decode_time: state.decode_time(&sample),
            presentation_time,
            duration: sample.duration,
            presentation_ns: self.tracks[position].to_ns(presentation_time),
            is_keyframe: sample.is_keyframe,
            dependencies: sample.dependencies,
            entry: usize::try_from(sample.description).unwrap_or(usize::MAX),
            offset: sample.offset,
            data: &self.data,
        }))
    }

    /// Returns the track of the next packet.
    fn next_track(&mut self) -> Option<usize> {
        let mut earliest_ns = i64::MAX;
        for (track, state) in self.tracks.iter().zip(&mut self.states) {
            if let Some((_, time_ns)) = state.peek(track) {
                earliest_ns = earliest_ns.min(time_ns);
            }
        }
        let limit_ns = earliest_ns.saturating_add(MAX_DISTANCE_NS);
        let waiting = self.states.iter().enumerate().filter_map(|(position, state)| {
            let (sample, time_ns) = state.next.filter(|_| !state.is_disabled)?;
            (time_ns <= limit_ns).then_some((sample.offset, position))
        });
        waiting.min().map(|(_, position)| position)
    }

    /// Moves back to the first packets.
    pub fn rewind(&mut self) {
        for state in &mut self.states {
            state.move_to(0);
        }
    }

    /// Moves to the last key frame that is shown at `time_ns` or before, or to the first one if they all come later.
    ///
    /// The key frames are those of the first video among the enabled tracks, or else those of the first enabled track. The other tracks move to
    /// what is played at the time of this frame. Returns this time, or `None` if there is no key frame. Nothing moves then.
    pub fn seek(&mut self, time_ns: i64) -> Option<i64> {
        let mut candidates = self.tracks.iter().zip(&self.states).enumerate();
        let mut enabled: Vec<_> = candidates
            .by_ref()
            .filter(|(_, (_, state))| !state.is_disabled && !state.index.is_empty())
            .collect();
        enabled.sort_by_key(|(_, (track, _))| track.kind != super::MediaKind::Video);
        let (main, (track, state)) = enabled.first()?;
        let main = *main;
        let (position, time) = state.find_keyframe(track.from_ns(time_ns))?;
        let found_ns = track.to_ns(time);
        for (other, (track, state)) in self.tracks.iter().zip(&mut self.states).enumerate() {
            let position = if other == main {
                Some(position)
            } else {
                state
                    .find_keyframe(track.from_ns(found_ns))
                    .map(|(position, _)| position)
            };
            if let Some(position) = position {
                state.move_to(position);
            }
        }
        Some(found_ns)
    }
}

/// Reads the `ftyp` at the start of a file.
fn read_brands<R: Read + Seek>(source: &mut Source<R>, info: &mut MovieInfo) -> Result<(), ParseError> {
    const MAX_BRANDS: u64 = 256;

    let element = match source.element(0, source.len()) {
        Err(error @ ParseError::Io(_)) => return Err(error),
        element => element.ok().flatten(),
    };
    let Some(element) = element.filter(|element| element.kind == kind::FTYP && element.len() >= 8) else {
        return Ok(());
    };
    if element.end > source.len() {
        return Ok(());
    }
    info.major_brand = Some(source.read_array(element.start)?);
    for number in 0..(element.len() / 4 - 2).min(MAX_BRANDS) {
        let brand = source.read_array(element.start + 8 + 4 * number)?;
        info.compatible_brands.push(brand);
    }
    Ok(())
}
