//! Cuts, joins and splits files without changing the packets.

use std::io::{Read, Seek, Write};
use std::{error, fmt};

use super::chapters::{self, Chapter};
use super::movie::{
    common_timescale, rescale_edits, shift_edits, Contents, Inputs, Layout, Movie, MovieTrack, WriteError,
};
use super::timeline::NORMAL_SPEED;
use super::{CodecName, Edit, MediaKind, SampleEntry};
use crate::index::{IndexRange, Sample, SampleCursor, MAX_SAMPLES};
use crate::movie::rescale;

const SECOND_NS: u64 = 1_000_000_000;

/// Where a cut starts, when the time is not the one of a key frame of the first video.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum CutStart {
    /// At the key frame before. This is right in all the players.
    #[default]
    KeyFrame,
    /// At the exact time. The copy has the frames from the key frame on, and its edit list tells that they are not shown. Some players,
    /// such as those of Windows, show them anyway, with their sound.
    Exact,
}

/// The part of a file that a copy has, in the times of the original.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Part {
    /// Where the copy starts, in nanoseconds.
    pub start_ns: u64,
    /// Where it ends.
    pub end_ns: u64,
}

/// When to start another file. Without any limit, there is only one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SplitLimits {
    /// Longest duration of a file, in nanoseconds.
    pub max_duration_ns: Option<u64>,
    /// Largest size of a file, in bytes.
    pub max_size: Option<u64>,
}

/// Why a file cannot come after another one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Mismatch {
    /// The video has another codec.
    Video,
    /// The sound has another codec, or other settings.
    Audio,
    /// There would be too many packets.
    TooLong,
}

impl fmt::Display for Mismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Video => "the video has another codec",
            Self::Audio => "the sound has another codec or other settings",
            Self::TooLong => "there would be too many packets",
        })
    }
}

impl error::Error for Mismatch {}

impl<R: Read + Seek> Movie<R> {
    /// Keeps what is between two times, in nanoseconds. Without an end, everything after the start is kept.
    ///
    /// Returns what the movie now has, or `None` if there is nothing between the times. The movie then does not change.
    ///
    /// - The end is exact for all the tracks. The start is too, except for the choice that [`CutStart`] gives.
    /// - Sound has up to 100 ms more before the start, which the edit list leaves out: the decoder needs them.
    /// - A text that is shown when the copy starts or ends is kept, for a shorter time.
    /// - Chapters and the date of the file move with the packets. Tracks that have nothing between the times are removed.
    ///
    /// The copy still has a little of what is outside of the two times. It must thus not be used to hide something.
    pub fn cut(&mut self, start_ns: u64, end_ns: Option<u64>, start: CutStart) -> Option<Part> {
        let (contents, part) = self.contents.cut(start_ns, end_ns, start)?;
        self.contents = contents;
        Some(part)
    }

    /// Adds another file after this one.
    ///
    /// It starts when the longest track of this one ends. When it has nothing for more than a second at its start, as a part of a live stream does, this
    /// time is left out. Tracks of the same kind follow each other, and those with the same language first. Others are added. The video can have another
    /// size, and other settings of the same codec, but the sound must have the same ones.
    ///
    /// Chapters are joined. Tags, covers and the date are those of the first file.
    ///
    /// # Errors
    ///
    /// Fails when the tracks cannot follow each other. Nothing changes then.
    pub fn append(&mut self, mut other: Self) -> Result<(), Mismatch> {
        if self.contents.new_protection.is_some() {
            other.decrypt();
        }
        let mut matches = self.contents.match_tracks(&other.contents)?;
        for (next, found) in other.contents.tracks.iter().zip(&mut matches) {
            if let Some(found) = found {
                let previous = &self.contents.tracks[found.position];
                found.is_split = next.repeats_the_end_of(previous, self.contents.info.timescale)
                    && has_same_start(next, &mut other.inputs, previous, &mut self.inputs);
            }
        }
        let base = self.inputs.append(other.inputs);
        self.contents.keys.append(other.contents.keys.clone());
        self.contents.append(other.contents, &matches, base);
        Ok(())
    }

