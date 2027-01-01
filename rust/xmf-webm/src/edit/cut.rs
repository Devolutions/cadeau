//! Copies what is between two times.

use std::collections::BTreeSet;
use std::io::{Read, Seek, Write};
use std::ops::Range;
use std::{iter, mem};

use super::clock::SoundClock;
use super::repair::vp8_size;
use super::sorter::{Output, OwnedFrame, WINDOW_NS};
use super::{
    check_tracks, copy_encrypted, enable_tracks, ignore_damage, keep_index_style, prepare_header, retarget, signed,
    unsigned, Part,
};
use crate::av1::Av1Config;
use crate::header::{BlockAddition, CodecId, Cropping, Dimensions, SegmentHeader, Track, TrackNumber, TrackSettings};
use crate::metadata::{Chapter, TagTarget};
use crate::opus::{self, Head};
use crate::order::{can_reorder, MAX_REORDERED};
use crate::reader::{AnyReader, Cursor, Packet, Reader};
use crate::remux::RemuxError;
#[cfg(feature = "matroska")]
use crate::sound::SoundFormat;
use crate::vp9::Vp9Config;

/// Longest sound to keep before the start. Files can ask for more than the 80 ms of Opus.
const MAX_PRE_ROLL_NS: u64 = 500_000_000;

/// How long the picture must be still before the start, for the still part to be left out. This is longer than the usual time
/// between two keyframes, so that most cuts just start at a keyframe.
const MIN_STILL_NS: u64 = 10_000_000_000;

/// Time between two pictures that are only there for the next ones, unless there are many.
const LEAD_SPACING_NS: u64 = 10_000_000;

/// Longest time for all these pictures. The output must still be able to sort them with the sound.
const MAX_LEAD_NS: u64 = 900_000_000;

const MS: u64 = 1_000_000;

/// With more pictures than this, they would be too close together.
const MAX_LEAD_PICTURES: u64 = 450;

/// Copies what is between two times to `output`, which is returned. Without an end, this goes to the end of the recording.
///
/// Decoding can only start at a keyframe: the copy starts at the last one at or before `start_ns`, or at the start of the
/// recording if there is none. [`Part::start_ns`] tells its time, which becomes 0 in the copy. `end_ns` is exact.
///
/// The last keyframe can be long before a still part. When nothing changes for more than 10 seconds before `start_ns`, the copy
/// starts less than a second before it instead: the pictures from the keyframe on are needed, but they are put close together, and the
/// time after them is left out. This is only done with a single video track.
///
/// - The keyframes are those of the first video track, or else those of the first audio track.
/// - Opus is cut within its packets, at both ends. The copy has a little sound from before the start, since the decoder needs it,
///   but players do not play it. Other audio codecs are cut between two packets.
/// - A text that is shown when the copy starts or ends is kept, for a shorter time. In a [complete](Reader::new_complete) copy, this is
///   the same for subtitles of any codec. A packet that has no duration, such as those of Blu-ray, lasts until the next one: the last
///   one before the start is moved there.
/// - Chapters and the date of the file move with the frames. Tags are kept, except those that count what is in the file.
///
/// Files that are not WebM can have pictures that come after later ones, which they need, such as the B-frames of H.264. The copy
/// then has a few pictures from after the end, if the last ones need them. They are marked as [invisible](Packet::is_invisible), but
/// not all players know this mark, and these can show them for a fraction of a second.
///
/// Encrypted frames are copied as they are, so the key is not needed. How long their sound lasts is not known exactly then: the
/// time from one packet to the next tells it, and the end can be wrong if the packets do not all have the same duration.
///
/// The copy still has a little of what is outside of the two times. It must thus not be used to hide something.
///
/// This changes the position of the reader, and which of its tracks are enabled: all of them are copied.
///
/// # Errors
///
/// Fails with [`RemuxError::NothingToCopy`] when there is no frame between the times, with
/// [`ParseError::Encoded`](crate::ParseError::Encoded) when a track is compressed, and
/// when the input or the output fails.
pub fn cut<R: Read + Seek, W: Write + Seek>(
    reader: &mut Reader<R>,
    start_ns: u64,
    end_ns: Option<u64>,
    output: W,
) -> Result<(W, Part), RemuxError> {
    copy_encrypted(reader, |reader| {
        Plan::new(reader, start_ns, end_ns)?.write(reader, output)
    })
}

