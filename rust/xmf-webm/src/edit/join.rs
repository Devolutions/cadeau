//! Writes recordings one after the other.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Seek, Write};
use std::mem;
use std::ops::Range;

use super::clock::SoundClock;
use super::sorter::{Output, OwnedFrame};
use super::{
    check_tracks, enable_tracks, ignore_damage, keep_index_style, prepare_header, retarget, signed, unsigned, JoinError,
};
use crate::attachment::Attachment;
use crate::av1::Av1Features;
use crate::chapters::{for_each_chapter, move_times, ChapterList};
use crate::ebml::{id, matroska_id};
use crate::header::{
    random_uid, AspectRatioType, CodecId, Interlacing, SegmentHeader, Track, TrackNumber, TrackSettings, VideoSettings,
};
use crate::metadata::{Tag, TagTarget};
use crate::mux::MuxError;
use crate::opus::{self, Head};
use crate::order::can_reorder;
use crate::parse::ParseError;
use crate::reader::{AnyReader, BlockInfo, Packet, Reader};
use crate::remux::{Mismatch, RemuxError};
use crate::vp9::Vp9Config;

/// Duration of the last frame of a video when nothing tells it.
const DEFAULT_FRAME_NS: u64 = 40_000_000;

/// The last frame of a video is taken as long as the one before, up to this.
const MAX_FRAME_NS: u64 = 1_000_000_000;

/// Shorter gaps in the sound are left as they are, since a packet of silence would disturb the decoder. They are added up, so that
/// joining many recordings does not make the sound early.
const MIN_GAP_NS: i64 = 5_000_000;

/// Most silence to add in a track: two days, which take 30 MB. A damaged file can ask for centuries.
const MAX_SILENCE_NS: i64 = 48 * 3_600 * 1_000_000_000;

/// With more attached files of the same name, type and size, comparing all of them could take hours.
const MAX_COMPARED: usize = 8;

/// When an input has nothing for longer than this at its start, this time is left out. A part of a live stream can start after hours.
const MAX_EMPTY_START_NS: u64 = 1_000_000_000;

/// Differences of time that come from the rounding of the timestamps.
const ROUNDING_NS: i64 = 1_000_000;