    /// Copies the movie to several files, which are together the same as the whole one.
    ///
    /// Each file starts at a key frame, and is as long as the limits allow. A file only goes over a limit when there is no
    /// key frame before. `create` returns the output for a file, from its number, which starts at 1. Their index is at the start.
    /// [`append`](Self::append) can put them together again.
    ///
    /// # Errors
    ///
    /// Fails when `create` fails, and in the same cases as [`write`](Self::write).
    pub fn split<W: Write>(
        &mut self,
        limits: SplitLimits,
        mut create: impl FnMut(usize) -> Result<W, WriteError>,
    ) -> Result<Vec<Part>, WriteError> {
        self.contents.prepare(&mut self.inputs)?;
        let end_ns = self.duration_ns();
        let candidates = self.contents.split_times();
        let mut parts = Vec::new();
        let (mut start_ns, mut next) = (0, 0);
        loop {
            // The first candidate is always accepted.
            next += candidates[next..].partition_point(|time_ns| *time_ns <= start_ns);
            let rest = &candidates[next..];
            let accepted = self.contents.count_accepted(start_ns, rest, end_ns, limits)?;
            let part_end = accepted.checked_sub(1).and_then(|last| rest.get(last)).copied();
            let is_last = accepted > rest.len() || part_end.is_none();
            let cut_end = part_end.filter(|_| !is_last);
            if let Some((contents, part)) = self.contents.cut(start_ns, cut_end, CutStart::Exact) {
                let output = create(parts.len() + 1)?;
                contents.write(&mut self.inputs, output, Layout::IndexFirst)?;
                parts.push(part);
            }
            match cut_end {
                Some(end_ns) => start_ns = end_ns,
                None => return Ok(parts),
            }
        }
    }
}

/// The track that another one follows.
#[derive(Debug, Clone, Copy)]
struct Match {
    /// Its position in the movie.
    position: usize,
    /// Whether the next track starts with the last key frame of this one, since both come from the same file.
    is_split: bool,
}

/// Returns whether the first packet of a track is the same as the last key frame of another one.
fn has_same_start<R: Read + Seek>(
    next: &MovieTrack,
    next_inputs: &mut Inputs<R>,
    previous: &MovieTrack,
    inputs: &mut Inputs<R>,
) -> bool {
    let mut data = [Vec::new(), Vec::new()];
    let [first, last] = &mut data;
    let is_read = |sample: Option<Sample>, inputs: &mut Inputs<R>, data: &mut Vec<u8>| {
        sample.is_some_and(|sample| inputs.read_to(sample.offset, sample.len.into(), data).is_ok())
    };
    let first_sample = SampleCursor::default().next(&next.index);
    is_read(first_sample, next_inputs, first) && is_read(previous.last_keyframe(), inputs, last) && data[0] == data[1]
}

/// Returns the first video that has packets.
fn main_video(tracks: &[MovieTrack]) -> Option<&MovieTrack> {
    tracks
        .iter()
        .find(|track| track.track.kind == MediaKind::Video && !track.index.is_empty())
}

/// Returns the edit list of a track, also when it plays everything from the start.
fn all_edits(track: &MovieTrack, timescale: u32) -> Vec<Edit> {
    if track.track.edits.is_empty() && !track.index.is_empty() {
        return vec![Edit::new(track.end(timescale), 0)];
    }
    track.track.edits.clone()
}

/// Returns how much of a track is played by an edit, in units of the track.
fn media_len(edit: &Edit, timescale: u32, track_timescale: u32) -> u64 {
    let len = rescale(edit.duration, timescale, track_timescale).max(1);
    if edit.rate == NORMAL_SPEED {
        return len;
    }
    let len = u128::from(len) * u128::from(edit.rate) / u128::from(NORMAL_SPEED);
    u64::try_from(len).unwrap_or(u64::MAX).max(1)
}

impl Contents {
    /// Changes the units of the movie, if this can make the times of all the tracks exact.
    fn refine_timescale(&mut self, others: &[u32]) {
        let own = self.info.timescale;
        let tracks = self.tracks.iter().map(|track| track.track.timescale);
        let timescale = common_timescale([own].into_iter().chain(tracks).chain(others.iter().copied()));
        self.set_timescale(timescale);
    }

    fn set_timescale(&mut self, timescale: u32) {
        for track in &mut self.tracks {
            rescale_edits(&mut track.track.edits, self.info.timescale, timescale);
        }
        self.info.timescale = timescale;
    }

    /// Returns when the key frame that is needed to show the video at `time` is shown. Both are in units of `timescale`.
    fn keyframe_before(&self, time: u64, timescale: u32) -> Option<u64> {
        let MovieTrack { track, index, .. } = main_video(&self.tracks)?;
        let position = main_video(&self.tracks)?.position(self.info.timescale);
        let time_in_track = i64::try_from(rescale(time, timescale, track.timescale)).ok()?;
        let media_time = position.timeline.time_of(time_in_track);
        let (_, shown) = position.find_keyframe_in_track(index, media_time)?;
        // The frame can be hidden, when the file was already cut.
        let played = position.timeline.start_of(media_time);
        let played = shown.saturating_add(position.timeline.shift_at(media_time)).max(played);
        Some(rescale(u64::try_from(played).unwrap_or(0), track.timescale, timescale).min(time))
    }

