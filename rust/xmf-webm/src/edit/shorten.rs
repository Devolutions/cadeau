//! Copies a recording with shorter still parts.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Seek, Write};

use super::sorter::{Output, OwnedFrame, WINDOW_NS};
use super::{
    check_is_clear, check_tracks, copy_encrypted, enable_tracks, ignore_damage, keep_index_style, prepare_header, Part,
};
use crate::encoding::TrackEncoding;
use crate::header::{CodecId, SegmentHeader, Track, TrackNumber};
use crate::mux::Frame;
use crate::opus;
use crate::order::{can_reorder, PictureTimes};
use crate::parse::{FrameRange, ParseError};
use crate::reader::{BlockInfo, Packet, Reader};
use crate::remux::RemuxError;

/// Shortest pause of a copy. Something that changes could hardly be seen otherwise.
const MIN_PAUSE_NS: u64 = 100_000_000;

/// How much of a pause is kept just before what ends it, so that a sound does not start abruptly.
const LEAD_NS: u64 = 100_000_000;

/// Shortest time between two repeated pictures of a pause. All of them must still be decoded.
const MIN_SPACING_NS: u64 = 5_000_000;

/// Longest packet of Opus.
const MAX_PACKET_NS: u64 = 120_000_000;

/// Tells whether a packet changes the picture, or can be heard.
type Judge<'a> = &'a mut dyn FnMut(&Track, Packet<'_>) -> bool;

/// Copies a recording to `output`, which is returned, with still parts that last `max_pause_ns` at most. Also returns the parts
/// that were removed, with their times in the recording.
///
/// A part is still when no picture changes, no sound can be heard, and no text starts or ends, which includes the events of a
/// recording. `is_active` tells whether a packet changes something. It is called:
///
/// - for each packet of sound, in the order of the file. It tells whether the packet can be heard;
/// - then for the pictures of the parts without sound, in the order of the file. It tells whether the picture is another one than
///   the last picture for which it returned `true`. Pictures are only left out just before a keyframe, so that all of them can be
///   decoded. When pictures come after a later one, which only files that are not WebM have, a change in one of them counts for
///   all of them.
///
/// When in doubt, it must return `true`.
///
/// - What changes is never left out. Repeated pictures before the last keyframe of a still part are left out. The next ones need
///   those that come after it, which are thus closer to each other.
/// - A pause can be longer than `max_pause_ns` when there are many of them, as they are at least 5 ms apart. Pauses of less than
///   100 ms become 100 ms.
/// - The sound is cut between two packets, and the same time is removed from all the tracks, so that they stay together.
/// - Texts and chapters move. Tags are kept, except those that count what is in the file.
///
/// This changes the position of the reader, and which of its tracks are enabled: all of them are copied.
///
/// # Errors
///
/// Fails with [`RemuxError::NothingToCopy`] when there is no frame, with [`ParseError::Encoded`](crate::ParseError::Encoded) when
/// a track is compressed or encrypted, even if the reader has the key, and when the input or the output fails.
pub fn shorten<R: Read + Seek, W: Write + Seek>(
    reader: &mut Reader<R>,
    output: W,
    max_pause_ns: u64,
    mut is_active: impl FnMut(&Track, Packet<'_>) -> bool,
) -> Result<(W, Vec<Part>), RemuxError> {
    Plan::new(reader, max_pause_ns, &mut is_active)?.write(reader, output)
}

/// Picture of a recording.
#[derive(Debug)]
struct Picture {
    track: TrackNumber,
    time_ns: u64,
    is_keyframe: bool,
    /// Whether it must be decoded to know if it changes something.
    is_needed: bool,
    /// Whether it can come after a later one.
    is_reordered: bool,
    is_changed: bool,
    /// What it becomes in the copy.
    place: Place,
}

#[derive(Debug, Clone, Copy)]
enum Place {
    /// It moves with the rest.
    Same,
    /// It has another time in the copy.
    At(u64),
    Removed,
}

/// Time without anything that can be heard, or that changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Pause {
    start_ns: u64,
    end_ns: u64,
}

impl Pause {
    fn duration_ns(self) -> u64 {
        self.end_ns.saturating_sub(self.start_ns)
    }
}

/// What is known without decoding the pictures.
#[derive(Debug, Default)]
struct Survey {
    /// All the pictures, in the order of the file.
    pictures: Vec<Picture>,
    /// When something can be heard, starts or ends.
    activity: Vec<Pause>,
    /// Times of the packets of the first audio track.
    sounds: Vec<u64>,
    end_ns: u64,
    is_empty: bool,
}

/// What to copy.
#[derive(Debug)]
pub(super) struct Plan {
    pictures: Vec<Picture>,
    /// Parts to remove, in order. Each has the total duration of those before it.
    removed: Vec<(Part, u64)>,
    /// Longest pause that stays next to a part that is removed.
    longest_ns: u64,
    end_ns: u64,
}

impl Plan {
    pub(super) fn new<R: Read + Seek>(
        reader: &mut Reader<R>,
        max_pause_ns: u64,
        is_active: Judge<'_>,
    ) -> Result<Self, RemuxError> {
        check_is_clear(reader)?;
        // Those of the subtitles are not looked at.
        let header = reader.header();
        let is_compressed = |track: &Track| track.has_encodings() && !track.is_extra();
        let compressed = header.tracks.iter().position(is_compressed);
        if let Some(track) = compressed.and_then(|index| header.track_number(index)) {
            let encoding = TrackEncoding::Compressed;
            return Err(ParseError::Encoded { track, encoding }.into());
        }
        copy_encrypted(reader, |reader| Self::read(reader, max_pause_ns, is_active))
    }

    fn read<R: Read + Seek>(
        reader: &mut Reader<R>,
        max_pause_ns: u64,
        is_active: Judge<'_>,
    ) -> Result<Self, RemuxError> {
        check_tracks(reader)?;
        enable_tracks(reader, |_, _| true);
        let max_pause_ns = max_pause_ns.max(MIN_PAUSE_NS);
        let mut survey = Survey::new(reader, is_active)?;
        if survey.is_empty {
            return Err(RemuxError::NothingToCopy);
        }
        let pauses = pauses(&mut survey.activity, survey.end_ns, max_pause_ns);
        choose_pictures(&mut survey.pictures, &pauses);
        find_changes(reader, &mut survey.pictures, is_active)?;

        let mut plan = Self {
            pictures: survey.pictures,
            removed: Vec::new(),
            longest_ns: 0,
            end_ns: survey.end_ns,
        };
        survey.sounds.sort_unstable();
        // Files are not always sorted.
        let mut order: Vec<usize> = (0..plan.pictures.len()).collect();
        order.sort_by_key(|index| plan.pictures[*index].time_ns);
        for pause in pauses {
            let position = |time_ns: u64| order.partition_point(|index| plan.pictures[*index].time_ns < time_ns);
            let mut pictures = &order[position(pause.start_ns)..position(pause.end_ns)];
            let mut start_ns = pause.start_ns;
            loop {
                let is_changed = |index: &usize| plan.pictures[*index].is_changed;
                let count = pictures.iter().position(is_changed).unwrap_or(pictures.len());
                let change = pictures.get(count).map(|index| plan.pictures[*index].time_ns);
                let end_ns = change.unwrap_or(pause.end_ns);
                plan.shorten(
                    Pause { start_ns, end_ns },
                    &pictures[..count],
                    max_pause_ns,
                    &survey.sounds,
                );
                let Some(rest) = pictures.get(count + 1..) else {
                    break;
                };
                pictures = rest;
                start_ns = end_ns;
            }
        }
        Ok(plan)
    }

    /// Removes a part of a pause that is too long. The pauses come in order, with the positions of their pictures.
    fn shorten(&mut self, pause: Pause, pictures: &[usize], max_pause_ns: u64, sounds: &[u64]) {
        if pause.duration_ns() <= max_pause_ns {
            return;
        }
        let mut repeats: BTreeMap<TrackNumber, Vec<usize>> = BTreeMap::new();
        let mut unneeded = Vec::new();
        for index in pictures {
            let picture = &self.pictures[*index];
            let indexes = repeats.entry(picture.track).or_default();
            if picture.is_keyframe {
                let first = self.first_unneeded(indexes, *index);
                unneeded.extend(indexes.drain(first..));
            }
            indexes.push(*index);
        }
        let most = repeats.values().map(Vec::len).max().unwrap_or(0);
        let kept_ns = max_pause_ns.max((most as u64 + 1).saturating_mul(MIN_SPACING_NS));
        if pause.duration_ns() <= kept_ns {
            return;
        }
        let lead_ns = LEAD_NS.min(kept_ns / 2);
        let start_ns = pause.start_ns + kept_ns - lead_ns;
        let end_ns = pause.end_ns - lead_ns;
        let part = align(Part { start_ns, end_ns }, sounds);
        if part.end_ns <= part.start_ns {
            return;
        }

        let copy_start_ns = self.to_copy(pause.start_ns);
        let removed_ns = self
            .removed
            .last()
            .map_or(0, |(part, before_ns)| before_ns + part.end_ns - part.start_ns);
        self.removed.push((part, removed_ns));
        let copy_end_ns = self.to_copy(pause.end_ns);
        self.longest_ns = self.longest_ns.max(copy_end_ns - copy_start_ns);
        for index in unneeded {
            self.pictures[index].place = Place::Removed;
        }
        for indexes in repeats.into_values() {
            // Without equal distances, Media Source finds a hole before the next keyframe.
            let spacing_ns = (copy_end_ns - copy_start_ns) / (indexes.len() as u64 + 1);
            for (position, index) in indexes.into_iter().enumerate() {
                let time_ns = copy_start_ns + spacing_ns * (position as u64 + 1);
                self.pictures[index].place = Place::At(time_ns);
            }
        }
    }

    /// Returns how many of these pictures must stay, among those of a pause that are before the keyframe at `keyframe`. The positions
    /// are in the order of the times.
    ///
    /// Only a picture that can come after later ones can need one of them, although it is shown before the pause.
    fn first_unneeded(&self, indexes: &mut [usize], keyframe: usize) -> usize {
        let Some(track) = indexes.first().map(|index| &self.pictures[*index]) else {
            return 0;
        };
        if !track.is_reordered {
            return 0;
        }
        let track = track.track;
        indexes.sort_unstable();
        // Those between the first one and the keyframe, from the last one.
        let start = indexes[0].min(keyframe);
        let between = (start..keyframe).rev();
        let needing = between
            .filter(|index| self.pictures[*index].track == track)
            .find(|index| indexes.binary_search(index).is_err());
        let first = needing.map_or(0, |needing| indexes.partition_point(|index| *index < needing));
        indexes[..first].sort_unstable_by_key(|index| self.pictures[*index].time_ns);
        first
    }

    /// Converts a time of the recording.
    fn to_copy(&self, time_ns: u64) -> u64 {
        let count = self.removed.partition_point(|(part, _)| part.start_ns < time_ns);
        match self.removed[..count].last() {
            Some((part, before_ns)) => time_ns - before_ns - (part.end_ns.min(time_ns) - part.start_ns),
            None => time_ns,
        }
    }

    fn is_removed(&self, time_ns: u64) -> bool {
        let index = self.removed.partition_point(|(part, _)| part.end_ns <= time_ns);
        self.removed
            .get(index)
            .is_some_and(|(part, _)| part.start_ns <= time_ns)
    }

    pub(super) fn write<R: Read + Seek, W: Write + Seek>(
        self,
        reader: &mut Reader<R>,
        output: W,
    ) -> Result<(W, Vec<Part>), RemuxError> {
        copy_encrypted(reader, |reader| self.write_frames(reader, output))
    }

    fn write_frames<R: Read + Seek, W: Write + Seek>(
        self,
        reader: &mut Reader<R>,
        output: W,
    ) -> Result<(W, Vec<Part>), RemuxError> {
        let mut header = reader.header().clone();
        prepare_header(&mut header);
        keep_index_style(&mut header, reader)?;
        self.move_chapters(&mut header);
        let tracks = header.tracks.clone();
        // The repeated pictures come with what follows the part that is removed.
        let mut output = Output::with_window(output, header, WINDOW_NS.saturating_add(self.longest_ns))?;
        let mut pictures = self.pictures.iter();
        for_each_frame(reader, |reader, block, frame, time_ns| {
            let Some(track) = tracks.get(block.track.index()) else {
                return Ok(());
            };
            let place = match track {
                track if track.is_video() => pictures.next().map_or(Place::Same, |picture| picture.place),
                track if track.is_extra() => Place::Same,
                _ if self.is_removed(time_ns) => Place::Removed,
                _ => Place::Same,
            };
            let timestamp_ns = match place {
                Place::Same => self.to_copy(time_ns),
                Place::At(time_ns) => time_ns,
                Place::Removed => return Ok(()),
            };
            let duration_ns = block.duration_ns.filter(|_| track.is_extra());
            let end_ns = duration_ns.map(|duration| self.to_copy(time_ns.saturating_add(duration)));
            let mut additions = Vec::new();
            let data = reader.read_packet(block, frame, &mut additions)?.to_vec();
            output.push(OwnedFrame {
                track: block.track,
                timestamp_ns,
                duration_ns: end_ns.map(|end_ns| end_ns.saturating_sub(timestamp_ns)),
                is_keyframe: block.is_keyframe || block.discard_padding_ns.is_some(),
                discard_padding_ns: block.discard_padding_ns,
                data,
                additions,
                is_invisible: block.is_invisible,
            })?;
            Ok(())
        })?;
        let output = output.finish(self.to_copy(self.end_ns))?;
        Ok((output, self.removed.into_iter().map(|(part, _)| part).collect()))
    }

    fn move_chapters(&self, header: &mut SegmentHeader) {
        for chapter in &mut header.chapters {
            chapter.start_ns = self.to_copy(chapter.start_ns);
            chapter.end_ns = chapter.end_ns.map(|end_ns| self.to_copy(end_ns));
        }
    }
}

impl Survey {
    /// Reads everything but the pictures.
    fn new<R: Read + Seek>(reader: &mut Reader<R>, is_active: Judge<'_>) -> Result<Self, RemuxError> {
        let tracks = reader.header().tracks.clone();
        let mut survey = Self {
            end_ns: reader.duration_ns().unwrap_or(0),
            is_empty: true,
            ..Self::default()
        };
        let mut main_sound = None;
        let mut seen = BTreeSet::new();
        for_each_frame(reader, |reader, block, frame, time_ns| {
            let Some(track) = tracks.get(block.track.index()) else {
                return Ok(());
            };
            survey.is_empty = false;
            if track.is_video() {
                if !block.is_invisible {
                    survey.end_ns = survey.end_ns.max(time_ns);
                }
                survey.pictures.push(Picture {
                    track: block.track,
                    time_ns,
                    is_keyframe: block.is_keyframe,
                    is_needed: false,
                    is_reordered: can_reorder(track),
                    // The first one always is.
                    is_changed: seen.insert(block.track),
                    place: Place::Same,
                });
            } else if track.is_extra() {
                let end_ns = time_ns.saturating_add(block.duration_ns.unwrap_or(0));
                let times = [time_ns, end_ns].map(|time_ns| Pause {
                    start_ns: time_ns,
                    end_ns: time_ns,
                });
                survey.activity.extend(times);
            } else {
                if *main_sound.get_or_insert(block.track) == block.track {
                    survey.sounds.push(time_ns);
                }
                let data = reader.read_start(block.track, frame, usize::MAX)?;
                let duration_ns = match track.codec_id {
                    CodecId::Opus => opus::packet_duration_ns(data).unwrap_or(0),
                    _ => 0,
                };
                let sound = Pause {
                    start_ns: time_ns.saturating_sub(track.codec_delay_ns),
                    end_ns: time_ns.saturating_add(duration_ns),
                };
                survey.end_ns = survey.end_ns.max(sound.end_ns.saturating_sub(track.codec_delay_ns));
                if is_active(track, packet(block, time_ns, data)) {
                    survey.activity.push(sound);
                }
            }
            Ok(())
        })?;
        Ok(survey)
    }
}

/// Returns the times without activity that are longer than `max_pause_ns`.
fn pauses(activity: &mut [Pause], end_ns: u64, max_pause_ns: u64) -> Vec<Pause> {
    activity.sort_unstable_by_key(|active| active.start_ns);
    let mut pauses = Vec::new();
    let mut start_ns = 0;
    let end = Pause {
        start_ns: end_ns,
        end_ns,
    };
    for active in activity.iter().copied().chain([end]) {
        let pause = Pause {
            start_ns,
            end_ns: active.start_ns.min(end_ns),
        };
        if pause.duration_ns() > max_pause_ns {
            pauses.push(pause);
        }
        start_ns = start_ns.max(active.end_ns);
    }
    pauses
}

/// Chooses the pictures to decode: those of the pauses, the one that is shown when a pause starts, and those that they need.
fn choose_pictures(pictures: &mut [Picture], pauses: &[Pause]) {
    let mut tracks: Vec<TrackNumber> = pictures.iter().map(|picture| picture.track).collect();
    tracks.sort_unstable();
    tracks.dedup();
    for track in tracks {
        // Pictures that come after a later one are followed by the next one of their times.
        let mut times: Vec<_> = pictures
            .iter()
            .filter(|picture| picture.track == track && picture.is_reordered)
            .map(|picture| picture.time_ns)
            .collect();
        times.sort_unstable();
        // Going back, whether the pictures until the previous keyframe are needed.
        let mut is_needed = false;
        let mut next_ns = u64::MAX;
        for picture in pictures.iter_mut().rev().filter(|picture| picture.track == track) {
            if picture.is_reordered {
                let next = times.partition_point(|time_ns| *time_ns <= picture.time_ns);
                next_ns = times.get(next).copied().unwrap_or(u64::MAX);
            }
            let index = pauses.partition_point(|pause| pause.end_ns <= picture.time_ns);
            let is_in_pause = pauses.get(index).is_some_and(|pause| pause.start_ns < next_ns);
            is_needed |= is_in_pause;
            picture.is_needed = is_needed;
            is_needed &= !picture.is_keyframe;
            next_ns = picture.time_ns;
        }
    }
}

fn find_changes<R: Read + Seek>(
    reader: &mut Reader<R>,
    pictures: &mut [Picture],
    is_active: Judge<'_>,
) -> Result<(), RemuxError> {
    if !pictures.iter().any(|picture| picture.is_needed) {
        return Ok(());
    }
    let tracks = reader.header().tracks.clone();
    let mut next_pictures = pictures.iter_mut();
    for_each_frame(reader, |reader, block, frame, time_ns| {
        let Some(track) = tracks.get(block.track.index()).filter(|track| track.is_video()) else {
            return Ok(());
        };
        let Some(picture) = next_pictures.next().filter(|picture| picture.is_needed) else {
            return Ok(());
        };
        let mut additions = Vec::new();
        let data = reader.read_packet(block, frame, &mut additions)?;
        let packet = Packet {
            additions: &additions,
            ..packet(block, time_ns, data)
        };
        picture.is_changed |= is_active(track, packet);
        Ok(())
    })?;
    share_changes(pictures);
    Ok(())
}

/// Makes a change count for all the pictures that are not in the order of their times: each was compared with one that is not
/// always shown before it.
fn share_changes(pictures: &mut [Picture]) {
    /// Picture that is later than those that come after it.
    struct Latest {
        time_ns: u64,
        /// It, and those that come after it.
        indexes: Vec<usize>,
        is_changed: bool,
    }

    let mut latest: BTreeMap<TrackNumber, Latest> = BTreeMap::new();
    for index in 0..pictures.len() {
        let picture = &pictures[index];
        if !picture.is_reordered {
            continue;
        }
        let new = Latest {
            time_ns: picture.time_ns,
            indexes: vec![index],
            is_changed: picture.is_changed,
        };
        match latest.get_mut(&picture.track) {
            Some(latest) if picture.time_ns < latest.time_ns => {
                let was_changed = latest.is_changed;
                latest.is_changed |= picture.is_changed;
                latest.indexes.push(index);
                if !was_changed && latest.is_changed {
                    latest
                        .indexes
                        .iter()
                        .for_each(|index| pictures[*index].is_changed = true);
                }
                pictures[index].is_changed = latest.is_changed;
            }
            _ => {
                latest.insert(picture.track, new);
            }
        }
    }
}

/// Moves the ends of a part to the starts of two packets of sound, if there is sound there.
fn align(part: Part, sounds: &[u64]) -> Part {
    let next = sounds
        .get(sounds.partition_point(|time_ns| *time_ns < part.start_ns))
        .copied();
    let count = sounds.partition_point(|time_ns| *time_ns <= part.end_ns);
    let last = count.checked_sub(1).and_then(|index| sounds.get(index)).copied();
    Part {
        start_ns: next
            .filter(|next| next - part.start_ns <= MAX_PACKET_NS)
            .unwrap_or(part.start_ns),
        end_ns: last
            .filter(|last| part.end_ns - last <= MAX_PACKET_NS)
            .unwrap_or(part.end_ns),
    }
}

/// Reads the headers of all the frames of the file. This always gives the same frames, in the same order.
fn for_each_frame<R: Read + Seek>(
    reader: &mut Reader<R>,
    mut take: impl FnMut(&mut Reader<R>, &BlockInfo, FrameRange, u64) -> Result<(), RemuxError>,
) -> Result<(), RemuxError> {
    let mut picture_times = PictureTimes::new(reader.header());
    reader.rewind();
    loop {
        let block = match reader.next_block() {
            Ok(Some(block)) => block,
            Ok(None) => return Ok(()),
            Err(error) => {
                ignore_damage(error)?;
                continue;
            }
        };
        let times = reader.frame_times(&block)?;
        for (frame, time_ns) in block.frames.iter().zip(times) {
            take(reader, &block, *frame, picture_times.correct(block.track, time_ns))?;
        }
    }
}

fn packet<'a>(block: &BlockInfo, time_ns: u64, data: &'a [u8]) -> Packet<'a> {
    Packet {
        duration_ns: block.duration_ns,
        is_invisible: block.is_invisible,
        ..Packet::new(Frame {
            track: block.track,
            timestamp_ns: time_ns,
            is_keyframe: block.is_keyframe,
            discard_padding_ns: block.discard_padding_ns,
            data,
        })
    }
}
