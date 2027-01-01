//! Reads the packets of any file.

use std::collections::BTreeSet;
use std::io::{Read, Seek};

use super::order::{next_track, NextPacket, Position};
use super::parse::{FullMovie, FullTrack};
use super::protection::{Keys, TrackKeys};
use super::timeline::Timeline;
use super::{chapters, metadata, BlockCipher, Chapter, Cover, KeyId, MediaKind, Movie, MovieInfo, Track};
use crate::boxes::kind;
use crate::index::{Run, SampleCursor};
use crate::movie::rescale;
use crate::parse::{read_file, ParseError, Source, TrackSamples};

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
    extras: Vec<Vec<u8>>,
    tracks: Vec<Track>,
    /// For each track.
    samples: Vec<TrackSamples>,
    /// For each track.
    positions: Vec<Position>,
    damage: Option<ParseError>,
    data: Vec<u8>,
    keys: Keys,
    /// How the packets of each track are encrypted.
    protections: Vec<TrackKeys>,
}

/// A packet of a track.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Packet<'data> {
    /// Position of its track in [`Reader::tracks`].
    pub track: usize,
    /// When it is decoded, in units of the track. It is never after its presentation, except for some [hidden](Self::is_hidden) ones. It can be negative.
    pub decode_time: i64,
    /// When it is shown or played, in units of the track. It is negative for what is before the start, such as the delay of a sound.
    pub presentation_time: i64,
    /// How long it lasts, in units of the track.
    pub duration: u32,
    /// [`presentation_time`](Self::presentation_time) in nanoseconds.
    pub presentation_ns: i64,
    /// Whether decoding can start here.
    pub is_keyframe: bool,
    /// Whether the edit list leaves it out entirely: it is then only useful to decode other ones, such as the first frames of a video that was cut
    /// between two key frames.
    pub is_hidden: bool,
    /// What is known of the frames that need this one, or that this one needs: the byte that an `sdtp` box has, or zero.
    pub dependencies: u8,
    /// Whether the data is still encrypted, because its [key](Reader::add_key) is missing, or because the file is damaged.
    pub is_encrypted: bool,
    /// Position of its description in [`Track::entries`].
    pub entry: usize,
    /// Position of its data in the file.
    pub offset: u64,
    /// The packet, as in the file.
    pub data: &'data [u8],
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
            extras,
            damage: movie_damage,
            ..
        } = movie;
        read_brands(&mut source, &mut info)?;
        let mut tracks = Vec::with_capacity(read_tracks.len());
        let mut positions = Vec::with_capacity(read_tracks.len());
        let mut all_samples = Vec::with_capacity(read_tracks.len());
        for FullTrack { mut track, samples } in read_tracks {
            let index = &samples.index;
            track.packet_count = index.len();
            track.duration = index.duration();
            track.data_len = index.data_len();
            track.has_only_key_frames = index.keyframes().is_none();
            let timeline = Timeline::new(
                &track.edits,
                info.timescale,
                track.timescale,
                samples.first_time(),
                samples.has_fragments(),
            );
            positions.push(Position::new(index, timeline));
            tracks.push(track);
            all_samples.push(samples);
        }
        let protections = tracks.iter().zip(&all_samples);
        let protections = protections.map(|(track, samples)| TrackKeys::new(&track.entries, &samples.groups));
        Ok(Self {
            protections: protections.collect(),
            keys: Keys::default(),
            source,
            info,
            tags,
            extras,
            tracks,
            samples: all_samples,
            positions,
            damage: movie_damage.or(damage),
            data: Vec::new(),
        })
    }

    /// Returns all the tracks and their packets, to copy them.
    #[must_use]
    pub fn into_movie(self) -> Movie<R> {
        let tracks = self.tracks.into_iter().zip(self.samples).collect();
        Movie::new(self.source, self.info, self.extras, tracks, self.keys)
    }

    /// Returns the keys that the encrypted packets need.
    #[must_use]
    pub fn key_ids(&self) -> Vec<KeyId> {
        let ids: BTreeSet<_> = self.protections.iter().flat_map(TrackKeys::ids).collect();
        ids.into_iter().collect()
    }

    /// Gives a key, to decrypt the next packets that need it.
    ///
    /// Nothing tells whether the key is the right one: with another one, the packets have no meaning.
    pub fn add_key(&mut self, id: KeyId, cipher: impl BlockCipher + Send + Sync + 'static) {
        self.keys.add(id, cipher);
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

    /// Returns the pictures that programs show for the file.
    #[must_use]
    pub fn covers(&self) -> Vec<Cover<'_>> {
        metadata::read_covers(&self.extras)
    }

    /// Reads the chapters, which are in a track or in a list. This does not change the next packet.
    ///
    /// # Errors
    ///
    /// Fails when the input fails.
    pub fn read_chapters(&mut self) -> Result<Vec<Chapter>, ParseError> {
        let tracks = self.tracks.iter().zip(&self.samples).zip(&self.positions);
        let tracks = tracks.map(|((track, samples), position)| (track, &samples.index, position.clone()));
        chapters::read_all(&self.extras, tracks, |position, len, buffer| {
            self.source.read_to(position, len, buffer)
        })
    }

    /// Returns why a part of the file was not read, or `None` if it was read entirely.
    #[must_use]
    pub fn damage(&self) -> Option<&ParseError> {
        self.damage.as_ref()
    }

    /// Returns the size of the input, in bytes.
    #[must_use]
    pub fn input_len(&self) -> u64 {
        self.source.len()
    }

    /// Returns when the last track ends, in nanoseconds.
    ///
    /// This is where the last packet ends, or where the edit list stops before.
    #[must_use]
    pub fn duration_ns(&self) -> u64 {
        let ends = (0..self.tracks.len()).filter_map(|track| self.end_ns(track));
        ends.max().and_then(|end| u64::try_from(end).ok()).unwrap_or(0)
    }

    /// Returns when a track ends, in nanoseconds, or `None` if there is no such track. Its last packet can last longer: the rest is not played.
    #[must_use]
    pub fn end_ns(&self, track: usize) -> Option<i64> {
        let (track, position) = (self.tracks.get(track)?, track);
        let end = i64::try_from(self.samples.get(position)?.index.presentation_end()).unwrap_or(i64::MAX);
        let end = track.to_ns(self.positions.get(position)?.timeline.played_at(end));
        let edits = track
            .edits
            .iter()
            .fold(0u64, |sum, edit| sum.saturating_add(edit.duration));
        // Fragments come after the edit list, whose durations are then zero or too small.
        if edits == 0 || self.info.is_fragmented || self.info.timescale == 0 {
            return Some(end);
        }
        let edits = rescale(edits, self.info.timescale, 1_000_000_000);
        Some(end.min(i64::try_from(edits).unwrap_or(i64::MAX)))
    }

    /// Returns how long each packet of a track lasts, in units of the track, if they all last as long, except the last one. Returns `None` otherwise, or
    /// if there are less than two packets.
    #[must_use]
    pub fn packet_duration(&self, track: usize) -> Option<u32> {
        let index = &self.samples.get(track)?.index;
        let (first, rest) = index.runs().split_first()?;
        let is_last = |run: &Run| run.count == 1;
        let is_same = match rest {
            [] => first.count > 1,
            [last] => is_last(last),
            _ => false,
        };
        Some(first.duration).filter(|duration| is_same && *duration > 0)
    }

    /// Returns when the first packets of a track are played, in units of the track, in the order in which they are decoded. This is the
    /// [time](Packet::presentation_time) that [`next_packet`](Self::next_packet) gives, whatever the next packet is.
    pub fn first_times(&self, track: usize) -> impl Iterator<Item = i64> + '_ {
        let track = self.samples.get(track).zip(self.positions.get(track));
        let times = track.map(|(samples, position)| {
            let mut cursor = SampleCursor::default();
            std::iter::from_fn(move || cursor.next(&samples.index)).map(|sample| position.presentation_time(&sample))
        });
        times.into_iter().flatten()
    }

    /// Chooses whether [`next_packet`](Self::next_packet) returns the packets of a track. By default, it returns all of them.
    pub fn set_track_enabled(&mut self, track: usize, is_enabled: bool) {
        if let Some(position) = self.positions.get_mut(track) {
            position.is_disabled = !is_enabled;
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
        let tracks = self
            .tracks
            .iter()
            .zip(self.samples.iter().map(|samples| &samples.index));
        let Some(track) = next_track(tracks, &mut self.positions) else {
            return Ok(None);
        };
        let position = &mut self.positions[track];
        let Some(NextPacket {
            sample,
            decode_time,
            number,
            ..
        }) = position.next
        else {
            return Ok(None);
        };
        self.source.read_to(sample.offset, sample.len.into(), &mut self.data)?;
        position.next = None;
        let auxiliary = self.samples[track].auxiliary.get(number);
        let place = (number, sample.description);
        let decrypted = self.protections[track].decrypt(&self.keys, place, auxiliary, &mut self.data);
        let presentation_time = position.presentation_time(&sample);
        Ok(Some(Packet {
            track,
            decode_time,
            presentation_time,
            duration: sample.duration,
            presentation_ns: self.tracks[track].to_ns(presentation_time),
            is_keyframe: sample.is_keyframe,
            is_hidden: position.is_hidden(&sample),
            dependencies: sample.dependencies,
            is_encrypted: decrypted.is_err(),
            entry: usize::try_from(sample.description).unwrap_or(usize::MAX),
            offset: sample.offset,
            data: &self.data,
        }))
    }

    /// Moves back to the first packets.
    pub fn rewind(&mut self) {
        for (samples, position) in self.samples.iter().zip(&mut self.positions) {
            position.move_to(&samples.index, 0);
        }
    }

    /// Moves to the last key frame that is shown at `time_ns` or before, or to the first one if they all come later.
    ///
    /// The key frames are those of the first video among the enabled tracks, or else those of the first enabled track. The other tracks move to
    /// what is played at the time of this frame. Returns this time, or `None` if there is no key frame. Nothing moves then.
    pub fn seek(&mut self, time_ns: i64) -> Option<i64> {
        let is_ready = |track: &usize| !self.positions[*track].is_disabled && !self.samples[*track].index.is_empty();
        let is_video = |track: &usize| self.tracks[*track].kind == MediaKind::Video;
        let mut enabled: Vec<usize> = (0..self.tracks.len()).filter(is_ready).collect();
        enabled.sort_by_key(|track| !is_video(track));
        let main = *enabled.first()?;
        let find = |track: usize, time_ns: i64| {
            let time = self.tracks[track].from_ns(time_ns);
            self.positions[track].find_keyframe(&self.samples[track].index, time)
        };
        let (_, time) = find(main, time_ns)?;
        let found_ns = self.tracks[main].to_ns(time);
        let targets: Vec<_> = (0..self.tracks.len())
            .map(|track| find(track, if track == main { time_ns } else { found_ns }))
            .collect();
        for ((samples, position), target) in self.samples.iter().zip(&mut self.positions).zip(targets) {
            if let Some((target, _)) = target {
                position.move_to(&samples.index, target);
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