    /// Returns what is between two times, and what these times are.
    fn cut(&self, start_ns: u64, end_ns: Option<u64>, start: CutStart) -> Option<(Self, Part)> {
        let mut whole = Self {
            info: self.info.clone(),
            extras: self.extras.clone(),
            tracks: Vec::new(),
            keys: self.keys.clone(),
            new_protection: self.new_protection.clone(),
        };
        // The edit lists need precise times, and most files only have milliseconds.
        let timescales: Vec<_> = self.tracks.iter().map(|track| track.track.timescale).collect();
        whole.refine_timescale(&timescales);
        let timescale = whole.info.timescale;
        let from_ns = |time_ns| rescale(time_ns, 1_000_000_000, timescale);
        let to_ns = |time| rescale(time, timescale, 1_000_000_000);

        let own = self.info.timescale;
        let mut start_time = from_ns(start_ns);
        let duration = rescale(self.duration(), own, timescale);
        let end_time = end_ns.map_or(duration, from_ns).min(duration);
        if start_time >= end_time {
            return None;
        }
        let keyframe_time = self.keyframe_before(start_time, timescale).unwrap_or(start_time);
        if start == CutStart::KeyFrame {
            start_time = keyframe_time;
        }
        // Players that do not know edit lists then have the same delay for the sound and for the video.
        let hidden = start_time - keyframe_time;
        for track in &self.tracks {
            let mut edits = all_edits(track, own);
            rescale_edits(&mut edits, own, timescale);
            whole
                .tracks
                .extend(track.cut(&edits, start_time, end_time, hidden, timescale));
        }
        if whole.tracks.is_empty() {
            return None;
        }
        let part = Part {
            start_ns: to_ns(start_time),
            end_ns: to_ns(end_time),
        };
        if let Some(created) = &mut whole.info.created {
            *created = created.saturating_add(i64::try_from(part.start_ns / SECOND_NS).unwrap_or(0));
        }
        let chapters = chapters::read(&self.extras);
        if !chapters.is_empty() {
            let kept = chapters::cut(&chapters, part.start_ns, part.end_ns);
            chapters::replace(&mut whole.extras, &kept);
        }
        Some((whole, part))
    }

    /// Returns the track of this movie that each track of the other one follows, if there is one.
    fn match_tracks(&self, other: &Self) -> Result<Vec<Option<Match>>, Mismatch> {
        let mut matches = vec![None; other.tracks.len()];
        // Those with the same language are found first.
        for needs_language in [true, false] {
            for (position, next) in other.tracks.iter().enumerate() {
                if matches[position].is_some() {
                    continue;
                }
                let is_taken =
                    |position: usize| matches.iter().flatten().any(|found: &Match| found.position == position);
                let found = self.tracks.iter().enumerate().find(|(position, track)| {
                    !is_taken(*position)
                        && track.track.kind == next.track.kind
                        && (!needs_language || track.track.language == next.track.language)
                        && next.can_follow(track)
                });
                matches[position] = found.map(|(position, _)| Match {
                    position,
                    is_split: false,
                });
            }
        }
        for (next, found) in other.tracks.iter().zip(&matches) {
            let Some(found) = found else {
                let position_is_free = |position| !matches.iter().flatten().any(|found| found.position == position);
                let mut others = self.tracks.iter().enumerate();
                let has_other = others.any(|(position, track)| {
                    track.track.kind == next.track.kind && position_is_free(position) && !track.index.is_empty()
                });
                match next.track.kind {
                    MediaKind::Video if has_other => return Err(Mismatch::Video),
                    MediaKind::Audio if has_other => return Err(Mismatch::Audio),
                    _ => continue,
                }
            };
            let count = u64::from(self.tracks[found.position].index.len()) + u64::from(next.index.len());
            if count > MAX_SAMPLES as u64 {
                return Err(Mismatch::TooLong);
            }
        }
        Ok(matches)
    }