/// What to copy, once the headers of the blocks are known.
#[derive(Debug)]
pub(super) struct Plan {
    /// Time of the first frame.
    start_ns: u64,
    end_ns: Option<u64>,
    /// Pictures that come before a still part.
    early: Option<EarlyPictures>,
    /// Where to start to read, before the first frame.
    lead: Cursor,
    /// Header of the copy.
    header: SegmentHeader,
    tracks: Vec<TrackPlan>,
    /// Texts from before [`lead`](Self::lead) that are still shown at the start.
    texts: Vec<OwnedFrame>,
}

/// Pictures that the ones of the copy need, from a keyframe to a still part. They are put close together, just before the time that
/// was asked.
#[derive(Debug, Clone, Copy)]
struct EarlyPictures {
    keyframe: Cursor,
    count: u64,
    spacing_ns: u64,
    /// Time of the first picture that keeps its time, or later.
    end_ns: u64,
}

#[derive(Debug)]
enum TrackPlan {
    Video {
        /// Whether to wait for a keyframe.
        is_waiting: bool,
        /// The pictures before this time are not copied, or already were.
        first_ns: u64,
        /// Time of the last picture that was copied. The next ones can need it, so they are not earlier.
        last_ns: u64,
    },
    /// Video whose pictures can come after later ones.
    ReorderedVideo {
        /// Whether to wait for a keyframe.
        is_waiting: bool,
        /// The pictures before this time are not copied, or already were.
        first_ns: u64,
        /// Position in the file after the last picture that is shown before the end. It can need all those before it.
        needed_until: u64,
    },
    Opus {
        delay_ns: u64,
        /// Timestamp of the first packet to copy.
        first_ns: u64,
        clock: SoundClock,
    },
    OtherAudio {
        /// Time between a packet and its sound.
        delay_ns: u64,
        /// What tells the duration of the packets, if it is known.
        #[cfg(feature = "matroska")]
        format: Option<SoundFormat>,
    },
    Text,
}

/// Text of the recording, with its times there.
#[derive(Debug, Clone)]
pub(super) struct LongText {
    track: TrackNumber,
    start_ns: u64,
    end_ns: u64,
    /// Whether the file only tells when it ends with the next one.
    lasts_until_next: bool,
    /// Position in the file after the text.
    position: u64,
    data: Vec<u8>,
    additions: Vec<BlockAddition>,
}

impl Plan {
    pub(super) fn new(reader: &mut AnyReader<'_>, start_ns: u64, end_ns: Option<u64>) -> Result<Self, RemuxError> {
        // The duration in the file has 24 significant bits.
        let is_after = |duration: u64| start_ns > duration.saturating_add(duration >> 23).saturating_add(1_000_000);
        if reader.duration_ns().is_some_and(is_after) {
            return Err(RemuxError::NothingToCopy);
        }
        let mut plan = Self::without_texts(reader, start_ns, end_ns)?;
        let texts = long_texts(reader, &[plan.start_ns], plan.lead.position())?;
        plan.add_texts(&texts);
        Ok(plan)
    }

