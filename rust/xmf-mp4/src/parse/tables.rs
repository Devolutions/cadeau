//! Reads a `moov`: the description of the video track, and the position of its samples.

use std::io::{Read, Seek};

use super::fragments::read_defaults;
use super::source::{Element, Source};
use super::{InputSample, Movie, ParseError, Pushed, Result};
use crate::boxes::{kind, FourCc};
use crate::codec::{reset_data_reference, Codec, ENTRY_HEADER_LEN};
use crate::index::SampleIndex;
use crate::movie::{Display, TrackHeader};

/// Limit on the size of the sample entries, all together.
const MAX_DESCRIPTIONS_LEN: u64 = 16 * 1024 * 1024;

/// Reads the first video track of a `moov` whose codec is supported.
pub(super) fn read_movie<R: Read + Seek>(source: &mut Source<R>, parent: Element) -> Result<Movie> {
    let mut movie = None;
    let mut extension = None;
    let mut unsupported = None;
    source.for_each_child(parent.start, parent.end, |source, element| {
        match element.kind {
            kind::TRAK if movie.is_none() => match read_track(source, element)? {
                Track::Video(video) => movie = Some(*video),
                Track::Unsupported(error) => unsupported = Some(error),
                Track::Other => {}
            },
            kind::MVEX => extension = Some(element),
            _ => {}
        }
        Ok(())
    })?;
    let mut movie = movie
        .ok_or_else(|| unsupported.unwrap_or_else(|| ParseError::invalid(parent.offset, "there is no video track")))?;
    if let Some(element) = extension {
        movie.defaults = Some(read_defaults(source, element, movie.track_id)?);
    }
    Ok(movie)
}

enum Track {
    Video(Box<Movie>),
    /// Video track that cannot be read.
    Unsupported(ParseError),
    Other,
}

fn required(element: Option<Element>, parent: Element) -> Result<Element> {
    element.ok_or_else(|| ParseError::invalid(parent.offset, "a required box is missing"))
}

fn read_track<R: Read + Seek>(source: &mut Source<R>, track: Element) -> Result<Track> {
    let [header, media] = source.find_children(track, [kind::TKHD, kind::MDIA])?;
    let media = required(media, track)?;
    let [media_header, handler, information] = source.find_children(media, [kind::MDHD, kind::HDLR, kind::MINF])?;

    let handler = required(handler, media)?;
    handler.check_len(12)?;
    if source.read_array(handler.start + 8)? != *b"vide" {
        return Ok(Track::Other);
    }

    let (track_id, display) = read_track_header(source, required(header, track)?)?;
    let timescale = read_timescale(source, required(media_header, media)?)?;
    let information = required(information, media)?;
    let [table] = source.find_children(information, [kind::STBL])?;
    let table = required(table, information)?;
    let [descriptions] = source.find_children(table, [kind::STSD])?;
    let (codec, descriptions) = match read_descriptions(source, required(descriptions, table)?) {
        Err(error @ ParseError::Io(_)) => return Err(error),
        Err(error) => return Ok(Track::Unsupported(error)),
        Ok(result) => result,
    };

    let mut movie = Movie {
        track: TrackHeader {
            codec,
            timescale,
            display,
            descriptions,
        },
        index: SampleIndex::default(),
        track_id,
        defaults: None,
        first_time: None,
    };
    read_samples(source, table, &mut movie)?;
    if !movie.index.is_empty() {
        movie.first_time = Some(0);
    }
    Ok(Track::Video(Box::new(movie)))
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
fn read_samples<R: Read + Seek>(source: &mut Source<R>, table: Element, movie: &mut Movie) -> Result<()> {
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

    let description_count = u32::try_from(movie.track.descriptions.len()).unwrap_or(u32::MAX);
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
        movie.index.push_chunk(chunk_offset, description - 1);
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
            if movie.push_sample(sample, source.len())? == Pushed::OutOfFile {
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