    /// Adds another movie, whose data is at `base`. Its tracks follow those in `matches`, or are new ones.
    fn append(&mut self, mut other: Self, matches: &[Option<Match>], base: u64) {
        let timescales = other.tracks.iter().map(|track| track.track.timescale);
        let timescales: Vec<_> = timescales.chain([other.info.timescale]).collect();
        self.refine_timescale(&timescales);
        let timescale = self.info.timescale;
        other.set_timescale(timescale);
        let start = self.duration();
        let start_ns = self.duration_ns();
        let empty = other.empty_start();

        // Numbers of the tracks in the other file, and in this one.
        let mut ids = Vec::with_capacity(matches.len());
        let mut targets = Vec::with_capacity(matches.len());
        for (next, found) in other.tracks.iter().zip(matches) {
            let target = found.map(|found| found.position).unwrap_or_else(|| {
                let mut track = next.without_packets();
                if self.tracks.iter().any(|other| other.track.id == track.track.id) {
                    track.track.id = self.free_id();
                }
                self.tracks.push(track);
                self.tracks.len() - 1
            });
            ids.push((next.track.id, self.tracks[target].track.id));
            targets.push(target);
        }
        for ((next, target), found) in other.tracks.iter().zip(targets).zip(matches) {
            let track = &mut self.tracks[target];
            let is_split = found.is_some_and(|found| found.is_split);
            track.append(next, (start, empty), timescale, base, is_split);
            for (kind, references) in &next.track.references {
                let references = references.iter();
                let moved = references.filter_map(|id| Some(ids.iter().find(|(old, _)| old == id)?.1));
                add_references(&mut track.track.references, *kind, moved);
            }
        }

        let next_chapters = chapters::read(&other.extras);
        if !next_chapters.is_empty() {
            let mut chapters = chapters::read(&self.extras);
            let empty_ns = rescale(empty, timescale, 1_000_000_000);
            chapters.extend(next_chapters.into_iter().map(|chapter| Chapter {
                start_ns: chapter.start_ns.saturating_sub(empty_ns).saturating_add(start_ns),
                ..chapter
            }));
            chapters::replace(&mut self.extras, &chapters);
        }
        for brand in other.info.compatible_brands {
            if !self.info.compatible_brands.contains(&brand) {
                self.info.compatible_brands.push(brand);
            }
        }
    }

    /// Returns how long nothing is played at the start, in units of the movie, or zero if this is not more than a second.
    fn empty_start(&self) -> u64 {
        let timescale = self.info.timescale;
        let starts = self.tracks.iter().filter_map(|track| {
            let edits = track.edits_from_the_first_packet(timescale);
            let first = edits.iter().position(|edit| edit.media_time.is_some())?;
            Some(
                edits[..first]
                    .iter()
                    .fold(0u64, |sum, edit| sum.saturating_add(edit.duration)),
            )
        });
        starts.min().filter(|start| *start > timescale.into()).unwrap_or(0)
    }

    /// Returns when the movie can be split, in nanoseconds: at each key frame of the video, or anywhere if there is none.
    fn split_times(&self) -> Vec<u64> {
        /// Without a video, unless there would be too many.
        const STEP_NS: u64 = 100_000_000;
        const MAX_COUNT: u64 = 100_000;

        let end_ns = self.duration_ns();
        let Some(video) = main_video(&self.tracks) else {
            let step_ns = STEP_NS.max(end_ns / MAX_COUNT);
            let count = end_ns.saturating_sub(1) / step_ns;
            return (1..=count).map(|number| number * step_ns).collect();
        };
        let position = video.position(self.info.timescale);
        let mut cursor = SampleCursor::default();
        let mut times = Vec::new();
        while let Some(sample) = cursor.next(&video.index) {
            if sample.is_keyframe && !position.is_hidden(&sample) {
                let time_ns = video.track.to_ns(position.presentation_time(&sample));
                times.extend(
                    u64::try_from(time_ns)
                        .ok()
                        .filter(|time_ns| (1..end_ns).contains(time_ns)),
                );
            }
        }
        times.sort_unstable();
        times.dedup();
        times
    }