    /// Does the same as [`new`](Self::new), without the texts from before the start. See [`long_texts`].
    pub(super) fn without_texts(
        reader: &mut AnyReader<'_>,
        start_ns: u64,
        end_ns: Option<u64>,
    ) -> Result<Self, RemuxError> {
        check_tracks(reader)?;
        if end_ns.is_some_and(|end_ns| end_ns <= start_ns) {
            return Err(RemuxError::NothingToCopy);
        }
        // Without a keyframe before the start, everything is kept from the start of the file.
        let keyframe_ns = reader.seek(start_ns)?.filter(|time| *time <= start_ns);
        let keyframe = reader.cursor();
        let early = match keyframe_ns {
            Some(keyframe_ns) if start_ns - keyframe_ns >= MIN_STILL_NS => {
                find_early_pictures(reader, keyframe, start_ns)?
            }
            _ => None,
        };
        let start_ns = match early {
            Some(early) => early.end_ns - early.count * early.spacing_ns,
            None => keyframe_ns.unwrap_or(0),
        };

        // Files are not always sorted, and the sound starts earlier than the video.
        let lead_ns = start_ns.checked_sub(WINDOW_NS);
        let is_found = match lead_ns {
            Some(lead_ns) => reader.seek(lead_ns)?.is_some_and(|time| time <= lead_ns),
            None => false,
        };
        if !is_found {
            reader.rewind();
        }
        let lead = reader.cursor();
        enable_tracks(reader, |_, _| true);
        let needed_until = find_last_pictures(reader, lead, end_ns)?;

        let mut header = reader.header().clone();
        prepare_header(&mut header);
        keep_index_style(&mut header, reader)?;
        move_chapters(&mut header, start_ns, end_ns);
        header.date_utc_ns = header.date_utc_ns.map(|date| date.saturating_add(signed(start_ns)));
        if start_ns > 0 {
            let first = early.map_or((lead, start_ns), |early| (early.keyframe, 0));
            update_sizes(reader, &mut header, first)?;
        }
        let is_waiting = keyframe_ns.is_some() && early.is_none();
        let first_ns = early.map_or(start_ns, |early| early.end_ns);
        let to_plan = |(track, needed_until): (&Track, u64)| match (&track.settings, &track.codec_id) {
            (TrackSettings::Video(_), _) if can_reorder(track) => TrackPlan::ReorderedVideo {
                is_waiting,
                first_ns,
                needed_until,
            },
            (TrackSettings::Video(_), _) => TrackPlan::Video {
                is_waiting,
                first_ns,
                last_ns: 0,
            },
            (TrackSettings::Audio(_), CodecId::Opus) if has_opus_header(track) => TrackPlan::Opus {
                delay_ns: track.codec_delay_ns,
                first_ns: start_ns,
                clock: SoundClock::new(track),
            },
            (TrackSettings::Audio(_), _) => TrackPlan::OtherAudio {
                delay_ns: if header.is_matroska { track.codec_delay_ns } else { 0 },
                #[cfg(feature = "matroska")]
                format: SoundFormat::new(track).filter(|_| header.is_matroska && track.has_plain_frames()),
            },
            (TrackSettings::Text | TrackSettings::Other(_), _) => TrackPlan::Text,
        };
        let mut plan = Self {
            start_ns,
            end_ns,
            early,
            lead,
            tracks: header.tracks.iter().zip(needed_until).map(to_plan).collect(),
            header,
            texts: Vec::new(),
        };
        plan.find_first_sounds(reader)?;
        Ok(plan)
    }

    /// Chooses the first packet of the Opus tracks, and changes their delay accordingly.
    fn find_first_sounds(&mut self, reader: &mut AnyReader<'_>) -> Result<(), RemuxError> {
        /// Search in one track.
        struct Search {
            /// Latest timestamp for the first packet.
            target_ns: u64,
            found_ns: Option<u64>,
            is_done: bool,
        }

        // At the start of the recording, everything is kept.
        if self.start_ns == 0 {
            return Ok(());
        }
        let to_search = |(plan, track): (&TrackPlan, &Track)| match plan {
            TrackPlan::Opus { delay_ns, .. } => {
                let pre_roll_ns = match track.seek_pre_roll_ns {
                    0 => opus::DEFAULT_PRE_ROLL_NS,
                    pre_roll_ns => pre_roll_ns.min(MAX_PRE_ROLL_NS),
                };
                Some(Search {
                    target_ns: self.start_ns.saturating_add(*delay_ns).saturating_sub(pre_roll_ns),
                    found_ns: None,
                    is_done: false,
                })
            }
            _ => None,
        };
        let mut searches: Vec<_> = self.tracks.iter().zip(&self.header.tracks).map(to_search).collect();
        enable_tracks(reader, |_, index| searches[index].is_some());
        reader.set_cursor(self.lead);
        while searches.iter().flatten().any(|search| !search.is_done) {
            let block = match reader.next_block() {
                Ok(Some(block)) => block,
                Ok(None) => break,
                Err(error) => {
                    ignore_damage(error)?;
                    continue;
                }
            };
            if let Some(search) = searches.get_mut(block.track.index()).and_then(Option::as_mut) {
                if search.is_done {
                } else if block.timestamp_ns <= search.target_ns {
                    search.found_ns = Some(block.timestamp_ns);
                } else {
                    // There is no earlier packet if none was found yet: the decoder needs nothing before this one.
                    search.found_ns.get_or_insert(block.timestamp_ns);
                    search.is_done = true;
                }
            }
        }

        for (index, search) in searches.iter().enumerate() {
            let Some(found_ns) = search.as_ref().and_then(|search| search.found_ns) else {
                continue;
            };
            // The sound can also start later than the copy.
            let found_ns = found_ns.min(self.start_ns);
            let more_ns = self.start_ns - found_ns;
            let (Some(TrackPlan::Opus { first_ns, .. }), Some(track)) =
                (self.tracks.get_mut(index), self.header.tracks.get_mut(index))
            else {
                continue;
            };
            let head = track.codec_private.as_deref().and_then(Head::parse);
            if let Some(head) = head.and_then(|head| head.with_more_pre_skip(more_ns)) {
                *first_ns = found_ns;
                track.codec_private = Some(head.into_bytes());
                track.codec_delay_ns = track.codec_delay_ns.saturating_add(more_ns);
            }
        }
        Ok(())
    }

