//! Reads the `moov` of any file.

use std::collections::HashMap;
use std::io::{Read, Seek};

use super::track::{macintosh_language, unpack_language, TrackExtras};
use super::{metadata, Display, MediaKind, SampleEntry, Track};
use crate::boxes::{kind, FourCc};
use crate::parse::{
    enable_fragments, read_edits, read_samples, Description, Element, ParseError, Result, Rules, Source, TrackSamples,
};

/// Limit on the number of tracks. Files have less than 100 of them.
const MAX_TRACKS: usize = 256;

/// Limit on the number of boxes in a box. This is not for the tables of samples.
const MAX_CHILDREN: usize = 1 << 16;

/// Limit on the number of boxes that are kept when some come from fragments.
const MAX_KEPT_BOXES: usize = 256;

/// Limit on the size of the sample entries of a track, all together.
const MAX_ENTRIES_LEN: u64 = 16 * 1024 * 1024;

/// Limit on the size of a name.
const MAX_NAME_LEN: u64 = 64 * 1024;

/// Limit on the size of the boxes of a track that are only kept for copies.
const MAX_EXTRAS_LEN: u64 = 1024 * 1024;

/// Seconds between 1904, where the dates of files start, and 1970.
pub(super) const EPOCH_DIFFERENCE: i64 = 2_082_844_800;

/// What a file tells about itself.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct MovieInfo {
    /// Main type of the file, such as `isom`, or `qt  ` for QuickTime. Old files have none.
    pub major_brand: Option<[u8; 4]>,
    /// All the types whose rules the file follows.
    pub compatible_brands: Vec<[u8; 4]>,
    /// Units per second of the times that are not in a track.
    pub timescale: u32,
    /// Duration that the file tells, in units of the movie. It can be zero or wrong when there are fragments.
    pub duration: u64,
    /// When it was made, in seconds since 1970.
    pub created: Option<i64>,
    /// Whether the packets are in fragments, or some of them.
    pub is_fragmented: bool,
}

/// All the tracks of a file.
#[derive(Debug)]
pub(super) struct FullMovie {
    pub(super) info: MovieInfo,
    pub(super) tracks: Vec<FullTrack>,
    /// Position of each track by its number.
    positions: HashMap<u32, usize>,
    pub(super) tags: Vec<(String, String)>,
    /// What is not read, or is only read for the tags, such as covers. Copies keep these boxes.
    pub(super) extras: Vec<Vec<u8>>,
    /// Why a track, or a part of it, was not read.
    pub(super) damage: Option<ParseError>,
}

/// A track with its samples.
#[derive(Debug)]
pub(super) struct FullTrack {
    pub(super) track: Track,
    pub(super) samples: TrackSamples,
}

impl Description for FullMovie {
    fn read<R: Read + Seek>(source: &mut Source<R>, element: Element) -> Result<Self> {
        let mut movie = Self {
            info: MovieInfo::default(),
            tracks: Vec::new(),
            positions: HashMap::new(),
            tags: Vec::new(),
            extras: Vec::new(),
            damage: None,
        };
        let children = children(source, element)?;
        if let Some(header) = find(&children, kind::MVHD) {
            let result = read_header(source, header, &mut movie.info);
            movie.keep_damage(result)?;
        }
        for child in &children {
            match child.kind {
                kind::TRAK if movie.tracks.len() == MAX_TRACKS => {
                    movie
                        .damage
                        .get_or_insert(ParseError::invalid(child.offset, "there are too many tracks"));
                }
                kind::TRAK => {
                    let result = movie.read_track(source, *child);
                    movie.keep_damage(result)?;
                }
                kind::MVHD | kind::MVEX => {}
                _ => movie.extras.push(read_box(source, *child)?),
            }
        }
        movie.tags = metadata::read_tags(&movie.extras);
        if let Some(extension) = find(&children, kind::MVEX) {
            movie.info.is_fragmented = true;
            for track in &mut movie.tracks {
                track.samples.allow_fragments();
            }
            let result = enable_fragments(source, extension, &mut movie);
            movie.keep_damage(result)?;
        }
        Ok(movie)
    }

    fn has_samples(&self) -> bool {
        self.tracks.iter().any(|track| !track.samples.index.is_empty())
    }

    fn track_mut(&mut self, id: u32) -> Option<&mut TrackSamples> {
        let track = self.tracks.get_mut(*self.positions.get(&id)?)?;
        (!track.track.is_external).then_some(&mut track.samples)
    }

    fn keep_box(&mut self, bytes: Vec<u8>) {
        let kept = self.extras.len();
        if kept < MAX_KEPT_BOXES && !self.extras.contains(&bytes) {
            self.extras.push(bytes);
        }
    }
}