    /// Returns how many of `candidates` a part that starts at `start_ns` can reach within the limits: at least one, and one more than there are if
    /// it can have all the rest.
    fn count_accepted(
        &self,
        start_ns: u64,
        candidates: &[u64],
        end_ns: u64,
        limits: SplitLimits,
    ) -> Result<usize, WriteError> {
        let mut count = candidates.len() + 1;
        if let Some(max_ns) = limits.max_duration_ns {
            if end_ns - start_ns > max_ns {
                count = candidates
                    .partition_point(|time_ns| time_ns - start_ns <= max_ns)
                    .max(1);
            }
        }
        let Some(max_size) = limits.max_size else {
            return Ok(count);
        };
        let is_accepted = |count: usize| {
            let end_ns = candidates.get(count - 1).copied();
            match self.cut(start_ns, end_ns, CutStart::Exact) {
                Some((contents, _)) => Ok::<_, WriteError>(contents.encoded_len()? <= max_size),
                None => Ok(true),
            }
        };
        // Tries parts that are twice as long each time, so that the time it takes depends on the size of the part and not on the one of the
        // whole file.
        let (mut accepted, mut step) = (1, 1);
        let mut refused = count + 1;
        while accepted < count {
            let next = (accepted + step).min(count);
            if !is_accepted(next)? {
                refused = next;
                break;
            }
            accepted = next;
            step *= 2;
        }
        while refused - accepted > 1 && accepted < count {
            let middle = accepted + (refused - accepted) / 2;
            if is_accepted(middle)? {
                accepted = middle;
            } else {
                refused = middle;
            }
        }
        Ok(accepted)
    }
}

/// Adds references to tracks, unless there are already some of the same kind.
fn add_references(references: &mut Vec<([u8; 4], Vec<u32>)>, kind: [u8; 4], ids: impl Iterator<Item = u32>) {
    if references.iter().any(|(other, _)| *other == kind) {
        return;
    }
    let ids: Vec<u32> = ids.collect();
    if !ids.is_empty() {
        references.push((kind, ids));
    }
}

impl MovieTrack {
    /// Returns what `edits`, the edit list of the track, plays between two times. The times are in units of the movie.
    ///
    /// `hidden` is how much of the video comes before the start.
    fn cut(&self, edits: &[Edit], start: u64, end: u64, hidden: u64, timescale: u32) -> Option<Self> {
        let own = self.track.timescale;
        let mut kept: Vec<Edit> = Vec::new();
        let mut time = 0u64;
        for edit in edits {
            let edit_end = time.saturating_add(edit.duration);
            let (from, to) = (time.max(start), edit_end.min(end));
            if from < to {
                let skipped = Edit {
                    duration: from - time,
                    ..*edit
                };
                let skipped = if from > time {
                    media_len(&skipped, timescale, own)
                } else {
                    0
                };
                kept.push(Edit {
                    duration: to - from,
                    media_time: edit.media_time.map(|time| time.saturating_add(skipped)),
                    ..*edit
                });
            }
            time = edit_end;
        }
        while kept.last().is_some_and(|edit| edit.media_time.is_none()) {
            kept.pop();
        }
        let played = kept
            .iter()
            .filter_map(|edit| Some((edit.media_time?, media_len(edit, timescale, own))));
        let media_start = played.clone().map(|(time, _)| time).min()?;
        let media_end = played.map(|(time, len)| time.saturating_add(len)).max()?;

        let position = self.position(timescale);
        let pre_roll = match self.track.kind {
            MediaKind::Audio => self.pre_roll().max(rescale(hidden, timescale, own)),
            _ => 0,
        };
        let decoder_start = media_start.saturating_sub(pre_roll);
        let (first, _) = position.find_keyframe_in_track(&self.index, i64::try_from(decoder_start).ok()?)?;
        let lowest = i64::from(self.index.lowest_offset());
        let media_end_signed = i64::try_from(media_end).unwrap_or(i64::MAX);
        let mut cursor = SampleCursor::at(&self.index, first);
        let mut first_time = None;
        let mut first_shown = i64::MIN;
        // Pictures that come before the key frame, but after it in the file, need others that the cut does not have.
        let (mut leading, mut leading_duration) = (0, 0);
        let (mut number, mut count) = (0, 0);
        while let Some(sample) = cursor.next(&self.index) {
            let time = i64::try_from(sample.time).unwrap_or(i64::MAX);
            let shown = time.saturating_add(sample.composition_offset.into());
            if first_time.is_none() {
                first_time = Some(time);
                first_shown = shown;
            }
            if time.saturating_add(lowest) >= media_end_signed {
                break;
            }
            number += 1;
            let shown_end = shown.saturating_add(sample.duration.into());
            let is_hidden = shown < first_shown && shown_end <= i64::try_from(media_start).unwrap_or(i64::MAX);
            if number == leading + 2 && is_hidden {
                leading += 1;
                leading_duration += u64::from(sample.duration);
            }
            if shown < media_end_signed {
                count = number;
            }
        }
        let first_time = first_time.filter(|_| count > 0)?;
        // The key frame is decoded just before the picture that now comes after it, if it is still not later than when it is shown.
        let first_wait = first_shown.saturating_sub(first_time).saturating_sub(lowest);
        let delay = i64::try_from(leading_duration).unwrap_or(i64::MAX);
        let delay = if delay <= first_wait { delay } else { 0 };
        // Times of the packets start at zero, and are never shown before they are decoded.
        let mut first_time = first_time.saturating_add(delay).saturating_add(lowest);
        let mut cut = self.without_packets();
        let mut range = IndexRange::new(&self.index);
        range.composition_shift = -lowest - delay;
        for (start, count) in [(first, 1), (first + 1 + leading, count.saturating_sub(1 + leading))] {
            cut.append_details(self, start, count);
            (range.start, range.count) = (start, count);
            cut.index.push_range(&range);
            if start == first {
                cut.index
                    .extend_last_sample(leading_duration.saturating_sub(delay.unsigned_abs()));
                range.composition_shift += delay;
                // Instead of hiding the start of a text, it is shorter. FFmpeg would show it later.
                let hidden = i64::try_from(media_start)
                    .unwrap_or(i64::MAX)
                    .saturating_sub(first_time);
                let shorter = cut.index.duration().checked_add_signed(-hidden);
                if let (MediaKind::Text, true, Some(end @ 1..)) = (self.track.kind, hidden > 0, shorter) {
                    if cut.index.offsets().is_empty() {
                        cut.index.set_end(end);
                        first_time += hidden;
                    }
                }
            }
        }

        let to_movie = |time| rescale(time, own, timescale);
        let mut edits = match u64::try_from(first_time) {
            Ok(first_time) => shift_edits(&kept, first_time, to_movie),
            Err(_) => {
                let shift = first_time.unsigned_abs();
                let moved = kept.iter().map(|edit| Edit {
                    media_time: edit.media_time.map(|time| time.saturating_add(shift)),
                    ..*edit
                });
                moved.collect()
            }
        };
        // The last picture or text can last longer than the cut. Sound cannot be shorter than what the decoder gives.
        if self.track.kind != MediaKind::Audio && cut.index.offsets().is_empty() {
            let end = media_end_signed.saturating_sub(first_time);
            let end = u64::try_from(end).unwrap_or(0);
            if end < cut.index.duration() {
                cut.index.set_end(end);
            }
        }
        cut.simplify_edits(&mut edits, timescale);
        cut.track.edits = edits;
        cut.update();
        Some(cut)
    }