    /// Adds the texts that are still shown at the start, among those of the recording.
    pub(super) fn add_texts(&mut self, texts: &[LongText]) {
        let is_shown = |text: &&LongText| {
            // The others are read again.
            let is_before = text.lasts_until_next || text.position <= self.lead.position();
            is_before && text.start_ns < self.start_ns && text.end_ns > self.start_ns
        };
        let to_frame = |text: &LongText| OwnedFrame {
            track: text.track,
            timestamp_ns: 0,
            duration_ns: Some(text.end_ns.min(self.end_ns.unwrap_or(u64::MAX)) - self.start_ns)
                .filter(|_| !text.lasts_until_next),
            is_keyframe: true,
            discard_padding_ns: None,
            data: text.data.clone(),
            additions: text.additions.clone(),
            is_invisible: false,
        };
        self.texts = texts.iter().filter(is_shown).map(to_frame).collect();
    }

    pub(super) fn write<W: Write + Seek>(
        mut self,
        reader: &mut AnyReader<'_>,
        output: W,
    ) -> Result<(W, Part), RemuxError> {
        let main = self.header.effective_cues_track();
        let limit_ns = limit_ns(self.end_ns);
        let mut output = Output::new(output, self.header.clone())?;
        reader.copy_attachments(output.muxer())?;
        for text in self.texts.drain(..) {
            output.push(text)?;
        }
        if let Some(early) = self.early {
            write_early_pictures(reader, early, main, &mut output)?;
        }
        // Where the recording ends, as far as it was read.
        let mut end_ns = reader.duration_ns().unwrap_or(0).max(self.start_ns);
        enable_tracks(reader, |_, _| true);
        reader.set_cursor(self.lead);
        let is_reordered = self.header.track(main).is_some_and(can_reorder);
        // How many pictures after the end can come before one that is not.
        let mut left = if is_reordered { MAX_REORDERED } else { 0 };
        loop {
            let position = reader.cursor().position();
            let packet = match reader.next_frame() {
                Ok(Some(packet)) => packet,
                Ok(None) => break,
                Err(error) => {
                    ignore_damage(error)?;
                    continue;
                }
            };
            let duration_ns = self.duration_ns(&packet);
            end_ns = end_ns.max(self.end_of(&packet, duration_ns));
            if packet.frame.track == main && packet.frame.timestamp_ns >= limit_ns {
                if left == 0 {
                    break;
                }
                left -= 1;
            }
            if let Some(frame) = self.take(&packet, duration_ns, position) {
                output.push(frame)?;
            }
        }
        let part = Part {
            start_ns: self.start_ns,
            end_ns: self.end_ns.map_or(end_ns, |limit_ns| limit_ns.min(end_ns)),
        };
        let output = output.finish(part.end_ns - part.start_ns)?;
        Ok((output, part))
    }

    /// Returns the duration of a packet of sound, or 0 if it is not known.
    fn duration_ns(&mut self, packet: &Packet<'_>) -> u64 {
        match self.tracks.get_mut(packet.frame.track.index()) {
            Some(TrackPlan::Opus { clock, .. }) => clock.duration_ns(packet.frame.timestamp_ns, packet.frame.data),
            #[cfg(feature = "matroska")]
            Some(TrackPlan::OtherAudio {
                format: Some(format), ..
            }) => format.duration_ns(packet.frame.data).unwrap_or(0),
            _ => 0,
        }
    }

    /// Returns the time at which a packet ends, or starts if its duration is not known.
    fn end_of(&self, packet: &Packet<'_>, duration_ns: u64) -> u64 {
        let start_ns = packet.frame.timestamp_ns;
        match self.tracks.get(packet.frame.track.index()) {
            // Without a duration, this is where the packet starts.
            Some(TrackPlan::OtherAudio { .. }) if duration_ns == 0 && packet.is_invisible => 0,
            Some(TrackPlan::OtherAudio { .. }) if duration_ns == 0 => start_ns,
            Some(TrackPlan::Opus { delay_ns, .. } | TrackPlan::OtherAudio { delay_ns, .. }) => {
                let padding_ns = unsigned(packet.frame.discard_padding_ns.unwrap_or(0));
                start_ns
                    .saturating_add(duration_ns)
                    .saturating_sub(delay_ns.saturating_add(padding_ns))
            }
            _ if packet.is_invisible => 0,
            // A text can last for longer than the picture.
            Some(TrackPlan::Text) => 0,
            _ => start_ns,
        }
    }

