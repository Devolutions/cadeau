//! Reads a `moov`: the description of the tracks, and the position of their samples.

use std::io::{Read, Seek};

use super::fragments::{read_defaults, FragmentDefaults};
use super::source::{Element, Source};
use super::{Grouping, Movie, ParseError, Pushed, RecordedTrack, Result, Rules, TrackSamples};
use crate::boxes::{kind, FourCc};
use crate::codec::{entry_opus_head, reset_data_reference, Codec, ENTRY_HEADER_LEN, OPUS_FORMAT};
use crate::event;
use crate::file::Edit;
use crate::index::NewSample;
use crate::movie::{rescale, Display, TrackHeader, TrackKind};
use crate::opus;
use crate::tags::{NAME_SPACE, OLD_HANDLER, OLD_NAMES, TEXT};

/// Limit on the size of the sample entries, all together.
const MAX_DESCRIPTIONS_LEN: u64 = 16 * 1024 * 1024;

/// Limit on the number of entries of an edit list.
const MAX_EDITS: u32 = 1 << 16;

/// Reads the first video track of a `moov` whose codec is supported, and the first sound that is supported.
///
/// A sound that cannot be read is ignored.
pub(super) fn read_movie<R: Read + Seek>(source: &mut Source<R>, parent: Element) -> Result<Movie> {
    let mut video = None;
    let mut audio = None;
    let mut events = None;
    let mut tags = Tags::default();
    let mut movie_timescale = 0;
    let mut date = 0;
    let mut extension = None;
    let mut unsupported = None;
    source.for_each_child(parent.start, parent.end, |source, element| {
        match element.kind {
            kind::MVHD => {
                movie_timescale = read_timescale(source, element).unwrap_or(0);
                date = read_date(source, element).unwrap_or(0);
            }
            kind::TRAK => match read_track(
                source,
                element,
                movie_timescale,
                [video.is_none(), audio.is_none(), events.is_none()],
            )? {
                Track::Video(codec, track) => video = Some((codec, *track)),
                Track::Audio(track) => audio = Some(*track),
                Track::Events(track) => events = Some(*track),
                Track::Unsupported(error) => unsupported = Some(error),
                Track::Other => {}
            },
            kind::MVEX => extension = Some(element),
            kind::META | kind::UDTA => ignore_damage(read_tags(source, element, &mut tags))?,
            _ => {}
        }
        Ok(())
    })?;
    let (codec, video) = video
        .ok_or_else(|| unsupported.unwrap_or_else(|| ParseError::invalid(parent.offset, "there is no video track")))?;
    // The other tracks are optional, and must have their own numbers.
    let audio = audio.filter(|audio: &RecordedTrack| audio.samples.id != video.samples.id);
    let events = events.filter(|events: &RecordedTrack| {
        events.samples.id != video.samples.id
            && audio
                .as_ref()
                .map_or(true, |audio| audio.samples.id != events.samples.id)
    });
    let mut movie = Movie {
        codec,
        video,
        audio,
        events,
        tags: tags.merge(),
        date,
    };
    if let Some(element) = extension {
        for track in movie.tracks_mut() {
            track.samples.defaults = Some(FragmentDefaults::NONE);
        }
        read_defaults(source, element, &mut movie)?;
    }
    Ok(movie)
}

enum Track {
    Video(Codec, Box<RecordedTrack>),
    Audio(Box<RecordedTrack>),
    Events(Box<RecordedTrack>),
    /// Video track that cannot be read.
    Unsupported(ParseError),
    Other,
}

fn required(element: Option<Element>, parent: Element) -> Result<Element> {
    element.ok_or_else(|| ParseError::invalid(parent.offset, "a required box is missing"))
}