    /// Returns how much sound the decoder needs before it gives the right one, in units of the track.
    ///
    /// This is not more than necessary, since some players play it.
    fn pre_roll(&self) -> u64 {
        let needed = |entry: &SampleEntry| {
            let packet_len = u64::from(self.index.durations().next().unwrap_or(0));
            let timescale = u64::from(self.track.timescale);
            match entry.codec() {
                _ if entry.pcm_format().is_some() => 0,
                CodecName::Flac | CodecName::Alac => 0,
                CodecName::Aac | CodecName::Ac3 | CodecName::Eac3 => packet_len,
                CodecName::Opus => timescale * 80 / 1000,
                _ => timescale / 10,
            }
        };
        let needed = self.track.entries.iter().map(needed).max();
        needed.filter(|_| self.grouping.is_none()).unwrap_or(0)
    }

    /// Returns the same track without its packets and its edit list.
    fn without_packets(&self) -> Self {
        let mut track = self.track.clone();
        track.edits = Vec::new();
        Self {
            track,
            index: Default::default(),
            groups: Default::default(),
            grouping: self.grouping,
            auxiliary: Default::default(),
            new_auxiliary: self.new_auxiliary.as_ref().map(|_| Default::default()),
        }
    }

    /// Adds the groups and the encryption data of some packets of another track, before the packets themselves.
    fn append_details(&mut self, next: &Self, start: u32, count: u32) {
        let own = self.index.len();
        self.groups.append(&next.groups.cut(start, count), own);
        self.auxiliary.append(&next.auxiliary, start, count, own);
        match (&mut self.new_auxiliary, &next.new_auxiliary) {
            (Some(new), Some(other)) => new.append(other, start, count, own),
            // It is made again when the movie is written.
            (new, _) => *new = None,
        }
    }

    /// Removes an edit list that plays everything from the start.
    fn simplify_edits(&self, edits: &mut Vec<Edit>, timescale: u32) {
        if let [Edit {
            duration,
            media_time: Some(0),
            rate: NORMAL_SPEED,
        }] = edits[..]
        {
            if duration == rescale(self.index.presentation_end(), self.track.timescale, timescale) {
                edits.clear();
            }
        }
    }