    /// Returns a packet as the copy has it, or `None` if it is not between the times. `position` is one from the end of the previous
    /// block to the start of this one.
    fn take(&mut self, packet: &Packet<'_>, packet_ns: u64, position: u64) -> Option<OwnedFrame> {
        let start_ns = self.start_ns;
        let limit_ns = self.end_ns.unwrap_or(u64::MAX);
        let frame = packet.frame;
        let time_ns = frame.timestamp_ns;
        let mut discard_padding_ns = frame.discard_padding_ns;
        let mut duration_ns = None;
        let mut is_invisible = packet.is_invisible;
        let packet_end_ns = time_ns.saturating_add(packet_ns);
        let time_ns = match self.tracks.get_mut(frame.track.index())? {
            TrackPlan::Video {
                is_waiting,
                first_ns,
                last_ns,
            } => {
                let time_ns = time_ns.max(*last_ns);
                *is_waiting &= !frame.is_keyframe || time_ns < *first_ns;
                if *is_waiting || time_ns < *first_ns {
                    return None;
                }
                if time_ns >= limit_ns {
                    // If the time of the next one goes back, it can need this one.
                    *is_waiting = true;
                    return None;
                }
                *last_ns = time_ns;
                time_ns - start_ns
            }
            TrackPlan::ReorderedVideo {
                is_waiting,
                first_ns,
                needed_until,
            } => {
                *is_waiting &= !frame.is_keyframe || time_ns < *first_ns;
                let is_after_end = time_ns >= limit_ns;
                // The pictures before the first one, which come after it, also need those of before.
                if *is_waiting || time_ns < *first_ns || (is_after_end && position >= *needed_until) {
                    return None;
                }
                is_invisible |= is_after_end;
                time_ns - start_ns
            }
            TrackPlan::Opus { delay_ns, first_ns, .. } => {
                let played_ns = time_ns.saturating_sub(*delay_ns);
                if time_ns < *first_ns || played_ns >= limit_ns {
                    return None;
                }
                discard_padding_ns = padding_to(self.end_ns, discard_padding_ns, packet_end_ns, *delay_ns);
                time_ns - *first_ns
            }
            TrackPlan::OtherAudio { delay_ns, .. } => {
                if time_ns < start_ns || time_ns.saturating_sub(*delay_ns) >= limit_ns {
                    return None;
                }
                if packet_ns > 0 {
                    discard_padding_ns = padding_to(self.end_ns, discard_padding_ns, packet_end_ns, *delay_ns);
                }
                time_ns - start_ns
            }
            TrackPlan::Text => {
                let end_ns = packet.duration_ns.map(|duration| time_ns.saturating_add(duration));
                if time_ns >= limit_ns || (time_ns < start_ns && end_ns.map_or(true, |end_ns| end_ns <= start_ns)) {
                    return None;
                }
                let time_ns = time_ns.max(start_ns);
                duration_ns = end_ns.map(|end_ns| end_ns.min(limit_ns).saturating_sub(time_ns));
                time_ns - start_ns
            }
        };
        Some(OwnedFrame {
            track: frame.track,
            timestamp_ns: time_ns,
            duration_ns,
            // Every packet of Opus is one, but a file that says otherwise is not refused.
            is_keyframe: frame.is_keyframe || discard_padding_ns.is_some(),
            discard_padding_ns,
            data: frame.data.to_vec(),
            additions: packet.additions.to_vec(),
            is_invisible,
        })
    }
}

/// Returns the sound to drop at the end of a packet so that it stops at the end of the copy. The other packets keep their padding:
/// there can be some in the middle of a joined file.
fn padding_to(end_ns: Option<u64>, padding_ns: Option<i64>, packet_end_ns: u64, delay_ns: u64) -> Option<i64> {
    let after_ns = end_ns.map(|end_ns| signed(packet_end_ns) - signed(end_ns.saturating_add(delay_ns)));
    after_ns
        .filter(|after_ns| *after_ns > padding_ns.unwrap_or(0).max(0))
        .or(padding_ns)
}