impl FullMovie {
    /// Keeps the first error, except those of the input, which are returned.
    fn keep_damage(&mut self, result: Result<()>) -> Result<()> {
        match result {
            Err(error @ ParseError::Io(_)) => return Err(error),
            Err(error) => {
                self.damage.get_or_insert(error);
            }
            Ok(()) => {}
        }
        Ok(())
    }

    /// Adds a track. When its tables are damaged, it has the samples before the damage.
    fn read_track<R: Read + Seek>(&mut self, source: &mut Source<R>, element: Element) -> Result<()> {
        let missing = |parent: Element| ParseError::invalid(parent.offset, "a required box is missing");
        let boxes = children(source, element)?;
        let media = find(&boxes, kind::MDIA).ok_or_else(|| missing(element))?;
        let media_boxes = children(source, media)?;
        let header = find(&boxes, kind::TKHD).ok_or_else(|| missing(element))?;
        let media_header = find(&media_boxes, kind::MDHD).ok_or_else(|| missing(media))?;
        let handler = find(&media_boxes, kind::HDLR);
        let information = find(&media_boxes, kind::MINF).ok_or_else(|| missing(media))?;
        let information_boxes = children(source, information)?;
        let table = find(&information_boxes, kind::STBL).ok_or_else(|| missing(information))?;

        let (handler, handler_name) = match handler {
            Some(handler) => read_handler(source, handler)?,
            None => ([0; 4], String::new()),
        };
        let kind = MediaKind::from_handler(handler);
        let mut track = read_track_header(source, header, handler)?;
        track.handler_name = handler_name;
        read_media_header(source, media_header, &mut track)?;
        if let Some(language) = find(&media_boxes, kind::ELNG).filter(|language| language.len() > 4) {
            track.language = read_text(source, language.start + 4, language.end)?.or(track.language);
        }
        if let Some(edits) = find(&boxes, kind::EDTS) {
            let edits = read_edits(source, edits);
            let edits = edits.map(|edits| track.edits = edits);
            self.keep_damage(edits)?;
        }
        if let Some(references) = find(&boxes, kind::TREF) {
            track.references = read_references(source, references)?;
        }
        if let Some(data) = find(&boxes, kind::UDTA) {
            let children = children(source, data)?;
            if let Some(name) = find(&children, kind::NAME) {
                track.name = read_text(source, name.start, name.end)?;
            }
            track.extras.data = read_extras(source, &children, &[kind::NAME])?;
        }
        let table_boxes = children(source, table)?;
        if let Some(entries) = find(&table_boxes, kind::STSD) {
            track.entries = read_entries(source, entries, kind)?;
            track.extras.entries_version = source.read_version(entries)?.0;
        }
        const TRACK: [FourCc; 8] = [
            kind::TKHD,
            kind::MDIA,
            kind::EDTS,
            kind::TREF,
            kind::UDTA,
            kind::SENC,
            kind::SAIZ,
            kind::SAIO,
        ];
        const MEDIA: [FourCc; 4] = [kind::MDHD, kind::HDLR, kind::ELNG, kind::MINF];
        track.extras.track = read_extras(source, &boxes, &TRACK)?;
        track.extras.media = read_extras(source, &media_boxes, &MEDIA)?;
        track.extras.information = read_extras(source, &information_boxes, &[kind::DINF, kind::STBL])?;
        track.is_external = match find(&information_boxes, kind::DINF) {
            Some(data) => is_external(source, data, &track.entries)?,
            None => false,
        };

        let grouping = track.grouping();
        let mut samples = TrackSamples::new(track.id, track.entries.len(), Rules::Any, grouping);
        if track.entries.iter().any(SampleEntry::is_encrypted) {
            samples.set_iv_sizes(track.entries.iter().map(SampleEntry::iv_len).collect());
        }
        if !track.is_external && !track.entries.is_empty() {
            let result = read_samples(source, table, &mut samples);
            self.keep_damage(result)?;
            for parent in [table, element] {
                if samples.auxiliary.is_empty() {
                    samples.read_auxiliary(source, parent, 0, 0)?;
                }
            }
        }
        self.positions.entry(track.id).or_insert(self.tracks.len());
        self.tracks.push(FullTrack { track, samples });
        Ok(())
    }
}