    /// Counts the packets again.
    fn update(&mut self) {
        self.track.packet_count = self.index.len();
        self.track.duration = self.index.duration();
        self.track.data_len = self.index.data_len();
        self.track.has_only_key_frames = self.index.keyframes().is_none();
    }

    fn last_keyframe(&self) -> Option<Sample> {
        let position = self.index.find_keyframe(u64::MAX)?;
        SampleCursor::at(&self.index, position).next(&self.index)
    }

    /// Returns whether this track can start with the last key frame of `previous`, which it does not show.
    ///
    /// This is how a video is split when pictures that are shown before a key frame need it: both parts have this frame. Decoders do not
    /// expect it twice when the parts are joined.
    fn repeats_the_end_of(&self, previous: &Self, timescale: u32) -> bool {
        let first = SampleCursor::default().next(&self.index);
        let (Some(first), Some(last)) = (first, previous.last_keyframe()) else {
            return false;
        };
        let has_same_entry = || {
            let first = self
                .track
                .entries
                .get(usize::try_from(first.description).unwrap_or(usize::MAX));
            let last = previous
                .track
                .entries
                .get(usize::try_from(last.description).unwrap_or(usize::MAX));
            first == last
        };
        // What it is after the last packet is the same, both when it is decoded and when it is shown.
        let has_same_time = || {
            let last_duration = i64::try_from(previous.index.duration() - last.time).unwrap_or(i64::MAX);
            let delay = last_duration.saturating_sub(first.duration.into());
            delay == i64::from(last.composition_offset) - i64::from(first.composition_offset)
        };
        self.track.kind == MediaKind::Video
            && self.track.timescale == previous.track.timescale
            && first.len == last.len
            && has_same_time()
            && previous.position(timescale).is_hidden(&last)
            && has_same_entry()
    }

    /// Returns whether a decoder of `previous` can also decode this track.
    fn can_follow(&self, previous: &Self) -> bool {
        let (track, other) = (&self.track, &previous.track);
        if track.is_external || other.is_external || track.handler != other.handler {
            return false;
        }
        let entries = || {
            track
                .entries
                .iter()
                .flat_map(|entry| other.entries.iter().map(move |other| (entry, other)))
        };
        match track.kind {
            MediaKind::Video => entries()
                .all(|(entry, other)| entry.codec() == other.codec() && entry.is_encrypted() == other.is_encrypted()),
            MediaKind::Audio => {
                let is_same_grouping = self.grouping == previous.grouping
                    && (self.grouping.is_none() || track.timescale == other.timescale);
                is_same_grouping
                    && entries().all(|(entry, other)| {
                        // What differs in the header of Opus is the delay, which the edit list already tells.
                        let has_same_config =
                            entry.codec() == CodecName::Opus || entry.decoder_config() == other.decoder_config();
                        let is_same = entry.codec() == other.codec() && entry.audio() == other.audio();
                        is_same && has_same_config && entry.is_encrypted() == other.is_encrypted()
                    })
            }
            _ => track.entries == other.entries && track.timescale == other.timescale,
        }
    }

    /// Returns the edit list of a track, where the time before the first packet is one with nothing.
    fn edits_from_the_first_packet(&self, timescale: u32) -> Vec<Edit> {
        let own = self.track.timescale;
        let mut edits = all_edits(self, timescale);
        let first_time = u64::try_from(self.index.presentation_start()).unwrap_or(0);
        let Some(position) = edits.iter().position(|edit| edit.media_time.is_some()) else {
            return edits;
        };
        let edit = &mut edits[position];
        let late = first_time.saturating_sub(edit.media_time.unwrap_or(0));
        let late = rescale(late, own, timescale).min(edit.duration);
        if late > 0 {
            edit.duration -= late;
            edit.media_time = Some(first_time).filter(|_| edit.duration > 0);
            edits.insert(position, Edit::nothing(late));
        }
        edits
    }