/// Puts the size of the first pictures of the copy in the header, since players use it for their window. The size can change in a
/// recording, whose header has the first one.
///
/// The copy starts with the first keyframe of each video after `first`, which is a position and a time.
fn update_sizes(
    reader: &mut AnyReader<'_>,
    header: &mut SegmentHeader,
    first: (Cursor, u64),
) -> Result<(), RemuxError> {
    let (start, first_ns) = first;
    for (index, track) in header.tracks.iter_mut().enumerate() {
        let TrackSettings::Video(settings) = &track.settings else {
            continue;
        };
        // These would have to change too, and only the one who made the recording knows how.
        let has_shape = settings.display_size.is_some() || settings.cropping != Cropping::default();
        if has_shape || !track.has_plain_frames() {
            continue;
        }
        let old_size = settings.size;
        enable_tracks(reader, |_, other| other == index);
        reader.set_cursor(start);
        let Some((size, codec_private)) = read_keyframe(reader, track, first_ns)?.filter(|(size, _)| *size != old_size)
        else {
            continue;
        };
        // Some headers do not have the size of the pictures from the start, for a reason that is not known here.
        reader.rewind();
        if !read_keyframe(reader, track, 0)?.is_some_and(|(size, _)| size == old_size) {
            continue;
        }
        track.codec_private = codec_private.or_else(|| track.codec_private.take());
        if let TrackSettings::Video(settings) = &mut track.settings {
            settings.size = size;
        }
    }
    Ok(())
}

/// Size of a keyframe, and the codec private data of the track if this has the size.
type PictureFormat = (Dimensions, Option<Vec<u8>>);

/// Returns the size of the next keyframe of a track at or after `first_ns`, and its codec private data if this has the size.
fn read_keyframe(
    reader: &mut AnyReader<'_>,
    track: &Track,
    first_ns: u64,
) -> Result<Option<PictureFormat>, RemuxError> {
    if !matches!(track.codec_id, CodecId::Vp8 | CodecId::Vp9 | CodecId::Av1) {
        return Ok(None);
    }
    loop {
        let block = match reader.next_block() {
            Ok(Some(block)) if !block.is_keyframe || block.timestamp_ns < first_ns => continue,
            Ok(Some(block)) => block,
            Ok(None) => return Ok(None),
            Err(error) => {
                ignore_damage(error)?;
                continue;
            }
        };
        let Some(frame) = block.frames.first() else {
            return Ok(None);
        };
        let data = match reader.read_start(block.track, *frame, usize::MAX) {
            Ok(data) => data,
            Err(error) => {
                ignore_damage(error)?;
                continue;
            }
        };
        return Ok(match track.codec_id {
            CodecId::Vp8 => vp8_size(data).map(|size| (size, None)),
            CodecId::Vp9 => Vp9Config::from_packet(data).map(|config| (config.size(), None)),
            _ => Av1Config::from_packet(data).map(|config| (config.size(), Some(config.codec_private().to_vec()))),
        });
    }
}

/// Finds the pictures from a keyframe to `start_ns`, if there is a long still part between them and this time.
///
/// Returns `None` when there is none, or when these pictures cannot be put together: there are too many, or several videos.
fn find_early_pictures(
    reader: &mut AnyReader<'_>,
    keyframe: Cursor,
    start_ns: u64,
) -> Result<Option<EarlyPictures>, RemuxError> {
    let header = reader.header();
    let main = header.effective_cues_track();
    let is_video = header.track(main).is_some_and(Track::is_video);
    let is_reordered = header.track(main).is_some_and(can_reorder);
    if !is_video || header.tracks.iter().filter(|track| track.is_video()).count() > 1 {
        return Ok(None);
    }
    enable_tracks(reader, |_, index| index == main.index());
    reader.set_cursor(keyframe);
    let mut count = 0;
    let mut last_ns = 0;
    // Those after the start can come before one that is not.
    let mut left = if is_reordered { MAX_REORDERED } else { 0 };
    loop {
        match reader.next_block() {
            Ok(Some(block)) if block.timestamp_ns < start_ns => {
                count += block.frames.len() as u64;
                let is_too_late = start_ns - block.timestamp_ns < MIN_STILL_NS;
                // When the times go back, they do not tell which pictures come before the start.
                if is_too_late || count > MAX_LEAD_PICTURES || block.timestamp_ns < last_ns {
                    return Ok(None);
                }
                last_ns = block.timestamp_ns;
            }
            Ok(Some(block)) if left > 0 => {
                left -= 1;
                last_ns = last_ns.max(block.timestamp_ns);
            }
            Ok(_) => break,
            Err(error) => ignore_damage(error)?,
        }
    }
    // Whole milliseconds, like the times of nearly all the files, so that the next pictures keep theirs.
    let spacing_ns = LEAD_SPACING_NS.min(MAX_LEAD_NS / MS / count.max(1) * MS);
    Ok(Some(EarlyPictures {
        keyframe,
        count,
        spacing_ns,
        end_ns: start_ns,
    })
    .filter(|_| count > 0))
}