/// Writes recordings one after the other to `output`, which is returned with the time at which each of them starts there, in
/// nanoseconds.
///
/// A recording starts when the picture and the sound of the previous one are finished. When it has nothing for more than a second at
/// its start, as a part of a live stream, this time is left out, and the returned time is the one of its first frame. Only the first
/// recording keeps it. This is what must be the same, and what
/// can differ:
///
/// - Video: the number of tracks, their codec, and the format and colors of the samples must be the same. The size can change, as it can
///   in the middle of a recording, unless a track has a display size or cropping.
/// - Opus: mono and stereo can be mixed. Silence is added when a recording has no sound, or less than its video, since many
///   players do not support gaps. The sound can start up to one packet later than the end of the previous one.
/// - Other audio codecs: the tracks must have the same codec private data, and all the recordings must have them.
/// - Text: tracks that have the same kind, language and name become one. Others are added.
/// - Encryption: all the recordings must have the same key IDs, for the same tracks. The frames are copied as they are, so the keys
///   are not needed. Nothing can be added to an encrypted track: the sound has a hole where there would be silence, and all the
///   recordings must have sound if one has it. As when [cutting](super::cut()), the time from one packet to the next tells how long
///   it lasts. The format of VP9 is only compared when the headers have it.
///
/// A copy cannot repair recordings that were encrypted with the same key and the same IVs: their frames can be read without the
/// key, before as after.
///
/// All the chapters are kept, and move with the frames. The title, the date and the tags are those of the first recording,
/// followed by the tags of the others that have other names.
///
/// This changes the positions of the readers, and which of their tracks are enabled: all of them are copied.
///
/// # Errors
///
/// Fails with [`RemuxError::Mismatch`] when a recording cannot follow the previous ones, with [`RemuxError::NothingToCopy`]
/// when there are no recordings, with [`ParseError::Encoded`](crate::ParseError::Encoded) when a track is compressed, and
/// when an input or the output fails.
pub fn join<R: Read + Seek, W: Write + Seek>(inputs: &mut [Reader<R>], output: W) -> Result<(W, Vec<u64>), JoinError> {
    let mut inputs: Vec<_> = inputs.iter_mut().map(Reader::as_dyn).collect();
    let set_raw = |inputs: &mut [&mut AnyReader<'_>], is_raw| inputs.iter_mut().for_each(|input| input.set_raw(is_raw));
    set_raw(&mut inputs, true);
    let result = Plan::new(&mut inputs).and_then(|plan| plan.write(&mut inputs, output));
    set_raw(&mut inputs, false);
    result
}

/// What to copy, once the headers of all the blocks are known.
#[derive(Debug)]
pub(super) struct Plan {
    header: SegmentHeader,
    inputs: Vec<InputPlan>,
    /// Opus tracks of the output.
    sounds: Vec<Sound>,
    attachments: Vec<JoinedAttachment>,
}

/// IDs of an input, with those that they have in the output.
type NewUids = BTreeMap<u64, u64>;

/// File that is inside one of the inputs.
#[derive(Debug)]
struct JoinedAttachment {
    /// With its ID in the output.
    attachment: Attachment,
    input: usize,
    /// Position in the input.
    index: usize,
}

#[derive(Debug, Default)]
struct InputPlan {
    /// Time in the output.
    start_ns: u64,
    /// Time of the input that is at [`start_ns`](Self::start_ns): there is nothing before, and this time is left out.
    origin_ns: u64,
    end_ns: u64,
    /// Tracks of the output, by position in the input.
    outputs: Vec<TrackNumber>,
    /// Delay of each track of the input, by position. Only for Opus.
    delays_ns: Vec<u64>,
    /// Sound of the input, by position in [`Plan::sounds`].
    sounds: Vec<Option<SoundRange>>,
    /// Tracks that the output has because of this input, by position.
    new_tracks: Range<usize>,
    /// IDs of the attachments, in the input and in the output.
    attachment_uids: NewUids,
}

/// When the sound of an input is played, from the [origin](InputPlan::origin_ns) of this input.
#[derive(Debug, Clone, Copy)]
struct SoundRange {
    /// Start of the first packet that is played, at least in part. This can be negative.
    start_ns: i64,
    end_ns: i64,
}

/// Opus track of the output.
#[derive(Debug, Clone)]
struct Sound {
    track: TrackNumber,
    is_stereo: bool,
    delay_ns: u64,
    /// Whether silence can be added, which must be encrypted in some tracks, and is only known for the usual channels.
    can_be_silent: bool,
    /// Time in the output at which the sound written so far ends. Absent when there is none.
    position_ns: Option<i64>,
    /// Gaps so far that were too short for silence.
    small_gaps_ns: i64,
    /// Silence that was added.
    silence_ns: i64,
}

impl Plan {
    pub(super) fn new(inputs: &mut [&mut AnyReader<'_>]) -> Result<Self, JoinError> {
        let first = inputs.first().ok_or(JoinError {
            input: None,
            error: RemuxError::NothingToCopy,
        })?;
        let mut header = first.header().clone();
        header.tracks.clear();
        header.tags.clear();
        header.take_chapter_lists();

        let mut plans = Vec::with_capacity(inputs.len());
        for (index, input) in inputs.iter_mut().enumerate() {
            let plan = add_input(&mut header, input, index).map_err(|error| JoinError {
                input: Some(index),
                error,
            })?;
            plans.push(plan);
        }
        check_all_have_audio(&header, &plans)?;

        let to_sound = |(index, track): (usize, &Track)| {
            let head = track.codec_private.as_deref().and_then(Head::parse);
            let head = head.filter(|_| track.codec_id == CodecId::Opus)?;
            Some(Sound {
                track: header.track_number(index)?,
                is_stereo: head.is_stereo(),
                delay_ns: track.codec_delay_ns,
                can_be_silent: head.has_simple_channels() && track.has_plain_frames(),
                position_ns: None,
                small_gaps_ns: 0,
                silence_ns: 0,
            })
        };
        let sounds: Vec<_> = header.tracks.iter().enumerate().filter_map(to_sound).collect();
        let mut plan = Self {
            header,
            inputs: plans,
            sounds,
            attachments: Vec::new(),
        };
        plan.place(inputs)?;
        plan.add_attachments(inputs)?;
        plan.add_metadata(inputs);
        prepare_header(&mut plan.header);
        Ok(plan)
    }

    /// Finds when each input starts.
    fn place(&mut self, inputs: &mut [&mut AnyReader<'_>]) -> Result<(), JoinError> {
        let scale = self.header.timecode_scale_ns;
        let mut start_ns = 0;
        let mut sound_ends_ns: Vec<Option<i64>> = vec![None; self.sounds.len()];
        for (index, (plan, input)) in self.inputs.iter_mut().zip(inputs).enumerate() {
            let to_error = |error| JoinError {
                input: Some(index),
                error,
            };
            if index > 0 {
                let first_ns = first_time_ns(input).map_err(to_error)?;
                plan.origin_ns = first_ns.filter(|time| *time > MAX_EMPTY_START_NS).unwrap_or(0);
            }
            let duration_ns = plan.measure(input, &self.sounds).map_err(to_error)?;
            for (end_ns, sound) in sound_ends_ns.iter().zip(&plan.sounds) {
                if let (Some(end_ns), Some(sound)) = (end_ns, sound) {
                    start_ns = start_ns.max(unsigned(end_ns.saturating_sub(sound.start_ns)));
                }
            }
            // The end of the previous input can also be before a multiple of the scale.
            start_ns = start_ns.div_ceil(scale).saturating_mul(scale);
            plan.start_ns = start_ns;
            plan.end_ns = start_ns.saturating_add(duration_ns);
            for (end_ns, sound) in sound_ends_ns.iter_mut().zip(&plan.sounds) {
                *end_ns = sound
                    .map(|sound| signed(start_ns).saturating_add(sound.end_ns))
                    .or(*end_ns);
            }
            start_ns = plan.end_ns;
        }
        Ok(())
    }

    /// Chooses the files to put inside the output: those of all the inputs, but only once when several have the same.
    fn add_attachments(&mut self, inputs: &mut [&mut AnyReader<'_>]) -> Result<(), JoinError> {
        // A file can have thousands of them.
        let mut used_uids = BTreeSet::new();
        let mut alike: BTreeMap<_, Vec<usize>> = BTreeMap::new();
        for input in 0..inputs.len() {
            if !inputs[input].header().is_matroska {
                continue;
            }
            for index in 0..inputs[input].attachments().len() {
                let to_error = |error: ParseError| JoinError {
                    input: Some(input),
                    error: error.into(),
                };
                if !inputs[input].has_whole_attachment(index) {
                    continue;
                }
                let mut attachment = inputs[input].attachments()[index].clone();
                let old_uid = attachment.uid;
                let kind = (attachment.name.clone(), attachment.media_type.clone(), attachment.size);
                let alike = alike.entry(kind).or_default();
                let mut same = None;
                // They are in the order of the inputs.
                for &position in alike.iter().take(MAX_COMPARED) {
                    let other = &self.attachments[position];
                    if other.input == input {
                        break;
                    }
                    if has_same_content(inputs, (other.input, other.index), (input, index)).map_err(to_error)? {
                        same = Some(position);
                        break;
                    }
                }
                let new_uid = match same {
                    Some(position) => self.attachments[position].attachment.uid,
                    None => {
                        let uid = old_uid
                            .filter(|uid| !used_uids.contains(uid))
                            .unwrap_or_else(random_uid);
                        used_uids.insert(uid);
                        attachment.uid = Some(uid);
                        alike.push(self.attachments.len());
                        self.attachments.push(JoinedAttachment {
                            attachment,
                            input,
                            index,
                        });
                        Some(uid)
                    }
                };
                if let Some((old, new)) = old_uid.zip(new_uid) {
                    self.inputs[input].attachment_uids.entry(old).or_insert(new);
                }
            }
        }
        for plan in &self.inputs {
            for track in &mut self.header.tracks[plan.new_tracks.clone()] {
                relink(track, &plan.attachment_uids);
            }
        }
        Ok(())
    }

    /// Adds the chapters and tags of all the inputs.
    fn add_metadata(&mut self, inputs: &[&mut AnyReader<'_>]) {
        let last = self.inputs.len() - 1;
        let to_lists = |input: &&mut AnyReader<'_>| {
            let mut header = input.header().clone();
            header.remove_ids();
            header.take_chapter_lists()
        };
        let all_lists: Vec<_> = inputs.iter().map(to_lists).collect();
        let mut joined: Vec<ChapterList> = Vec::new();
        // There can be thousands of chapters and tags.
        let (mut used_uids, mut used_string_uids) = (BTreeSet::new(), BTreeSet::new());
        let mut used_editions = BTreeSet::new();
        let mut known_names: BTreeMap<_, BTreeSet<Vec<u8>>> = BTreeMap::new();
        for (index, ((plan, input), lists)) in self.inputs.iter().zip(inputs).zip(&all_lists).enumerate() {
            let move_time = |time: u64| {
                let time = time.saturating_sub(plan.origin_ns);
                time.saturating_add(plan.start_ns).min(plan.end_ns)
            };
            let mut new_uids = NewUids::new();
            let mut new_editions = NewUids::new();
            let mut lists = lists.clone();
            for (position, list) in lists.iter_mut().enumerate() {
                // Players would leave out the inputs that do not have such a list.
                let is_ordered =
                    |lists: &Vec<ChapterList>| lists.get(position).is_some_and(|list| list.edition.is_ordered);
                list.edition.is_ordered = all_lists.iter().all(is_ordered);
                if !list.edition.is_ordered {
                    list.chapters.retain(|chapter| !chapter.is_linked());
                    list.chapters.sort_by_key(|chapter| chapter.start_ns);
                    // Without an end, the last chapter would go on in the next input.
                    if let Some(chapter) = list.chapters.last_mut().filter(|_| index < last) {
                        chapter.end_ns.get_or_insert(u64::MAX);
                    }
                }
                move_times(&mut list.chapters, &move_time);
                for_each_chapter(&mut list.chapters, &mut |chapter| {
                    // Files that were cut from the same one have the same IDs.
                    let string_uid = chapter.string_uid.take();
                    chapter.string_uid = string_uid.filter(|uid| !used_string_uids.contains(uid));
                    let uid = chapter.uid.filter(|uid| !used_uids.contains(uid));
                    let uid = uid.unwrap_or_else(random_uid);
                    if let Some(old) = chapter.uid {
                        new_uids.entry(old).or_insert(uid);
                    }
                    chapter.uid = Some(uid);
                });
            }
            for list in &mut lists {
                for_each_chapter(&mut list.chapters, &mut |chapter| {
                    used_uids.extend(chapter.uid);
                    used_string_uids.extend(chapter.string_uid.clone());
                });
            }
            for (position, mut list) in lists.into_iter().enumerate() {
                let old_uid = list.edition.uid;
                let free_uid = || {
                    old_uid.map(|uid| {
                        if used_editions.contains(&uid) {
                            random_uid()
                        } else {
                            uid
                        }
                    })
                };
                let new_uid = if let Some(other) = joined.get_mut(position) {
                    other.chapters.append(&mut list.chapters);
                    other.edition.uid = other.edition.uid.or_else(free_uid);
                    other.edition.uid
                } else {
                    list.edition.uid = free_uid();
                    let uid = list.edition.uid;
                    joined.push(list);
                    uid
                };
                used_editions.extend(new_uid);
                if let Some((old, new)) = old_uid.zip(new_uid) {
                    new_editions.entry(old).or_insert(new);
                }
            }

            let tags = retarget(input.header().tags.iter().cloned(), |target| match target {
                TagTarget::Track(track) => plan.outputs.get(track.index()).copied().map(TagTarget::Track),
                TagTarget::Chapter(uid) => new_uids.get(&uid).copied().map(TagTarget::Chapter),
                TagTarget::Edition(uid) => new_editions.get(&uid).copied().map(TagTarget::Edition),
                TagTarget::Attachment(uid) => plan.attachment_uids.get(&uid).copied().map(TagTarget::Attachment),
            });
            let known = self.header.tags.len();
            for mut tag in tags {
                if let Some(names) = known_names.get(&subject(&tag)) {
                    tag.simple_tags.retain(|simple| !names.contains(&simple.name));
                }
                if !tag.simple_tags.is_empty() {
                    self.header.tags.push(tag);
                }
            }
            for tag in &self.header.tags[known..] {
                let names = tag.simple_tags.iter().map(|simple| simple.name.clone());
                known_names.entry(subject(tag)).or_default().extend(names);
            }
        }
        self.header.set_chapter_lists(joined);
    }

    pub(super) fn write<W: Write + Seek>(
        self,
        inputs: &mut [&mut AnyReader<'_>],
        output: W,
    ) -> Result<(W, Vec<u64>), JoinError> {
        let to_error = |input: Option<usize>| move |error| JoinError { input, error };
        let output = Output::new(output, self.header.clone());
        let mut writer = Writer {
            output: output.map_err(|error| to_error(None)(error.into()))?,
            tracks: &self.header.tracks,
            sounds: self.sounds.clone(),
            next: Vec::new(),
            is_first_written: vec![false; self.header.tracks.len()],
        };
        let attachments: Vec<_> = self
            .attachments
            .iter()
            .map(|joined| joined.attachment.clone())
            .collect();
        let read = |index: usize, offset: u64, buffer: &mut [u8]| {
            let joined = &self.attachments[index];
            inputs[joined.input].read_attachment(joined.index, offset, buffer)
        };
        let result = writer.output.muxer().write_attachments(&attachments, read);
        result.map_err(to_error(None))?;
        for (index, plan) in self.inputs.iter().enumerate() {
            writer.next = match (self.inputs.get(index + 1), inputs.get_mut(index + 1)) {
                (Some(plan), Some(input)) => plan
                    .first_pictures(input)
                    .map_err(|error| to_error(Some(index + 1))(error))?,
                _ => Vec::new(),
            };
            let Some(input) = inputs.get_mut(index) else {
                break;
            };
            writer.copy(plan, input, index == 0).map_err(|error| match error {
                RemuxError::Mux(MuxError::Io(_)) => to_error(None)(error),
                error => to_error(Some(index))(error),
            })?;
        }
        let duration_ns = self.inputs.last().map_or(0, |input| input.end_ns);
        let output = writer.output.finish(duration_ns);
        let output = output.map_err(|error| to_error(None)(error.into()))?;
        Ok((output, self.inputs.iter().map(|input| input.start_ns).collect()))
    }
}

struct Writer<'plan, W> {
    output: Output<W>,
    tracks: &'plan [Track],
    sounds: Vec<Sound>,
    /// What the next input starts with.
    next: Vec<FirstPicture>,
    /// Whether the first picture of the input was already written with the previous one, by track.
    is_first_written: Vec<bool>,
}

/// First picture of an input, in a track whose pictures can come after later ones.
struct FirstPicture {
    track: TrackNumber,
    /// In the output.
    time_ns: u64,
    data: Vec<u8>,
}

impl<W: Write + Seek> Writer<'_, W> {
    fn copy(&mut self, plan: &InputPlan, input: &mut AnyReader<'_>, is_first: bool) -> Result<(), RemuxError> {
        let mut has_started = vec![false; self.sounds.len()];
        let mut is_first_written = mem::replace(&mut self.is_first_written, vec![false; self.tracks.len()]);
        for (sound, range) in self.sounds.iter_mut().zip(&plan.sounds) {
            // The first recording can also start without sound, as it does alone.
            if !(is_first && range.is_some()) {
                sound.position_ns.get_or_insert(-signed(sound.delay_ns));
            }
        }
        let mut clocks: Vec<_> = input.header().tracks.iter().map(SoundClock::new).collect();
        enable_tracks(input, |_, _| true);
        input.rewind();
        loop {
            let packet = match input.next_frame() {
                Ok(Some(packet)) => packet,
                Ok(None) => return Ok(()),
                Err(error) => {
                    ignore_damage(error)?;
                    continue;
                }
            };
            let index = packet.frame.track.index();
            let Some(track) = plan.outputs.get(index).copied() else {
                continue;
            };
            let sound_index = self.sounds.iter().position(|sound| sound.track == track);
            let delay_ns = sound_index.and_then(|_| plan.delays_ns.get(index)).copied();
            let input_ns = signed(packet.frame.timestamp_ns) - signed(plan.origin_ns);
            let played_ns = input_ns - signed(delay_ns.unwrap_or(0));
            let time_ns = signed(plan.start_ns).saturating_add(played_ns);
            let clock = clocks.get_mut(index).filter(|_| sound_index.is_some());
            let duration_ns = clock.map_or(0, |clock| {
                clock.duration_ns(packet.frame.timestamp_ns, packet.frame.data)
            });
            let duration_ns = signed(duration_ns);
            if sound_index.is_some() && !is_first && played_ns.saturating_add(duration_ns) <= 0 {
                // Only the decoder needed it, and it now has the end of the previous recording.
                continue;
            }

            for (index, range) in plan.sounds.iter().enumerate() {
                self.fill(index, *range, plan.start_ns, has_started[index], time_ns)?;
            }
            // Its time was the start of this input.
            if mem::take(&mut is_first_written[track.index()]) {
                continue;
            }
            let mut frame = to_owned(&packet, track, unsigned(time_ns));
            if frame.is_invisible && frame.is_keyframe {
                // When a recording was split just before a keyframe that the last pictures need, both parts have it. Decoding it
                // twice could break the next pictures.
                let mut next = self.next.iter();
                if let Some(next) = next.find(|next| next.track == track && next.data == frame.data) {
                    frame.timestamp_ns = next.time_ns;
                    frame.is_invisible = false;
                    self.is_first_written[track.index()] = true;
                }
            }
            if let Some(index) = sound_index {
                let sound = &mut self.sounds[index];
                let is_late = sound.position_ns.is_some_and(|position| position < time_ns);
                if !has_started[index] && is_late {
                    self.add_silence(index, time_ns, true)?;
                }
                has_started[index] = true;
                let sound = &mut self.sounds[index];
                let padding_ns = packet.frame.discard_padding_ns.unwrap_or(0).max(0);
                sound.position_ns = Some(time_ns.saturating_add(duration_ns).saturating_sub(padding_ns));
                frame.timestamp_ns = unsigned(time_ns.saturating_add(signed(sound.delay_ns)));
                frame.is_keyframe = true;
            } else if self.tracks.get(track.index()).is_some_and(Track::is_extra) {
                // It must not go over the next recording.
                let left_ns = plan.end_ns.saturating_sub(frame.timestamp_ns);
                frame.duration_ns = packet.duration_ns.map(|duration| duration.min(left_ns));
            }
            self.output.push(frame)?;
        }
    }

    /// Adds silence up to `time_ns` in a track that has no sound there.
    fn fill(
        &mut self,
        index: usize,
        range: Option<SoundRange>,
        start_ns: u64,
        has_started: bool,
        time_ns: i64,
    ) -> Result<(), MuxError> {
        let Some(position_ns) = self.sounds[index].position_ns else {
            return Ok(());
        };
        let in_output = |time: i64| signed(start_ns).saturating_add(time);
        let limit_ns = match range {
            None => time_ns,
            Some(range) if !has_started => time_ns.min(in_output(range.start_ns)),
            Some(range) if position_ns >= in_output(range.end_ns) - ROUNDING_NS => time_ns,
            Some(_) => return Ok(()),
        };
        self.add_silence(index, limit_ns, false)
    }

    /// Adds packets of silence that end at `limit_ns` or before. With `is_exact`, the last one is made shorter to end there.
    fn add_silence(&mut self, index: usize, limit_ns: i64, is_exact: bool) -> Result<(), MuxError> {
        const LONGEST_NS: i64 = opus::MAX_SILENT_FRAMES as i64 * opus::SILENT_FRAME_NS;

        let sound = &mut self.sounds[index];
        let Some(mut position_ns) = sound.position_ns.filter(|_| sound.can_be_silent) else {
            return Ok(());
        };
        let is_too_much = sound.silence_ns.saturating_add(limit_ns.saturating_sub(position_ns)) > MAX_SILENCE_NS;
        if is_too_much {
            sound.position_ns = Some(position_ns.max(limit_ns));
            return Ok(());
        }
        loop {
            let left_ns = limit_ns.saturating_sub(position_ns);
            let gap_ns = left_ns.saturating_add(sound.small_gaps_ns);
            let (frame_count, padding_ns) = match left_ns {
                LONGEST_NS.. => (opus::MAX_SILENT_FRAMES, 0),
                opus::SILENT_FRAME_NS.. => (1, 0),
                1.. if is_exact && gap_ns >= MIN_GAP_NS => {
                    sound.small_gaps_ns = 0;
                    (1, (opus::SILENT_FRAME_NS - gap_ns).max(0))
                }
                1.. if is_exact => {
                    sound.small_gaps_ns = gap_ns;
                    break;
                }
                _ => break,
            };
            self.output.push(OwnedFrame {
                track: sound.track,
                timestamp_ns: unsigned(position_ns.saturating_add(signed(sound.delay_ns))),
                duration_ns: None,
                is_keyframe: true,
                discard_padding_ns: Some(padding_ns).filter(|padding| *padding > 0),
                data: opus::silence(sound.is_stereo, frame_count),
                additions: Vec::new(),
                is_invisible: false,
            })?;
            let duration_ns = i64::from(frame_count) * opus::SILENT_FRAME_NS - padding_ns;
            position_ns += duration_ns;
            sound.silence_ns += duration_ns;
        }
        sound.position_ns = Some(position_ns.min(limit_ns));
        Ok(())
    }
}

fn to_owned(packet: &Packet<'_>, track: TrackNumber, timestamp_ns: u64) -> OwnedFrame {
    OwnedFrame {
        track,
        timestamp_ns,
        duration_ns: None,
        is_keyframe: packet.frame.is_keyframe,
        discard_padding_ns: packet.frame.discard_padding_ns,
        data: packet.frame.data.to_vec(),
        additions: packet.additions.to_vec(),
        is_invisible: packet.is_invisible,
    }
}

impl InputPlan {
    /// Reads the first picture of the tracks where the previous input can also have it.
    fn first_pictures(&self, input: &mut AnyReader<'_>) -> Result<Vec<FirstPicture>, RemuxError> {
        let mut is_searched: Vec<_> = input.header().tracks.iter().map(can_reorder).collect();
        let mut pictures = Vec::new();
        enable_tracks(input, |_, index| is_searched[index]);
        input.rewind();
        while is_searched.contains(&true) {
            match input.next_frame() {
                Ok(Some(packet)) => {
                    let index = packet.frame.track.index();
                    let is_first = mem::take(&mut is_searched[index]);
                    if let Some(track) = self.outputs.get(index).copied().filter(|_| is_first) {
                        let time_ns = packet.frame.timestamp_ns.saturating_sub(self.origin_ns);
                        pictures.push(FirstPicture {
                            track,
                            time_ns: self.start_ns.saturating_add(time_ns),
                            data: packet.frame.data.to_vec(),
                        });
                    }
                }
                Ok(None) => break,
                Err(error) => ignore_damage(error)?,
            }
        }
        Ok(pictures)
    }

    /// Returns the duration of the input from its origin, and finds when it has sound.
    fn measure(&mut self, input: &mut AnyReader<'_>, sounds: &[Sound]) -> Result<u64, RemuxError> {
        #[derive(Default, Clone, Copy)]
        struct TrackEnd {
            last_ns: Option<u64>,
            /// Duration of the last frame.
            step_ns: Option<u64>,
        }

        impl TrackEnd {
            /// Adds a picture that can be earlier than the last one.
            fn add_reordered(&mut self, time_ns: u64, duration_ns: Option<u64>) {
                match self.last_ns {
                    // It is between the last one and the others.
                    Some(last_ns) if time_ns < last_ns => {
                        let step_ns = last_ns - time_ns;
                        self.step_ns = Some(self.step_ns.map_or(step_ns, |step| step.min(step_ns)));
                    }
                    Some(last_ns) if time_ns == last_ns => {}
                    last_ns => {
                        self.step_ns = duration_ns.or_else(|| last_ns.map(|last_ns| time_ns - last_ns));
                        self.last_ns = Some(time_ns);
                    }
                }
            }
        }

        self.sounds = vec![None; sounds.len()];
        let mut ends = vec![TrackEnd::default(); self.outputs.len()];
        let mut clocks: Vec<_> = input.header().tracks.iter().map(SoundClock::new).collect();
        let mut text_end_ns = 0;
        enable_tracks(input, |_, _| true);
        input.rewind();
        loop {
            let block = match input.next_block() {
                Ok(Some(block)) => block,
                Ok(None) => break,
                Err(error) => {
                    ignore_damage(error)?;
                    continue;
                }
            };
            let index = block.track.index();
            let time_ns = block.timestamp_ns;
            let sound = sounds
                .iter()
                .position(|sound| self.outputs.get(index) == Some(&sound.track));
            if let Some(sound) = sound {
                let played_ns = signed(time_ns) - signed(self.origin_ns) - signed(self.delays_ns[index]);
                let duration_ns = sound_duration_ns(input, &block, &mut clocks[index])?;
                let packets_end_ns = played_ns.saturating_add(duration_ns);
                let end_ns = packets_end_ns.saturating_sub(block.discard_padding_ns.unwrap_or(0).max(0));
                if packets_end_ns > 0 {
                    let range = self.sounds[sound].get_or_insert(SoundRange {
                        start_ns: played_ns,
                        end_ns,
                    });
                    range.end_ns = range.end_ns.max(end_ns);
                }
                continue;
            }
            if input.header().tracks[index].is_extra() {
                text_end_ns = text_end_ns.max(time_ns.saturating_add(block.duration_ns.unwrap_or(0)));
                continue;
            }
            let end = &mut ends[index];
            if can_reorder(&input.header().tracks[index]) {
                if !block.is_invisible {
                    end.add_reordered(time_ns, block.duration_ns);
                }
                continue;
            }
            let last_step_ns = end.last_ns.map(|last_ns| time_ns.saturating_sub(last_ns));
            end.step_ns = block
                .duration_ns
                .or_else(|| last_step_ns.filter(|step| *step > 0))
                .or(end.step_ns);
            end.last_ns = end.last_ns.max(Some(time_ns));
        }

        let frames_end_ns = ends.iter().filter_map(|end| Some((end.last_ns?, end.step_ns)));
        let frames_end_ns = frames_end_ns.map(|(last_ns, step_ns)| {
            match input.duration_ns() {
                // Many files have the time of the last frame instead of the duration.
                Some(duration_ns) if signed(duration_ns) > signed(last_ns).saturating_add(ROUNDING_NS) => duration_ns,
                _ => last_ns.saturating_add(step_ns.unwrap_or(DEFAULT_FRAME_NS).min(MAX_FRAME_NS)),
            }
        });
        let frames_end_ns = frames_end_ns.map(|end_ns| end_ns.saturating_sub(self.origin_ns));
        let sounds_end_ns = self.sounds.iter().flatten().map(|sound| unsigned(sound.end_ns));
        let end_ns = frames_end_ns.chain(sounds_end_ns).max();
        Ok(end_ns.unwrap_or_else(|| text_end_ns.saturating_sub(self.origin_ns)))
    }
}

/// Returns the time of the first block.
fn first_time_ns(input: &mut AnyReader<'_>) -> Result<Option<u64>, RemuxError> {
    /// Blocks can be a little late.
    const MAX_DELAY_NS: u64 = 1_000_000_000;

    let mut first_ns: Option<u64> = None;
    enable_tracks(input, |_, _| true);
    input.rewind();
    loop {
        match input.next_block() {
            Ok(Some(block)) => {
                let time_ns = block.timestamp_ns;
                if first_ns.is_some_and(|first_ns| time_ns > first_ns.saturating_add(MAX_DELAY_NS)) {
                    return Ok(first_ns);
                }
                first_ns = Some(first_ns.map_or(time_ns, |first_ns| first_ns.min(time_ns)));
                if time_ns <= MAX_EMPTY_START_NS {
                    return Ok(first_ns);
                }
            }
            Ok(None) => return Ok(first_ns),
            Err(error) => ignore_damage(error)?,
        }
    }
}

/// Returns the duration of the packets of a block.
fn sound_duration_ns(input: &mut AnyReader<'_>, block: &BlockInfo, clock: &mut SoundClock) -> Result<i64, RemuxError> {
    let mut duration_ns = 0;
    for frame in &block.frames {
        let start = input.read_start(block.track, *frame, opus::START_LEN)?;
        duration_ns += clock.duration_ns(block.timestamp_ns, start);
    }
    Ok(signed(duration_ns))
}

/// Finds the tracks of the output for those of an input, and adds those that are missing.
fn add_input(
    header: &mut SegmentHeader,
    input: &mut AnyReader<'_>,
    input_index: usize,
) -> Result<InputPlan, RemuxError> {
    check_tracks(input)?;
    if input_index > 0 && key_ids(header) != key_ids(input.header()) {
        return Err(encryption_error("the recordings do not have the same key"));
    }
    keep_index_style(header, input)?;
    header.is_matroska |= input.header().is_matroska;
    let first_new = header.tracks.len();
    header.timecode_scale_ns = header.timecode_scale_ns.min(input.header().timecode_scale_ns);
    let video_count = |header: &SegmentHeader| header.tracks.iter().filter(|track| track.is_video()).count();
    if input_index > 0 && video_count(input.header()) != video_count(header) {
        return Err(video_error("the number of video tracks is not the same"));
    }

    let mut plan = InputPlan::default();
    let mut tracks = input.header().tracks.clone();
    if input.header().signature_track().is_some() {
        tracks.pop();
    }
    for (index, mut track) in tracks.into_iter().enumerate() {
        let has_unknown_format = track.codec_private.is_none() && track.has_plain_frames();
        if track.codec_id == CodecId::Vp9 && has_unknown_format && input_index > 0 {
            track.codec_private = read_vp9_format(input, index)?;
        }
        plan.delays_ns.push(track.codec_delay_ns);
        let is_free = |number: &TrackNumber| !plan.outputs.contains(number);
        let is_same = |other: &Track| match (&track.settings, &other.settings) {
            (TrackSettings::Video(_), TrackSettings::Video(_)) | (TrackSettings::Audio(_), TrackSettings::Audio(_)) => {
                true
            }
            (TrackSettings::Text, TrackSettings::Text) => {
                let key = |track: &Track| {
                    let language = track.language_bcp47.clone().or_else(|| track.language.clone());
                    let mappings = track.block_addition_mappings.clone();
                    (track.codec_id.clone(), language, track.name.clone(), mappings)
                };
                key(&track) == key(other) && has_same_format(&track, other)
            }
            (TrackSettings::Other(kind), TrackSettings::Other(other_kind)) => {
                kind == other_kind && track.codec_id == other.codec_id && has_same_format(&track, other)
            }
            _ => false,
        };
        let numbers = (0..header.tracks.len()).filter_map(|index| header.track_number(index));
        let output = numbers
            .filter(is_free)
            .find(|number| header.track(*number).is_some_and(is_same));
        let output = match output {
            Some(output) => {
                merge_track(&mut header.tracks[output.index()], &track)?;
                output
            }
            None => {
                // An ID must not be used twice.
                track.uid = track.uid.filter(|uid| header.track_with_uid(*uid).is_none());
                header.add_track(track)?
            }
        };
        plan.outputs.push(output);
    }
    plan.new_tracks = first_new..header.tracks.len();
    Ok(plan)
}

/// Changes the IDs of the attached files that a track needs.
fn relink(track: &mut Track, uids: &NewUids) {
    for element in &mut track.other_elements {
        if element.id != matroska_id::ATTACHMENT_LINK {
            continue;
        }
        let uid = element.data.iter().fold(0u64, |uid, byte| uid << 8 | u64::from(*byte));
        if let Some((_, new)) = uids.get_key_value(&uid).filter(|(old, new)| old != new) {
            element.data = new.to_be_bytes().to_vec();
        }
    }
}

/// What a tag is about: in the output, a name comes only once for each.
fn subject(tag: &Tag) -> (Vec<TagTarget>, Option<u64>, Option<Vec<u8>>) {
    (tag.targets.clone(), tag.level, tag.level_name.clone())
}

/// Returns whether a file inside an input is the same as one inside another input. The sizes are the same.
fn has_same_content(
    inputs: &mut [&mut AnyReader<'_>],
    first: (usize, usize),
    second: (usize, usize),
) -> Result<bool, ParseError> {
    const CHUNK_LEN: usize = 64 * 1024;

    let mut buffers = [vec![0; CHUNK_LEN], vec![0; CHUNK_LEN]];
    let mut offset = 0;
    loop {
        let [buffer, other] = &mut buffers;
        let len = inputs[first.0].read_attachment(first.1, offset, buffer)?;
        let other_len = inputs[second.0].read_attachment(second.1, offset, other)?;
        if buffer[..len] != other[..other_len] {
            return Ok(false);
        }
        if len == 0 {
            return Ok(true);
        }
        offset += len as u64;
    }
}

/// Returns whether the packets of two tracks of subtitles, or of something else, can be in the same one.
fn has_same_format(first: &Track, second: &Track) -> bool {
    // The settings of WebVTT and SRT are only styles.
    let is_known = matches!(first.codec_id, CodecId::WebVtt(_) | CodecId::Srt);
    (is_known || first.codec_private == second.codec_private) && has_same_encodings(first, second)
}

/// Returns whether the frames are compressed in the same way.
fn has_same_encodings(first: &Track, second: &Track) -> bool {
    let encodings = |track: &Track| {
        let elements = track.other_elements.iter();
        elements
            .filter(|element| element.id == id::CONTENT_ENCODINGS)
            .cloned()
            .collect::<Vec<_>>()
    };
    encodings(first) == encodings(second)
}

/// Returns the keys that a recording needs.
fn key_ids(header: &SegmentHeader) -> BTreeSet<&[u8]> {
    let encryptions = header.tracks.iter().filter_map(|track| track.encryption.as_ref());
    encryptions.map(|encryption| encryption.key_id.as_slice()).collect()
}

/// Changes the settings of a track of the output so that they are also right for a track of another input.
fn merge_track(output: &mut Track, input: &Track) -> Result<(), RemuxError> {
    if output.encryption != input.encryption {
        return Err(encryption_error("the same tracks are not encrypted everywhere"));
    }
    if !has_same_encodings(output, input) {
        let error = if output.is_video() { video_error } else { audio_error };
        return Err(error("the frames are not compressed in the same way"));
    }
    let has_same_codec = output.codec_id == input.codec_id;
    if let TrackSettings::Video(_) = output.settings {
        if !has_same_codec {
            return Err(video_error("the video codec is not the same"));
        }
        output.codec_private = merge_video_formats(output, input)?;
    }
    if output.block_addition_mappings != input.block_addition_mappings {
        let reason = "the kinds of data that go with the frames are not the same";
        let error = if output.is_video() { video_error } else { audio_error };
        return Err(error(reason));
    }
    match (&mut output.settings, &input.settings) {
        (TrackSettings::Video(output), TrackSettings::Video(input)) => merge_video(output, input)?,
        (TrackSettings::Audio(output_audio), TrackSettings::Audio(input_audio)) => {
            if !has_same_codec {
                return Err(audio_error("the audio codec is not the same"));
            }
            let head = |data: &Option<Vec<u8>>| data.as_deref().and_then(Head::parse);
            let is_opus = output.codec_id == CodecId::Opus;
            let heads = head(&output.codec_private).zip(head(&input.codec_private));
            if let Some((first, second)) = heads.filter(|_| is_opus) {
                let head = first.join(&second);
                let head =
                    head.ok_or_else(|| audio_error("the channels or the volume of the sound are not the same"))?;
                output.codec_private = Some(head.into_bytes());
            } else if output.codec_private != input.codec_private {
                return Err(audio_error("the settings of the audio codec are not the same"));
            }
            output_audio.channels = output_audio.channels.max(input_audio.channels);
        }
        _ => {}
    }
    if output.default_duration_ns != input.default_duration_ns {
        output.default_duration_ns = None;
    }
    if output.codec_name != input.codec_name {
        output.codec_name = None;
    }
    output.is_enabled |= input.is_enabled;
    output.may_have_lacing |= input.may_have_lacing;
    output.max_block_addition_id = output.max_block_addition_id.max(input.max_block_addition_id);
    Ok(())
}

fn merge_video(output: &mut VideoSettings, input: &VideoSettings) -> Result<(), RemuxError> {
    if output.colour != input.colour {
        return Err(video_error("the colors of the video are not the same"));
    }
    if output.stereo_mode != input.stereo_mode || output.projection != input.projection {
        return Err(video_error("the layout of the video is not the same"));
    }
    if output.has_alpha != input.has_alpha {
        return Err(video_error("only some of the videos are transparent"));
    }
    let shape = |video: &VideoSettings| (video.display_size, video.display_unit, video.cropping);
    if shape(output) != shape(input) {
        return Err(video_error("the display size of the video is not the same"));
    }
    let has_shape = output.display_size.is_some() || output.cropping != crate::Cropping::default();
    if has_shape && output.size != input.size {
        return Err(video_error(
            "the size of the video is not the same, and it has a display size or cropping",
        ));
    }
    if output.frame_rate != input.frame_rate {
        output.frame_rate = None;
    }
    if output.interlacing != input.interlacing {
        output.interlacing = Interlacing::Unknown;
    }
    if output.aspect_ratio_type != input.aspect_ratio_type {
        output.aspect_ratio_type = AspectRatioType::Free;
    }
    Ok(())
}

/// Returns the codec private data for the video of both tracks.
fn merge_video_formats(output: &Track, input: &Track) -> Result<Option<Vec<u8>>, RemuxError> {
    let error = || video_error("the format of the video is not the same");
    let (Some(first), Some(second)) = (&output.codec_private, &input.codec_private) else {
        return Ok(output.codec_private.clone());
    };
    let is_same = match output.codec_id {
        CodecId::Vp9 => {
            let size = crate::Dimensions::new(0, 0);
            let configs = Vp9Config::from_codec_private(first, size).zip(Vp9Config::from_codec_private(second, size));
            if let Some((mut config, other)) = configs {
                config.include_level_of(&other);
                return if config.has_same_format(&other) {
                    Ok(Some(config.codec_private()))
                } else {
                    Err(error())
                };
            }
            true
        }
        CodecId::Av1 => Av1Features::from_codec_private(first) == Av1Features::from_codec_private(second),
        CodecId::Vp8 => true,
        _ => first == second,
    };
    is_same.then(|| Some(first.clone())).ok_or_else(error)
}

/// Reads the codec private data that a VP9 track should have from its first frame.
fn read_vp9_format(input: &mut AnyReader<'_>, index: usize) -> Result<Option<Vec<u8>>, RemuxError> {
    /// The settings are in the first bytes.
    const LEN: usize = 32;

    enable_tracks(input, |_, other| other == index);
    input.rewind();
    let Some(block) = input.next_block()? else {
        return Ok(None);
    };
    let Some(frame) = block.frames.first() else {
        return Ok(None);
    };
    let config = Vp9Config::from_packet(input.read_start(block.track, *frame, LEN)?);
    Ok(config.map(|config| config.codec_private()))
}

/// Fails when an input has no sound for a track that is encrypted or not in Opus, since there is no silence for it.
fn check_all_have_audio(header: &SegmentHeader, inputs: &[InputPlan]) -> Result<(), JoinError> {
    for (index, track) in header.tracks.iter().enumerate() {
        let can_be_silent = track.codec_id == CodecId::Opus && track.has_plain_frames();
        let is_checked = matches!(track.settings, TrackSettings::Audio(_)) && !can_be_silent;
        let is_missing = |input: &InputPlan| !input.outputs.iter().any(|output| output.index() == index);
        if let Some(input) = inputs.iter().position(is_missing).filter(|_| is_checked) {
            return Err(JoinError {
                input: Some(input),
                error: audio_error(
                    "a recording has no sound, and silence can only be added in Opus that is not encrypted",
                ),
            });
        }
    }
    Ok(())
}

fn video_error(reason: &'static str) -> RemuxError {
    RemuxError::Mismatch(Mismatch::Video(reason))
}

fn encryption_error(reason: &'static str) -> RemuxError {
    RemuxError::Mismatch(Mismatch::Encryption(reason))
}

fn audio_error(reason: &'static str) -> RemuxError {
    RemuxError::Mismatch(Mismatch::Audio(reason))
}