/// Reads a track, if it is of a kind that is needed: the video, the sound, then the events.
fn read_track<R: Read + Seek>(
    source: &mut Source<R>,
    track: Element,
    movie_timescale: u32,
    [needs_video, needs_audio, needs_events]: [bool; 3],
) -> Result<Track> {
    let [media] = source.find_children(track, [kind::MDIA])?;
    let media = required(media, track)?;
    let [handler] = source.find_children(media, [kind::HDLR])?;
    let handler = required(handler, media)?;
    handler.check_len(12)?;
    let expected = match &source.read_array(handler.start + 8)? {
        b"vide" if needs_video => return read_supported_track(source, track, media, movie_timescale, Expected::Video),
        b"soun" if needs_audio => Expected::Audio,
        b"sbtl" | b"text" if needs_events && has_event_name(source, handler)? => Expected::Events,
        _ => return Ok(Track::Other),
    };
    // The video is still good without the other tracks.
    match read_supported_track(source, track, media, movie_timescale, expected) {
        Err(error) if !matches!(error, ParseError::Io(_)) => Ok(Track::Other),
        result => result,
    }
}

/// Tells subtitles from events, which have the same format.
fn has_event_name<R: Read + Seek>(source: &mut Source<R>, handler: Element) -> Result<bool> {
    const NAME_OFFSET: u64 = 24;
    const MAX_LEN: u64 = 32;
    if !(NAME_OFFSET..=NAME_OFFSET + MAX_LEN).contains(&handler.len()) {
        return Ok(false);
    }
    let mut name = Vec::new();
    source.read_to(handler.start + NAME_OFFSET, handler.len() - NAME_OFFSET, &mut name)?;
    Ok(name.strip_suffix(b"\0").unwrap_or(&name) == event::TRACK_NAME)
}

/// Kind of a track that is being read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Expected {
    Video,
    Audio,
    Events,
}

fn read_supported_track<R: Read + Seek>(
    source: &mut Source<R>,
    track: Element,
    media: Element,
    movie_timescale: u32,
    expected: Expected,
) -> Result<Track> {
    let [header, edits] = source.find_children(track, [kind::TKHD, kind::EDTS])?;
    let [media_header, information] = source.find_children(media, [kind::MDHD, kind::MINF])?;
    let (id, display) = read_track_header(source, required(header, track)?)?;
    let timescale = read_timescale(source, required(media_header, media)?)?;
    let information = required(information, media)?;
    let [table] = source.find_children(information, [kind::STBL])?;
    let table = required(table, information)?;
    let [descriptions] = source.find_children(table, [kind::STSD])?;
    let descriptions = required(descriptions, table)?;
    let (kind, descriptions, delay) = match expected {
        Expected::Video => match read_descriptions(source, descriptions) {
            Err(error @ ParseError::Io(_)) => return Err(error),
            Err(error) => return Ok(Track::Unsupported(error)),
            Ok((codec, entries)) => (TrackKind::Video(codec), entries, 0),
        },
        Expected::Audio => {
            let entry = read_only_description(source, descriptions, OPUS_FORMAT)?;
            let delay = entry.as_ref().and_then(|entry| Some(entry_opus_head(entry)?.pre_skip));
            match (entry, delay) {
                (Some(entry), Some(delay)) if timescale == opus::TIMESCALE => {
                    (TrackKind::Audio, vec![entry], delay.into())
                }
                _ => return Ok(Track::Other),
            }
        }
        Expected::Events => match read_only_description(source, descriptions, event::TEXT_FORMAT)? {
            Some(entry) => (TrackKind::Events, vec![entry], 0),
            None => return Ok(Track::Other),
        },
    };
    let shift = match edits {
        Some(edits) => match read_edits(source, edits) {
            Err(error @ ParseError::Io(_)) => return Err(error),
            edits => {
                let shift = shift_of(&edits.unwrap_or_default(), movie_timescale, timescale);
                shift.map_or(0, |shift| shift.saturating_add(delay.into()))
            }
        },
        None => 0,
    };

    let mut samples = TrackSamples::new(id, descriptions.len(), Rules::Recording, None);
    read_samples(source, table, &mut samples)?;
    let track = Box::new(RecordedTrack {
        header: TrackHeader {
            kind,
            timescale,
            display,
            descriptions,
            start: 0,
            delay,
        },
        samples,
        shift,
    });
    Ok(match kind {
        TrackKind::Video(codec) => Track::Video(codec, track),
        TrackKind::Audio => Track::Audio(track),
        TrackKind::Events => Track::Events(track),
    })
}