fn write_early_pictures<W: Write + Seek>(
    reader: &mut AnyReader<'_>,
    early: EarlyPictures,
    main: TrackNumber,
    output: &mut Output<W>,
) -> Result<(), RemuxError> {
    enable_tracks(reader, |_, index| index == main.index());
    reader.set_cursor(early.keyframe);
    let mut index = 0;
    while index < early.count {
        match reader.next_frame() {
            Ok(Some(packet)) if packet.frame.timestamp_ns < early.end_ns => {
                output.push(OwnedFrame {
                    track: main,
                    timestamp_ns: index * early.spacing_ns,
                    duration_ns: None,
                    is_keyframe: packet.frame.is_keyframe,
                    discard_padding_ns: packet.frame.discard_padding_ns,
                    data: packet.frame.data.to_vec(),
                    additions: packet.additions.to_vec(),
                    is_invisible: packet.is_invisible,
                })?;
                index += 1;
            }
            Ok(_) => break,
            Err(error) => ignore_damage(error)?,
        }
    }
    Ok(())
}

/// Returns the position after the last picture before `end_ns` of each video whose pictures can come after later ones. The pictures
/// from `start` to there are needed, even when they are shown after the end.
fn find_last_pictures(reader: &mut AnyReader<'_>, start: Cursor, end_ns: Option<u64>) -> Result<Vec<u64>, RemuxError> {
    let is_reordered: Vec<_> = reader.header().tracks.iter().map(can_reorder).collect();
    let mut positions = vec![0; is_reordered.len()];
    let Some(end_ns) = end_ns.filter(|_| is_reordered.contains(&true)) else {
        return Ok(positions);
    };
    enable_tracks(reader, |_, index| is_reordered[index]);
    // How many pictures after the end each track can still have before one that is not.
    let to_left = |is_reordered: &bool| if *is_reordered { MAX_REORDERED } else { 0 };
    let mut left: Vec<_> = is_reordered.iter().map(to_left).collect();
    reader.set_cursor(start);
    while left.iter().any(|left| *left > 0) {
        match reader.next_block() {
            Ok(Some(block)) if block.timestamp_ns < end_ns => {
                positions[block.track.index()] = reader.cursor().position();
            }
            Ok(Some(block)) => left[block.track.index()] = left[block.track.index()].saturating_sub(1),
            Ok(None) => break,
            Err(error) => ignore_damage(error)?,
        }
    }
    enable_tracks(reader, |_, _| true);
    Ok(positions)
}

/// Time after which there is nothing to copy, although the frames are not exactly in order.
fn limit_ns(end_ns: Option<u64>) -> u64 {
    end_ns.map_or(u64::MAX, |end_ns| end_ns.saturating_add(WINDOW_NS))
}

fn has_opus_header(track: &Track) -> bool {
    track.codec_private.as_deref().and_then(Head::parse).is_some()
}