/// Returns the boxes in a box, up to the first one that is invalid: old files have other bytes at the end of some of them.
fn children<R: Read + Seek>(source: &mut Source<R>, parent: Element) -> Result<Vec<Element>> {
    let mut children = Vec::new();
    let mut position = parent.start;
    while position < parent.end && children.len() < MAX_CHILDREN {
        match source.child(position, parent.end) {
            Ok(child) => {
                position = child.end;
                children.push(child);
            }
            Err(error @ ParseError::Io(_)) => return Err(error),
            Err(_) => break,
        }
    }
    Ok(children)
}

fn read_box<R: Read + Seek>(source: &mut Source<R>, element: Element) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    source.read_to(element.offset, element.end - element.offset, &mut bytes)?;
    // The size is zero when a box goes up to the end of its parent.
    if element.start == element.offset + 8 {
        let len = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
        bytes[..4].copy_from_slice(&len.to_be_bytes());
    }
    Ok(bytes)
}

/// Reads the boxes that have none of the types in `known`. Large ones are left out.
fn read_extras<R: Read + Seek>(source: &mut Source<R>, children: &[Element], known: &[FourCc]) -> Result<Vec<Vec<u8>>> {
    let mut extras = Vec::new();
    let mut left = MAX_EXTRAS_LEN;
    for child in children.iter().filter(|child| !known.contains(&child.kind)) {
        if let Some(rest) = left.checked_sub(child.end - child.offset) {
            left = rest;
            extras.push(read_box(source, *child)?);
        }
    }
    Ok(extras)
}

fn find(children: &[Element], kind: FourCc) -> Option<Element> {
    children.iter().find(|child| child.kind == kind).copied()
}

/// Returns the seconds since 1970, or `None` if the date is not known.
fn read_date<R: Read + Seek>(source: &mut Source<R>, element: Element, is_large: bool) -> Result<Option<i64>> {
    let seconds = if is_large {
        source.read_u64(element.start + 4)?
    } else {
        source.read_u32(element.start + 4)?.into()
    };
    let date = i64::try_from(seconds).ok().filter(|seconds| *seconds != 0);
    Ok(date.map(|seconds| seconds - EPOCH_DIFFERENCE))
}

fn read_header<R: Read + Seek>(source: &mut Source<R>, element: Element, info: &mut MovieInfo) -> Result<()> {
    let is_large = source.read_version(element)?.0 == 1;
    element.check_len(if is_large { 32 } else { 20 })?;
    info.created = read_date(source, element, is_large)?;
    if is_large {
        info.timescale = source.read_u32(element.start + 20)?;
        info.duration = source.read_u64(element.start + 24)?;
    } else {
        info.timescale = source.read_u32(element.start + 12)?;
        info.duration = source.read_u32(element.start + 16)?.into();
        // This is how a duration that is not known is written.
        if info.duration == u32::MAX.into() {
            info.duration = 0;
        }
    }
    Ok(())
}

/// Returns the type and the name of a handler.
fn read_handler<R: Read + Seek>(source: &mut Source<R>, element: Element) -> Result<(FourCc, String)> {
    const NAME_OFFSET: u64 = 24;
    element.check_len(12)?;
    let component = source.read_array::<4>(element.start + 4)?;
    let handler = source.read_array(element.start + 8)?;
    if element.len() <= NAME_OFFSET || element.len() > NAME_OFFSET + MAX_NAME_LEN {
        return Ok((handler, String::new()));
    }
    let mut bytes = Vec::new();
    source.read_to(element.start + NAME_OFFSET, element.len() - NAME_OFFSET, &mut bytes)?;
    // In QuickTime files, the length comes first.
    let name = match bytes.split_first() {
        Some((len, rest)) if component != [0; 4] || usize::from(*len) == rest.len() => {
            rest.get(..usize::from(*len)).unwrap_or(rest)
        }
        _ => &bytes,
    };
    let end = name.iter().position(|byte| *byte == 0).unwrap_or(name.len());
    Ok((handler, String::from_utf8_lossy(&name[..end]).into_owned()))
}

