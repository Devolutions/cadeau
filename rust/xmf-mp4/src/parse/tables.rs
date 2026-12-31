//! Reads a `moov`: the description of the tracks, and the position of their samples.

use std::io::{Read, Seek};

use super::fragments::read_defaults;
use super::source::{Element, Source};
use super::{InputSample, Movie, ParseError, Pushed, Result, TrackSamples};
use crate::boxes::{kind, FourCc};
use crate::codec::{entry_opus_head, reset_data_reference, Codec, ENTRY_HEADER_LEN, OPUS_FORMAT};
use crate::event;
use crate::index::SampleIndex;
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
    let (mut tags, mut old_tags) = (Vec::new(), Vec::new());
    let mut movie_timescale = 0;
    let mut extension = None;
    let mut unsupported = None;
    source.for_each_child(parent.start, parent.end, |source, element| {
        match element.kind {
            kind::MVHD => movie_timescale = read_timescale(source, element).unwrap_or(0),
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
            kind::META | kind::UDTA => ignore_damage(read_tags(source, element, &mut tags, &mut old_tags))?,
            _ => {}
        }
        Ok(())
    })?;
    let (codec, video) = video
        .ok_or_else(|| unsupported.unwrap_or_else(|| ParseError::invalid(parent.offset, "there is no video track")))?;
    // The other tracks are optional, and must have their own numbers.
    let audio = audio.filter(|audio: &TrackSamples| audio.id != video.id);
    let events = events.filter(|events: &TrackSamples| {
        events.id != video.id && audio.as_ref().map_or(true, |audio| audio.id != events.id)
    });
    for (name, value) in old_tags {
        if !tags.iter().any(|(other, _)| other.eq_ignore_ascii_case(&name)) {
            tags.push((name, value));
        }
    }
    let mut movie = Movie {
        codec,
        video,
        audio,
        events,
        tags,
    };
    if let Some(element) = extension {
        for track in movie.tracks_mut() {
            track.defaults = Some(read_defaults(source, element, track.id)?);
        }
    }
    Ok(movie)
}

enum Track {
    Video(Codec, Box<TrackSamples>),
    Audio(Box<TrackSamples>),
    Events(Box<TrackSamples>),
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
        Some(edits) => match read_shift(source, edits, movie_timescale, timescale, delay) {
            Err(error @ ParseError::Io(_)) => return Err(error),
            shift => shift.unwrap_or(0),
        },
        None => 0,
    };

    let mut track = TrackSamples {
        header: TrackHeader {
            kind,
            timescale,
            display,
            descriptions,
            start: 0,
            delay,
        },
        index: SampleIndex::default(),
        id,
        defaults: None,
        first_time: None,
        shift,
        has_fragments: false,
    };
    read_samples(source, table, &mut track)?;
    if !track.index.is_empty() {
        track.first_time = Some(0);
    }
    let track = Box::new(track);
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