/// Reads the texts that are shown at one of `times_ns`, from the start of the file to a position in it. Those that last until the next
/// one are read further, since the last one before each time is needed.
pub(super) fn long_texts(reader: &mut AnyReader<'_>, times_ns: &[u64], stop: u64) -> Result<Vec<LongText>, RemuxError> {
    let mut texts = Vec::new();
    let tracks = &reader.header().tracks;
    if !tracks.iter().any(Track::is_extra) {
        return Ok(texts);
    }
    let lasting: Vec<_> = tracks.iter().map(Track::lasts_until_next).collect();
    let mut last_texts: Vec<Option<LongText>> = vec![None; tracks.len()];
    let is_shown = |start_ns: u64, end_ns: u64| times_ns.iter().any(|time| *time > start_ns && *time < end_ns);
    let last_time_ns = times_ns.iter().copied().max().unwrap_or(0);
    enable_tracks(reader, |header, index| header.tracks[index].is_extra());
    reader.rewind();
    let mut is_past_stop = false;
    loop {
        if !is_past_stop && reader.cursor().position() >= stop {
            if !lasting.contains(&true) {
                break;
            }
            is_past_stop = true;
            enable_tracks(reader, |_, index| lasting[index]);
        }
        let mut text = match reader.next_frame() {
            Ok(Some(packet)) => {
                let frame = packet.frame;
                let start_ns = frame.timestamp_ns;
                let lasts_until_next = packet.duration_ns.is_none() && lasting[frame.track.index()];
                if is_past_stop && start_ns > last_time_ns.saturating_add(WINDOW_NS) {
                    break;
                }
                if let Some(mut text) = last_texts[frame.track.index()].take() {
                    text.end_ns = start_ns;
                    if is_shown(text.start_ns, start_ns) {
                        texts.push(text);
                    }
                }
                let end_ns = match packet.duration_ns {
                    _ if lasts_until_next => u64::MAX,
                    duration_ns => start_ns.saturating_add(duration_ns.unwrap_or(0)),
                };
                if !is_shown(start_ns, end_ns) || (is_past_stop && !lasts_until_next) {
                    continue;
                }
                LongText {
                    track: frame.track,
                    start_ns,
                    end_ns,
                    lasts_until_next,
                    position: 0,
                    data: frame.data.to_vec(),
                    additions: packet.additions.to_vec(),
                }
            }
            Ok(None) => break,
            Err(error) => {
                ignore_damage(error)?;
                continue;
            }
        };
        text.position = reader.cursor().position();
        if text.lasts_until_next {
            let index = text.track.index();
            last_texts[index] = Some(text);
        } else {
            texts.push(text);
        }
    }
    texts.extend(last_texts.into_iter().flatten());
    Ok(texts)
}

/// Keeps the chapters between two times, and moves them.
fn move_chapters(header: &mut SegmentHeader, start_ns: u64, end_ns: Option<u64>) {
    let limit_ns = end_ns.unwrap_or(u64::MAX);
    let mut lists = header.take_chapter_lists();
    for list in &mut lists {
        let chapters = mem::take(&mut list.chapters);
        list.chapters = clip(chapters, list.edition.is_ordered, start_ns..limit_ns, u64::MAX);
    }
    header.set_chapter_lists(lists);

    let mut uids = BTreeSet::new();
    header.for_each_chapter(|chapter| uids.extend(chapter.uid));
    let editions: BTreeSet<_> = header.chapter_lists().filter_map(|(edition, _)| edition.uid).collect();
    let is_kept = |target: &TagTarget| match target {
        TagTarget::Chapter(uid) => uids.contains(uid),
        TagTarget::Edition(uid) => editions.contains(uid),
        TagTarget::Track(_) | TagTarget::Attachment(_) => true,
    };
    let tags = retarget(header.tags.iter().cloned(), |target| Some(target).filter(is_kept));
    header.tags = tags;
}

/// Keeps the chapters of a part, with their times in it. Without an end, a chapter ends where the next one starts, or else at
/// `last_end_ns`.
///
/// The chapters of an ordered list stay in their order. Those of other files are left out: the file with the first part would play
/// them, and so would the next ones.
fn clip(mut chapters: Vec<Chapter>, is_ordered: bool, part: Range<u64>, last_end_ns: u64) -> Vec<Chapter> {
    if !is_ordered {
        chapters.sort_by_key(|chapter| chapter.start_ns);
    }
    let starts: Vec<_> = chapters.iter().map(|chapter| chapter.start_ns).collect();
    let next_starts = starts.iter().skip(1).copied().filter(|_| !is_ordered);
    let next_starts = next_starts.chain(iter::repeat(last_end_ns));
    let clip_chapter = |(mut chapter, next_ns): (Chapter, u64)| {
        let real_end_ns = chapter.end_ns.unwrap_or(next_ns);
        let is_shown = chapter.start_ns < part.end && (chapter.start_ns >= part.start || real_end_ns > part.start);
        if !is_shown || chapter.is_linked() {
            return None;
        }
        chapter.chapters = clip(mem::take(&mut chapter.chapters), is_ordered, part.clone(), real_end_ns);
        chapter.start_ns = chapter.start_ns.saturating_sub(part.start);
        let end_ns = chapter.end_ns;
        chapter.end_ns = end_ns.map(|end_ns| end_ns.min(part.end).saturating_sub(part.start));
        Some(chapter)
    };
    chapters.into_iter().zip(next_starts).filter_map(clip_chapter).collect()
}