    /// Adds the packets of a track of another file, which starts at `start` in units of the movie, without the `empty` time at its start.
    ///
    /// The first packet of `next` is left out if `is_split` is true: this track already has it.
    fn append(&mut self, next: &Self, (start, empty): (u64, u64), timescale: u32, base: u64, is_split: bool) {
        let own = self.track.timescale;
        let mut edits = all_edits(self, timescale);
        // FFmpeg shows what follows at a wrong time when some offsets are negative.
        let own_shift = self.index.lowest_offset().unsigned_abs();
        self.index.delay(own_shift);
        for time in edits.iter_mut().filter_map(|edit| edit.media_time.as_mut()) {
            *time = time.saturating_add(own_shift.into());
        }
        let end = edits.iter().fold(0u64, |sum, edit| sum.saturating_add(edit.duration));
        let mut next_edits = next.edits_from_the_first_packet(timescale);
        let late = next_edits.iter().take_while(|edit| edit.media_time.is_none()).count();
        let late: u64 = next_edits.drain(..late).map(|edit| edit.duration).sum();
        let late = late.saturating_sub(empty);
        let mut gap = start.saturating_sub(end).saturating_add(late);
        // Rather than nothing, the last picture is shown up to the next file.
        if let (MediaKind::Video, true, Some(last)) = (self.track.kind, gap > 0, edits.last_mut()) {
            let played = last
                .media_time
                .map(|time| time.saturating_add(media_len(last, timescale, own)));
            let precision = rescale(1, timescale, own).saturating_add(1);
            if played.is_some_and(|played| played.saturating_add(precision) >= self.index.presentation_end()) {
                let duration = self.index.duration();
                self.index.extend_last_sample(rescale(gap, timescale, own));
                let extended = rescale(self.index.duration() - duration, own, timescale).min(gap);
                last.duration = last.duration.saturating_add(extended);
                gap -= extended;
            }
        }
        if gap > 0 {
            edits.push(Edit::nothing(gap));
        }

        let mut media_start = self.index.duration();
        let skipped = u32::from(is_split);
        if let (true, Some(first)) = (is_split, SampleCursor::default().next(&next.index)) {
            media_start -= u64::from(first.duration).min(media_start);
        }
        // Frames that are shown in another order wait for some time, which can differ from one file to the other. What this file shows must not
        // start before the end of the previous one.
        let offset_shift = if is_split || self.index.is_empty() {
            own_shift.into()
        } else {
            let to_own = |time: i64| {
                let own = rescale(time.unsigned_abs(), next.track.timescale, own);
                i64::try_from(own).unwrap_or(i64::MAX).saturating_mul(time.signum())
            };
            let to_signed = |time| i64::try_from(time).unwrap_or(i64::MAX);
            let wait = to_signed(self.index.presentation_end()).saturating_sub(to_signed(media_start));
            let shift = wait.saturating_sub(to_own(next.index.presentation_start()));
            let offsets = next.index.offsets().iter().map(|run| run.offset);
            let lowest = to_own(offsets.min().unwrap_or(0).into());
            shift.max(-lowest)
        };
        for mut edit in next_edits {
            let to_own = |time| rescale(time, next.track.timescale, own);
            edit.media_time = edit.media_time.map(|time| {
                let time = media_start.saturating_add(to_own(time));
                time.saturating_add_signed(offset_shift)
            });
            match (edits.last_mut(), edit.media_time) {
                (Some(last), Some(time)) if can_merge(last, &edit, time, timescale, own) => {
                    last.duration = last.duration.saturating_add(edit.duration);
                }
                (Some(last), None) if last.media_time.is_none() => {
                    last.duration = last.duration.saturating_add(edit.duration);
                }
                _ => edits.push(edit),
            }
        }

        let mut entries = Vec::with_capacity(next.track.entries.len());
        for entry in &next.track.entries {
            let position = self.track.entries.iter().position(|other| other == entry);
            let position = position.unwrap_or_else(|| {
                self.track.entries.push(entry.clone());
                self.track.entries.len() - 1
            });
            entries.push(u32::try_from(position).unwrap_or(u32::MAX));
        }
        let mut range = IndexRange::new(&next.index);
        (range.start, range.count) = (skipped, next.index.len() - skipped);
        self.append_details(next, range.start, range.count);
        range.base = base;
        range.composition_shift = offset_shift;
        range.descriptions = &entries;
        range.timescales = Some((next.track.timescale, own)).filter(|(from, to)| from != to);
        self.index.push_range(&range);
        self.simplify_edits(&mut edits, timescale);
        self.track.edits = edits;
        self.update();
    }
}

/// Returns whether an edit plays what comes just after another one.
fn can_merge(last: &Edit, next: &Edit, media_time: u64, timescale: u32, track_timescale: u32) -> bool {
    let precision = rescale(1, timescale, track_timescale);
    let end = |time: u64| time.saturating_add(media_len(last, timescale, track_timescale));
    let follows = last
        .media_time
        .is_some_and(|time| end(time).abs_diff(media_time) <= precision);
    follows && last.rate == NORMAL_SPEED && next.rate == NORMAL_SPEED
}