/// Returns the sample entry of a track, if there is only one, and if it has the expected type.
fn read_only_description<R: Read + Seek>(
    source: &mut Source<R>,
    element: Element,
    format: FourCc,
) -> Result<Option<Vec<u8>>> {
    // The boxes in the entries of a sound or of a text are small.
    const MAX_ENTRY_LEN: u64 = 64 * 1024;
    element.check_len(8)?;
    let mut entries = Vec::new();
    source.for_each_child(element.start + 8, element.end, |_, child| {
        entries.push(child);
        Ok(())
    })?;
    let [entry] = entries[..] else {
        return Ok(None);
    };
    if entry.kind != format || entry.start != entry.offset + 8 || !(8..=MAX_ENTRY_LEN).contains(&entry.len()) {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    source.read_to(entry.offset, entry.end - entry.offset, &mut bytes)?;
    let len = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
    bytes[..4].copy_from_slice(&len.to_be_bytes());
    reset_data_reference(&mut bytes);
    Ok(Some(bytes))
}

/// Forgets an error in what is not needed, except those of the input.
fn ignore_damage(result: Result<()>) -> Result<()> {
    result.or_else(|error| match error {
        ParseError::Io(_) => Err(error),
        _ => Ok(()),
    })
}

/// Names and values.
#[derive(Debug, Default)]
pub(crate) struct Tags {
    tags: Vec<(String, String)>,
    /// Those of the older form.
    old: Vec<(String, String)>,
}

impl Tags {
    /// Returns all of them. Those of the older form are the last ones, without those that both forms have.
    pub(crate) fn merge(self) -> Vec<(String, String)> {
        let Self { mut tags, old } = self;
        for (name, value) in old {
            if !tags.iter().any(|(other, _)| other.eq_ignore_ascii_case(&name)) {
                tags.push((name, value));
            }
        }
        tags
    }
}

/// Reads the tags of a `meta`, or of a `udta` that has one.
pub(crate) fn read_tags<R: Read + Seek>(source: &mut Source<R>, element: Element, tags: &mut Tags) -> Result<()> {
    let meta = match element.kind {
        kind::UDTA => source.find_children(element, [kind::META])?[0],
        _ => Some(element),
    };
    let Some(mut meta) = meta.filter(|meta| meta.len() >= 8) else {
        return Ok(());
    };
    // QuickTime has no version there.
    if source.read_array(meta.start + 4)? != kind::HDLR {
        meta.start += 4;
    }
    let [handler, names, values] = source.find_children(meta, [kind::HDLR, kind::KEYS, kind::ILST])?;
    let (Some(handler), Some(values)) = (handler, values) else {
        return Ok(());
    };
    handler.check_len(12)?;
    match source.read_array(handler.start + 8)? {
        // Only the first box of each form counts.
        NAME_SPACE if tags.tags.is_empty() => {
            // Each name is used once, so that the result is not larger than the file.
            let mut names = read_tag_names(source, required(names, meta)?)?;
            read_tag_values(source, values, &mut tags.tags, |kind| {
                let position = usize::try_from(u32::from_be_bytes(kind)).ok()?.checked_sub(1)?;
                names.get_mut(position)?.take()
            })
        }
        OLD_HANDLER if tags.old.is_empty() => {
            let mut names = OLD_NAMES.to_vec();
            read_tag_values(source, values, &mut tags.old, |kind| {
                let position = names.iter().position(|(_, other)| *other == kind)?;
                Some(names.remove(position).0.to_owned())
            })
        }
        _ => Ok(()),
    }
}

/// Reads the names in a `keys` box. Those that are not valid are there too, since the others are found by their position.
fn read_tag_names<R: Read + Seek>(source: &mut Source<R>, element: Element) -> Result<Vec<Option<String>>> {
    element.check_len(8)?;
    let mut names = Vec::new();
    source.for_each_child(element.start + 8, element.end, |source, child| {
        let name = read_text(source, child.start, child.end)?;
        names.push(name.filter(|name| child.kind == NAME_SPACE && !name.is_empty()));
        Ok(())
    })?;
    Ok(names)
}

/// Reads the texts of an `ilst`, whose names come from the types of the boxes.
fn read_tag_values<R: Read + Seek>(
    source: &mut Source<R>,
    values: Element,
    tags: &mut Vec<(String, String)>,
    mut find_name: impl FnMut(FourCc) -> Option<String>,
) -> Result<()> {
    source.for_each_child(values.start, values.end, |source, item| {
        let [data] = source.find_children(item, [kind::DATA])?;
        if let Some(data) = data.filter(|data| data.len() >= 8) {
            if source.read_u32(data.start)? == TEXT {
                let value = read_text(source, data.start + 8, data.end)?;
                if let (Some(value), Some(name)) = (value, find_name(item.kind)) {
                    tags.push((name, value));
                }
            }
        }
        Ok(())
    })
}

/// Returns `None` if the text is not in UTF-8.
fn read_text<R: Read + Seek>(source: &mut Source<R>, start: u64, end: u64) -> Result<Option<String>> {
    let mut bytes = Vec::new();
    source.read_to(start, end - start, &mut bytes)?;
    Ok(String::from_utf8(bytes).ok())
}

/// Reads an `edts`.
pub(crate) fn read_edits<R: Read + Seek>(source: &mut Source<R>, edits: Element) -> Result<Vec<Edit>> {
    let [Some(list)] = source.find_children(edits, [kind::ELST])? else {
        return Ok(Vec::new());
    };
    let is_large = source.read_version(list)?.0 == 1;
    list.check_len(8)?;
    let entry_len = if is_large { 20 } else { 12 };
    let count = u64::from(source.read_u32(list.start + 4)?.min(MAX_EDITS)).min((list.len() - 8) / entry_len);
    let mut edits = Vec::new();
    for number in 0..count {
        let offset = list.start + 8 + number * entry_len;
        // The time is signed.
        let (duration, media_time) = if is_large {
            let time = source.read_u64(offset + 8)?;
            (source.read_u64(offset)?, i64::from_be_bytes(time.to_be_bytes()))
        } else {
            let time = source.read_u32(offset + 4)?;
            let time = i32::from_be_bytes(time.to_be_bytes());
            (source.read_u32(offset)?.into(), time.into())
        };
        edits.push(Edit {
            duration,
            media_time: media_time.try_into().ok(),
            rate: source.read_u32(offset + entry_len - 4)?,
        });
    }
    Ok(edits)
}

/// Returns how much later an edit list plays the samples than their times, in units of the track.
///
/// Only the first part that has samples counts. Without any, this returns `None`.
pub(crate) fn shift_of(edits: &[Edit], movie_timescale: u32, timescale: u32) -> Option<i64> {
    let mut gap = 0u64;
    for edit in edits {
        if let Some(media_time) = edit.media_time {
            let gap = match movie_timescale {
                0 => 0,
                _ => i64::try_from(rescale(gap, movie_timescale, timescale)).unwrap_or(i64::MAX),
            };
            return Some(gap.saturating_sub(i64::try_from(media_time).unwrap_or(i64::MAX)));
        }
        gap = gap.saturating_add(edit.duration);
    }
    None
}

/// Returns the number of the track, and how to show it.
fn read_track_header<R: Read + Seek>(source: &mut Source<R>, element: Element) -> Result<(u32, Display)> {
    let id_offset = if source.read_version(element)?.0 == 1 { 20 } else { 12 };
    let duration_len = if id_offset == 20 { 8 } else { 4 };
    // The number is followed by a reserved field, the duration, and 16 bytes that are not read.
    let matrix_offset = id_offset + 8 + duration_len + 16;
    element.check_len(matrix_offset + 44)?;
    let track_id = source.read_u32(element.start + id_offset)?;
    let mut matrix = [0; 9];
    let mut offset = element.start + matrix_offset;
    for value in &mut matrix {
        *value = source.read_u32(offset)?;
        offset += 4;
    }
    let display = Display {
        matrix,
        width: source.read_u32(offset)?,
        height: source.read_u32(offset + 4)?,
    };
    Ok((track_id, display))
}

/// Returns when the file was made, in seconds since 1904, or zero.
fn read_date<R: Read + Seek>(source: &mut Source<R>, element: Element) -> Result<u64> {
    let is_large = source.read_version(element)?.0 == 1;
    element.check_len(if is_large { 12 } else { 8 })?;
    if is_large {
        source.read_u64(element.start + 4)
    } else {
        source.read_u32(element.start + 4).map(u64::from)
    }
}

fn read_timescale<R: Read + Seek>(source: &mut Source<R>, element: Element) -> Result<u32> {
    let offset = if source.read_version(element)?.0 == 1 { 20 } else { 12 };
    element.check_len(offset + 4)?;
    match source.read_u32(element.start + offset)? {
        0 => Err(ParseError::invalid(element.offset, "the time scale is zero")),
        timescale => Ok(timescale),
    }
}

/// Returns the sample entries, which must all have the same codec.
fn read_descriptions<R: Read + Seek>(source: &mut Source<R>, element: Element) -> Result<(Codec, Vec<Vec<u8>>)> {
    if element.len() > MAX_DESCRIPTIONS_LEN {
        return Err(ParseError::invalid(element.offset, "the sample entries are too large"));
    }
    element.check_len(8)?;
    let mut codec = None;
    let mut entries = Vec::new();
    source.for_each_child(element.start + 8, element.end, |source, child| {
        let entry_codec = Codec::from_format(child.kind)
            .ok_or_else(|| ParseError::invalid(child.offset, "the codec is not supported"))?;
        if *codec.get_or_insert(entry_codec) != entry_codec {
            return Err(ParseError::invalid(child.offset, "the track has several codecs"));
        }
        let mut entry = Vec::new();
        source.read_to(child.offset, child.end - child.offset, &mut entry)?;
        // The size must be in its short form, since what reads entries does not expect the other one.
        if entry.len() < ENTRY_HEADER_LEN || child.start != child.offset + 8 {
            return Err(ParseError::invalid(child.offset, "a sample entry is invalid"));
        }
        let len = u32::try_from(entry.len()).unwrap_or(u32::MAX);
        entry[..4].copy_from_slice(&len.to_be_bytes());
        reset_data_reference(&mut entry);
        entries.push(entry);
        Ok(())
    })?;
    let codec = codec.ok_or_else(|| ParseError::invalid(element.offset, "there is no sample entry"))?;
    Ok((codec, entries))
}

/// Reads the sample tables. They are empty when the samples are in fragments.
pub(crate) fn read_samples<R: Read + Seek>(
    source: &mut Source<R>,
    table: Element,
    track: &mut TrackSamples,
) -> Result<()> {
    const KINDS: [FourCc; 9] = [
        kind::STTS,
        kind::STSS,
        kind::STSC,
        kind::STSZ,
        kind::STZ2,
        kind::STCO,
        kind::CO64,
        kind::CTTS,
        kind::SDTP,
    ];
    let [durations, keyframes, chunk_runs, sizes, small_sizes, offsets, large_offsets, composition, dependencies] =
        source.find_children(table, KINDS)?;

    let mut sizes = match (sizes, small_sizes) {
        (None, Some(element)) => read_small_sizes(source, element)?,
        (element, _) => read_sizes(source, required(element, table)?)?,
    };
    track.read_groups(source, table, 0, false)?;
    if sizes.is_empty() {
        return Ok(());
    }
    track.first_time = Some(0);
    let mut durations = Runs::new(match durations {
        // Samples without a duration are not worth an error.
        None if track.rules == Rules::Any => Vec::new(),
        element => source.read_table::<2>(required(element, table)?, 4)?,
    });
    let mut composition = Runs::new(match composition {
        Some(element) => source.read_table::<2>(element, 4)?,
        None => Vec::new(),
    });
    let mut keyframes = match keyframes {
        Some(element) => Some(source.read_table::<1>(element, 4)?.into_iter().peekable()),
        None => None,
    };
    let mut dependencies = match dependencies {
        Some(element) if track.rules == Rules::Any => {
            let mut bytes = Vec::new();
            element.check_len(4)?;
            source.read_to(element.start + 4, element.len() - 4, &mut bytes)?;
            bytes
        }
        _ => Vec::new(),
    }
    .into_iter();
    let chunk_runs = source.read_table::<3>(required(chunk_runs, table)?, 4)?;
    let chunk_offsets = read_chunk_offsets(source, table, offsets, large_offsets)?;

    // The samples of a sound without compression all have the same size, and one unit of time.
    let grouping = track
        .grouping
        .filter(|_| sizes.is_constant() && durations.is_constant(1));
    let mut number = 0u32;
    let mut chunk_runs = chunk_runs.into_iter().peekable();
    let mut chunk_run = [0, 0, 1];
    for (chunk_number, chunk_offset) in (1u32..).zip(chunk_offsets) {
        while let Some(run) = chunk_runs.next_if(|[first, ..]| *first <= chunk_number) {
            chunk_run = run;
        }
        let [_, sample_count, description] = chunk_run;
        let description = track.check_description(description, table.offset)?;
        track.index.push_chunk(chunk_offset, description);
        let mut offset = chunk_offset;
        if let Some(grouping) = grouping {
            let sample_count = sizes.take(sample_count);
            if push_groups(source, track, grouping, offset, sample_count)? == Pushed::OutOfFile {
                return Ok(());
            }
            if sizes.is_empty() {
                return Ok(());
            }
            continue;
        }
        for _ in 0..sample_count {
            let Some(len) = sizes.next() else {
                return Ok(());
            };
            number += 1;
            let is_keyframe = keyframes.as_mut().map_or(true, |numbers| {
                while numbers.next_if(|[other]| *other < number).is_some() {}
                numbers.peek() == Some(&[number])
            });
            let sample = NewSample {
                len,
                duration: durations.next(),
                composition_offset: signed(composition.next()),
                is_keyframe,
                dependencies: dependencies.next().unwrap_or(0),
            };
            if track.push_sample(source, offset, sample)? == Pushed::OutOfFile {
                return Ok(());
            }
            offset += u64::from(len);
        }
    }
    Ok(())
}

/// Reads the bits of an integer as signed.
pub(super) fn signed(value: u32) -> i32 {
    i32::from_be_bytes(value.to_be_bytes())
}

/// Adds the samples of a chunk of sound without compression, as packets of about 20 ms.
pub(super) fn push_groups<R>(
    source: &mut Source<R>,
    track: &mut TrackSamples,
    grouping: Grouping,
    mut offset: u64,
    sample_count: u32,
) -> Result<Pushed> {
    const PACKET_SAMPLES: u32 = 1024;
    let Grouping { unit_len, unit_samples } = grouping;
    track.is_grouped = true;
    let units_per_packet = (PACKET_SAMPLES / unit_samples).max(1);
    let mut units = sample_count / unit_samples;
    while units > 0 {
        let count = units.min(units_per_packet);
        // A larger one is not in the file.
        let len = count.saturating_mul(unit_len);
        let sample = NewSample {
            len,
            duration: count * unit_samples,
            is_keyframe: true,
            ..NewSample::default()
        };
        if track.push_sample(source, offset, sample)? == Pushed::OutOfFile {
            return Ok(Pushed::OutOfFile);
        }
        offset += u64::from(len);
        units -= count;
    }
    Ok(Pushed::Added)
}

/// Reads where the chunks are.
fn read_chunk_offsets<R: Read + Seek>(
    source: &mut Source<R>,
    table: Element,
    offsets: Option<Element>,
    large_offsets: Option<Element>,
) -> Result<Vec<u64>> {
    if let Some(element) = offsets {
        let entries = source.read_table::<1>(element, 4)?;
        return Ok(entries.into_iter().map(|[offset]| offset.into()).collect());
    }
    let element = required(large_offsets, table)?;
    let entries = source.read_table::<2>(element, 4)?;
    let offsets = entries
        .into_iter()
        .map(|[high, low]| u64::from(high) << 32 | u64::from(low));
    Ok(offsets.collect())
}

/// The values of a table whose entries have a number of samples and their value.
struct Runs {
    entries: Vec<[u32; 2]>,
    position: usize,
    /// Samples of the current entry that were returned.
    used: u32,
}

impl Runs {
    fn new(entries: Vec<[u32; 2]>) -> Self {
        Self {
            entries,
            position: 0,
            used: 0,
        }
    }

    /// Returns the value of the next sample, or 0 after the end of the table.
    fn next(&mut self) -> u32 {
        while let Some([count, value]) = self.entries.get(self.position) {
            if self.used < *count {
                self.used += 1;
                return *value;
            }
            self.position += 1;
            self.used = 0;
        }
        0
    }

    fn is_constant(&self, value: u32) -> bool {
        self.entries.iter().all(|[_, other]| *other == value)
    }
}

/// Sizes of the samples.
enum Sizes {
    Same { len: u32, count: u32 },
    Each(std::vec::IntoIter<u32>),
}

impl Sizes {
    fn is_empty(&self) -> bool {
        match self {
            Self::Same { count, .. } => *count == 0,
            Self::Each(sizes) => sizes.len() == 0,
        }
    }

    fn is_constant(&self) -> bool {
        matches!(self, Self::Same { .. })
    }

    fn next(&mut self) -> Option<u32> {
        match self {
            Self::Same { len, count } => {
                *count = count.checked_sub(1)?;
                Some(*len)
            }
            Self::Each(sizes) => sizes.next(),
        }
    }

    /// Removes samples of the same size. Returns how many there were, up to `count`.
    fn take(&mut self, count: u32) -> u32 {
        match self {
            Self::Same { count: left, .. } => {
                let taken = count.min(*left);
                *left -= taken;
                taken
            }
            Self::Each(_) => 0,
        }
    }
}

fn read_sizes<R: Read + Seek>(source: &mut Source<R>, element: Element) -> Result<Sizes> {
    element.check_len(12)?;
    let len = source.read_u32(element.start + 4)?;
    let count = source.read_u32(element.start + 8)?;
    if len != 0 {
        return Ok(Sizes::Same { len, count });
    }
    let entries = source.read_entries::<1>(element, 12, count)?;
    let sizes: Vec<_> = entries.into_iter().map(|[size]| size).collect();
    Ok(Sizes::Each(sizes.into_iter()))
}

/// Reads an `stz2`, whose sizes have 4, 8 or 16 bits.
fn read_small_sizes<R: Read + Seek>(source: &mut Source<R>, element: Element) -> Result<Sizes> {
    element.check_len(12)?;
    let [.., bits] = source.read_array::<4>(element.start + 4)?;
    let count = source.read_u32(element.start + 8)?;
    let mut bytes = Vec::new();
    let len = (u64::from(count) * u64::from(bits)).div_ceil(8);
    element.check_len(12 + len)?;
    source.read_to(element.start + 12, len, &mut bytes)?;
    let mut sizes: Vec<u32> = match bits {
        4 => bytes
            .iter()
            .flat_map(|byte| [byte >> 4, byte & 15])
            .map(u32::from)
            .collect(),
        8 => bytes.iter().copied().map(u32::from).collect(),
        16 => {
            let sizes = bytes.chunks_exact(2);
            sizes
                .map(|bytes| u32::from(bytes[0]) << 8 | u32::from(bytes[1]))
                .collect()
        }
        _ => {
            return Err(ParseError::invalid(
                element.offset,
                "the sizes have a wrong number of bits",
            ))
        }
    };
    sizes.truncate(usize::try_from(count).unwrap_or(usize::MAX));
    Ok(Sizes::Each(sizes.into_iter()))
}