fn read_track_header<R: Read + Seek>(source: &mut Source<R>, element: Element, handler: FourCc) -> Result<Track> {
    const IS_ENABLED: u32 = 1;

    let (version, flags) = source.read_version(element)?;
    let is_large = version == 1;
    let (id_offset, matrix_offset) = if is_large { (20, 52) } else { (12, 40) };
    element.check_len(matrix_offset + 44)?;
    let [l1, l0, a1, a0, v1, v0, _, _] = source.read_array(element.start + matrix_offset - 8)?;
    let mut numbers = [0; 11];
    for (number, offset) in numbers.iter_mut().zip((element.start + matrix_offset..).step_by(4)) {
        *number = source.read_u32(offset)?;
    }
    let [matrix @ .., width, height] = numbers;
    Ok(Track {
        id: source.read_u32(element.start + id_offset)?,
        kind: MediaKind::from_handler(handler),
        handler,
        timescale: 1,
        entries: Vec::new(),
        edits: Vec::new(),
        is_enabled: flags & IS_ENABLED != 0,
        alternate_group: u16::from_be_bytes([a1, a0]),
        display: Display {
            matrix: matrix.map(|value: u32| i32::from_be_bytes(value.to_be_bytes())),
            width,
            height,
        },
        layer: i16::from_be_bytes([l1, l0]),
        volume: u16::from_be_bytes([v1, v0]),
        language: None,
        name: None,
        handler_name: String::new(),
        references: Vec::new(),
        created: read_date(source, element, is_large)?,
        packet_count: 0,
        duration: 0,
        data_len: 0,
        has_only_key_frames: true,
        is_external: false,
        extras: TrackExtras {
            flags: flags & !IS_ENABLED,
            ..TrackExtras::default()
        },
    })
}

fn read_media_header<R: Read + Seek>(source: &mut Source<R>, element: Element, track: &mut Track) -> Result<()> {
    /// Smallest number that is three letters.
    const FIRST_LETTERS: u16 = 0x400;

    let is_large = source.read_version(element)?.0 == 1;
    let (timescale_offset, language_offset) = if is_large { (20, 32) } else { (12, 20) };
    element.check_len(language_offset + 2)?;
    track.timescale = source.read_u32(element.start + timescale_offset)?;
    if track.timescale == 0 {
        return Err(ParseError::invalid(element.offset, "the time scale is zero"));
    }
    let language = u16::from_be_bytes(source.read_array(element.start + language_offset)?);
    track.language = if language < FIRST_LETTERS {
        macintosh_language(language).map(str::to_owned)
    } else {
        unpack_language(language)
    };
    Ok(())
}

/// Reads the numbers of the tracks to which a track refers.
fn read_references<R: Read + Seek>(source: &mut Source<R>, element: Element) -> Result<Vec<(FourCc, Vec<u32>)>> {
    let mut references = Vec::new();
    for child in children(source, element)? {
        let count = u32::try_from(child.len() / 4).unwrap_or(u32::MAX);
        let numbers = source.read_entries::<1>(child, 0, count.min(1024))?;
        references.push((child.kind, numbers.into_iter().map(|[number]| number).collect()));
    }
    Ok(references)
}

/// Reads a text that can end with a zero. Returns `None` if it is empty, too long, or not in UTF-8.
fn read_text<R: Read + Seek>(source: &mut Source<R>, start: u64, end: u64) -> Result<Option<String>> {
    if end - start > MAX_NAME_LEN {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    source.read_to(start, end - start, &mut bytes)?;
    while bytes.last() == Some(&0) {
        bytes.pop();
    }
    Ok(String::from_utf8(bytes).ok().filter(|text| !text.is_empty()))
}

fn read_entries<R: Read + Seek>(source: &mut Source<R>, element: Element, kind: MediaKind) -> Result<Vec<SampleEntry>> {
    if element.len() > MAX_ENTRIES_LEN {
        return Err(ParseError::invalid(element.offset, "the sample entries are too large"));
    }
    element.check_len(8)?;
    let is_iso = source.read_version(element)?.0 == 1;
    let list = Element {
        start: element.start + 8,
        ..element
    };
    let mut entries = Vec::new();
    for child in children(source, list)? {
        let bytes = read_box(source, child)?;
        let entry = SampleEntry::parse(kind, bytes, is_iso)
            .ok_or_else(|| ParseError::invalid(child.offset, "a sample entry is invalid"))?;
        entries.push(entry);
    }
    Ok(entries)
}

/// Returns whether some of the samples are in another file.
fn is_external<R: Read + Seek>(source: &mut Source<R>, data: Element, entries: &[SampleEntry]) -> Result<bool> {
    const IS_THIS_FILE: u32 = 1;

    let Some(list) = find(&children(source, data)?, kind::DREF).filter(|list| list.len() > 8) else {
        return Ok(false);
    };
    let list = Element {
        start: list.start + 8,
        ..list
    };
    let mut are_external = Vec::new();
    for reference in children(source, list)? {
        are_external.push(reference.len() >= 4 && source.read_version(reference)?.1 & IS_THIS_FILE == 0);
    }
    // The numbers start at 1. A wrong one is for this file, as for other programs.
    let is_external = |entry: &SampleEntry| {
        let position = usize::from(entry.data_reference()).wrapping_sub(1);
        are_external.get(position).copied().unwrap_or(false)
    };
    Ok(entries.iter().any(is_external))
}