/// Reads the tags of a `meta`, or of a `udta` that has one. Those of the older form are in `old_tags`.
fn read_tags<R: Read + Seek>(
    source: &mut Source<R>,
    element: Element,
    tags: &mut Vec<(String, String)>,
    old_tags: &mut Vec<(String, String)>,
) -> Result<()> {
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
        NAME_SPACE if tags.is_empty() => {
            // Each name is used once, so that the result is not larger than the file.
            let mut names = read_tag_names(source, required(names, meta)?)?;
            read_tag_values(source, values, tags, |kind| {
                let position = usize::try_from(u32::from_be_bytes(kind)).ok()?.checked_sub(1)?;
                names.get_mut(position)?.take()
            })
        }
        OLD_HANDLER if old_tags.is_empty() => {
            let mut names = OLD_NAMES.to_vec();
            read_tag_values(source, values, old_tags, |kind| {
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

/// Returns how much later the edit list plays the samples than their times, in units of the track.
///
/// Only the first part that has samples counts. The delay of the decoder is not in the result.
fn read_shift<R: Read + Seek>(
    source: &mut Source<R>,
    edits: Element,
    movie_timescale: u32,
    timescale: u32,
    delay: u32,
) -> Result<i64> {
    let [Some(list)] = source.find_children(edits, [kind::ELST])? else {
        return Ok(0);
    };
    let is_large = source.read_version(list)?.0 == 1;
    list.check_len(8)?;
    let count = source.read_u32(list.start + 4)?.min(MAX_EDITS);
    let mut gap = 0u64;
    let mut offset = list.start + 8;
    for _ in 0..count {
        let entry_len = if is_large { 20 } else { 12 };
        list.check_len(offset - list.start + entry_len)?;
        // The time is signed, and -1 where there is nothing to play.
        let (duration, time) = if is_large {
            let time = source.read_u64(offset + 8)?;
            (source.read_u64(offset)?, i64::from_be_bytes(time.to_be_bytes()))
        } else {
            let time = source.read_u32(offset + 4)?;
            let time = i32::from_be_bytes(time.to_be_bytes());
            (source.read_u32(offset)?.into(), time.into())
        };
        if time >= 0 {
            let gap = match movie_timescale {
                0 => 0,
                _ => i64::try_from(rescale(gap, movie_timescale, timescale)).unwrap_or(i64::MAX),
            };
            return Ok(gap.saturating_sub(time).saturating_add(delay.into()));
        }
        gap = gap.saturating_add(duration);
        offset += entry_len;
    }
    Ok(0)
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
fn read_samples<R: Read + Seek>(source: &mut Source<R>, table: Element, track: &mut TrackSamples) -> Result<()> {
    const KINDS: [FourCc; 7] = [
        kind::STTS,
        kind::STSS,
        kind::STSC,
        kind::STSZ,
        kind::STCO,
        kind::CO64,
        kind::CTTS,
    ];
    let [durations, keyframes, chunk_runs, sizes, offsets, large_offsets, composition] =
        source.find_children(table, KINDS)?;

    let sizes = read_sizes(source, required(sizes, table)?)?;
    if sizes.is_empty() {
        return Ok(());
    }
    if let Some(element) = composition {
        let entries = source.read_table::<2>(element, 4)?;
        if entries.iter().any(|[_, offset]| *offset != 0) {
            return Err(ParseError::invalid(
                element.offset,
                "reordered frames are not supported",
            ));
        }
    }
    let mut durations = source.read_table::<2>(required(durations, table)?, 4)?.into_iter();
    let keyframes = match keyframes {
        Some(element) => Some(source.read_table::<1>(element, 4)?),
        None => None,
    };
    let chunk_runs = source.read_table::<3>(required(chunk_runs, table)?, 4)?;
    let chunk_offsets: Vec<u64> = match (offsets, large_offsets) {
        (Some(element), _) => {
            let entries = source.read_table::<1>(element, 4)?;
            entries.into_iter().map(|[offset]| offset.into()).collect()
        }
        (None, element) => {
            let element = required(element, table)?;
            element.check_len(8)?;
            let count = source.read_u32(element.start + 4)?;
            let entries = source.read_entries::<2>(element, 8, count)?;
            entries
                .into_iter()
                .map(|[high, low]| u64::from(high) << 32 | u64::from(low))
                .collect()
        }
    };

    let description_count = u32::try_from(track.header.descriptions.len()).unwrap_or(u32::MAX);
    let mut sizes = sizes.into_iter();
    let mut number = 0u32;
    let mut duration_run = [0, 0];
    let mut keyframe_position = 0;
    let mut chunk_runs = chunk_runs.into_iter().peekable();
    let mut chunk_run = [0, 0, 1];
    for (chunk_number, chunk_offset) in (1u32..).zip(chunk_offsets) {
        while let Some(run) = chunk_runs.next_if(|[first, ..]| *first <= chunk_number) {
            chunk_run = run;
        }
        let [_, sample_count, description] = chunk_run;
        if description == 0 || description > description_count {
            return Err(ParseError::invalid(table.offset, "a chunk has no sample entry"));
        }
        track.index.push_chunk(chunk_offset, description - 1);
        let mut offset = chunk_offset;
        for _ in 0..sample_count {
            let Some(len) = sizes.next() else {
                return Ok(());
            };
            number += 1;
            while duration_run[0] == 0 {
                // Samples without a duration are not worth an error.
                duration_run = durations.next().unwrap_or([u32::MAX, 0]);
            }
            duration_run[0] -= 1;
            let is_keyframe = match &keyframes {
                None => true,
                Some(numbers) => {
                    while numbers.get(keyframe_position).is_some_and(|[other]| *other < number) {
                        keyframe_position += 1;
                    }
                    numbers.get(keyframe_position) == Some(&[number])
                }
            };
            let sample = InputSample {
                offset,
                len,
                duration: duration_run[1],
                is_keyframe,
            };
            if track.push_sample(sample, source.len())? == Pushed::OutOfFile {
                return Ok(());
            }
            offset += u64::from(len);
        }
    }
    Ok(())
}

fn read_sizes<R: Read + Seek>(source: &mut Source<R>, element: Element) -> Result<Vec<u32>> {
    element.check_len(12)?;
    let size = source.read_u32(element.start + 4)?;
    let count = source.read_u32(element.start + 8)?;
    if size == 0 {
        let entries = source.read_entries::<1>(element, 12, count)?;
        return Ok(entries.into_iter().map(|[size]| size).collect());
    }
    // There is no table that limits the count.
    if u64::from(size) * u64::from(count) > source.len() {
        return Err(ParseError::invalid(
            element.offset,
            "the samples are larger than the file",
        ));
    }
    Ok(vec![size; usize::try_from(count).unwrap_or(0)])
}
