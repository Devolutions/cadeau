//! Chapters, which are in two places: a list in the `udta` of the file, and a track of texts that the other tracks refer to.
//!
//! Apple programs only know the track, and some others only know the list.

use super::assemble::plain_text;
use super::movie::MovieTrack;
use super::order::Position;
use super::track::TrackExtras;
use super::{Display, MediaKind, SampleEntry, Track};
use crate::boxes::{boxes, kind, put_box, put_full_box, put_u16, put_u32, put_u64, FourCc, BOX_HEADER_LEN};
use crate::index::{NewSample, SampleCursor, SampleIndex};
use crate::movie::{rescale, IDENTITY_MATRIX};
use crate::parse::ParseError;

const CHPL: FourCc = *b"chpl";

/// Units per second of the times.
const TIMESCALE: u64 = 10_000_000;

/// Most chapters that a list can have.
const MAX_LISTED: usize = 255;

/// Limits of a track of chapters. The longer titles are left out.
const MAX_CHAPTERS: usize = 65536;
const MAX_TITLE_LEN: u32 = 16384;

/// Type of the references from a track to its chapters.
const REFERENCE: FourCc = *b"chap";

/// A chapter of a file. It ends where the next one starts.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Chapter {
    /// When it starts, in nanoseconds.
    pub start_ns: u64,
    /// Its title.
    pub title: String,
}

/// Returns the chapters of the list, which is in the `udta` among the boxes of a `moov`.
pub(super) fn read(extras: &[Vec<u8>]) -> Vec<Chapter> {
    let lists = extras.iter().flat_map(|extra| boxes(extra));
    let lists = lists.filter(|(kind, _)| *kind == kind::UDTA);
    let mut lists = lists.flat_map(|(_, data)| boxes(&data[BOX_HEADER_LEN..]));
    let list = lists.find(|(kind, _)| *kind == CHPL);
    list.map_or_else(Vec::new, |(_, list)| parse(&list[BOX_HEADER_LEN..]))
}

fn parse(content: &[u8]) -> Vec<Chapter> {
    // The version, flags, and a reserved field after version 0.
    let count_offset = if content.first() == Some(&0) { 4 } else { 8 };
    let Some((count, mut rest)) = content.get(count_offset..).and_then(<[u8]>::split_first) else {
        return Vec::new();
    };
    let mut chapters = Vec::new();
    for _ in 0..*count {
        let Some(time) = rest.get(..8).and_then(|time| time.try_into().ok()) else {
            break;
        };
        let Some(title) = rest.get(8).and_then(|len| rest.get(9..9 + usize::from(*len))) else {
            break;
        };
        rest = &rest[9 + title.len()..];
        chapters.push(Chapter {
            start_ns: u64::from_be_bytes(time).saturating_mul(1_000_000_000 / TIMESCALE),
            title: String::from_utf8_lossy(title).into_owned(),
        });
    }
    chapters
}

/// Replaces the list of chapters, or adds it. The other boxes do not change.
pub(super) fn replace(extras: &mut Vec<Vec<u8>>, chapters: &[Chapter]) {
    let mut is_written = chapters.is_empty();
    for extra in extras.iter_mut() {
        let Some((kind::UDTA, data)) = boxes(extra).next() else {
            continue;
        };
        let mut new = Vec::new();
        put_box(&mut new, kind::UDTA, |out| {
            for (_, other) in boxes(&data[BOX_HEADER_LEN..]).filter(|(kind, _)| *kind != CHPL) {
                out.extend_from_slice(other);
            }
            if !std::mem::replace(&mut is_written, true) {
                put_list(out, chapters);
            }
        });
        *extra = new;
    }
    if !is_written {
        let mut data = Vec::new();
        put_box(&mut data, kind::UDTA, |out| put_list(out, chapters));
        extras.push(data);
    }
}

fn put_list(out: &mut Vec<u8>, chapters: &[Chapter]) {
    let chapters = &chapters[..chapters.len().min(MAX_LISTED)];
    put_full_box(out, CHPL, 1, 0, |out| {
        put_u32(out, 0);
        out.push(u8::try_from(chapters.len()).unwrap_or(u8::MAX));
        for Chapter { start_ns, title } in chapters {
            put_u64(out, start_ns / (1_000_000_000 / TIMESCALE));
            let title = shorten(title, u8::MAX.into());
            out.push(u8::try_from(title.len()).unwrap_or(u8::MAX));
            out.extend_from_slice(title.as_bytes());
        }
    });
}

/// Returns the start of a text, without a part of a character.
fn shorten(text: &str, max_len: usize) -> &str {
    let mut len = text.len().min(max_len);
    while !text.is_char_boundary(len) {
        len -= 1;
    }
    &text[..len]
}

/// Returns the numbers of the tracks that have the chapters of other ones.
#[allow(single_use_lifetimes)] // The compiler wants it.
pub(super) fn track_ids<'a>(tracks: impl Iterator<Item = &'a Track>) -> Vec<u32> {
    let references = tracks.flat_map(|track| &track.references);
    let references = references.filter(|(kind, _)| *kind == REFERENCE);
    references.flat_map(|(_, ids)| ids.iter().copied()).collect()
}

/// Reads the chapters of a file: those of the first track that has some, or those of the list if it has more of them. The titles of the
/// track are complete, but FFmpeg cuts this track too early in some files.
///
/// `read` gives the bytes at a position in a buffer.
pub(super) fn read_all<'a>(
    extras: &[Vec<u8>],
    tracks: impl Iterator<Item = (&'a Track, &'a SampleIndex, Position)> + Clone,
    mut read: impl FnMut(u64, u64, &mut Vec<u8>) -> Result<(), ParseError>,
) -> Result<Vec<Chapter>, ParseError> {
    let listed = self::read(extras);
    let ids = track_ids(tracks.clone().map(|(track, ..)| track));
    let is_chapters = |track: &Track| ids.contains(&track.id) && track.kind == MediaKind::Text && !track.is_external;
    for (track, index, position) in tracks.filter(|(track, ..)| is_chapters(track)) {
        let Some(entry) = track.entries.first().filter(|entry| !entry.is_encrypted()) else {
            continue;
        };
        let codec = entry.codec();
        let mut chapters = Vec::new();
        let mut cursor = SampleCursor::default();
        let mut packet = Vec::new();
        while let Some(sample) = cursor.next(index).filter(|_| chapters.len() < MAX_CHAPTERS) {
            if position.is_hidden(&sample) {
                continue;
            }
            packet.clear();
            if (1..=MAX_TITLE_LEN).contains(&sample.len) {
                match read(sample.offset, sample.len.into(), &mut packet) {
                    Err(ParseError::Io(error)) => return Err(ParseError::Io(error)),
                    Err(_) => break,
                    Ok(()) => {}
                }
            }
            let start_ns = track.to_ns(position.presentation_time(&sample));
            chapters.push(Chapter {
                start_ns: u64::try_from(start_ns).unwrap_or(0),
                title: plain_text(codec, &packet),
            });
        }
        // This one only says that the first chapter is not at the start.
        if let [first, _, ..] = &chapters[..] {
            if first.start_ns == 0 && first.title.is_empty() {
                chapters.remove(0);
            }
        }
        if chapters.iter().any(|chapter| !chapter.title.is_empty()) {
            return Ok(if chapters.len() < listed.len() {
                listed
            } else {
                chapters
            });
        }
    }
    Ok(listed)
}

/// Makes a track of chapters, which ends at `end_ns`. Its data is added to `memory`, which starts at `base`.
///
/// Returns `None` without chapters before the end.
pub(super) fn track(chapters: &[Chapter], end_ns: u64, id: u32, memory: &mut Vec<u8>, base: u64) -> Option<MovieTrack> {
    /// Longest time between two chapters.
    const MAX_DURATION: u64 = i32::MAX as u64;

    let mut chapters: Vec<_> = chapters
        .iter()
        .filter(|chapter| chapter.start_ns < end_ns)
        .map(|chapter| (chapter.start_ns, chapter.title.as_str()))
        .collect();
    chapters.sort_by_key(|(start_ns, _)| *start_ns);
    if chapters.first()?.0 > 0 {
        chapters.insert(0, (0, ""));
    }
    chapters.truncate(MAX_CHAPTERS);
    let starts = || chapters.iter().map(|(start_ns, _)| *start_ns).chain([end_ns]);
    let longest = starts().zip(starts().skip(1)).map(|(start, end)| end - start).max()?;
    // The smallest one that is exact, if the times are not too long for it.
    let mut timescale = 1000;
    while timescale < 10_000_000
        && starts().any(|time| time % u64::from(1_000_000_000 / timescale) != 0)
        && rescale(longest, 1_000_000_000, timescale * 10) < MAX_DURATION
    {
        timescale *= 10;
    }
    let to_units = |time_ns| rescale(time_ns, 1_000_000_000, timescale);
    let mut index = SampleIndex::default();
    index.push_chunk(base + memory.len() as u64, 0);
    for ((start_ns, title), end_ns) in chapters.iter().zip(starts().skip(1)) {
        let old_len = memory.len();
        let title = shorten(title, MAX_TITLE_LEN as usize - 14);
        put_u16(memory, u16::try_from(title.len()).unwrap_or(0));
        memory.extend_from_slice(title.as_bytes());
        put_box(memory, *b"encd", |out| put_u32(out, 1 << 8)); // UTF-8.
        let is_added = index.push(NewSample {
            len: u32::try_from(memory.len() - old_len).unwrap_or(0),
            duration: u32::try_from((to_units(end_ns) - to_units(*start_ns)).min(MAX_DURATION)).unwrap_or(0),
            composition_offset: 0,
            is_keyframe: true,
            dependencies: 0,
        });
        if !is_added {
            return None;
        }
    }
    let track = Track {
        id,
        kind: MediaKind::Text,
        handler: *b"text",
        timescale,
        entries: vec![SampleEntry::parse(MediaKind::Text, encode_entry(), true)?],
        edits: Vec::new(),
        // Otherwise, players would show the titles on the pictures.
        is_enabled: false,
        alternate_group: 0,
        display: Display {
            matrix: [1 << 16, 0, 0, 0, 1 << 16, 0, 0, 0, 1 << 30],
            width: 0,
            height: 0,
        },
        layer: 0,
        volume: 0,
        language: None,
        name: None,
        handler_name: "ChapterHandler".to_owned(),
        references: Vec::new(),
        created: None,
        packet_count: index.len(),
        duration: index.duration(),
        data_len: index.data_len(),
        has_only_key_frames: true,
        is_external: false,
        extras: TrackExtras {
            // In the movie.
            flags: 2,
            information: vec![encode_header()],
            ..TrackExtras::default()
        },
    };
    Some(MovieTrack {
        track,
        index,
        groups: Default::default(),
        grouping: None,
    })
}

/// Makes the references of a track of chapters, whose number is `id`.
pub(super) fn refer(tracks: &mut [MovieTrack], id: u32) {
    let is_played = |track: &&mut MovieTrack| matches!(track.track.kind, MediaKind::Video | MediaKind::Audio);
    for track in tracks.iter_mut().filter(is_played) {
        track.track.references.push((REFERENCE, vec![id]));
    }
}

/// Removes these references.
pub(super) fn forget(tracks: &mut [MovieTrack]) {
    for track in tracks {
        track.track.references.retain(|(kind, _)| *kind != REFERENCE);
    }
}

/// Returns the sample entry of a text of QuickTime.
fn encode_entry() -> Vec<u8> {
    let mut entry = Vec::new();
    put_box(&mut entry, *b"text", |out| {
        out.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 1]); // The data is in this file.
        put_u32(out, 0); // How to show it.
        put_u32(out, 1); // In the centre.
        out.extend_from_slice(&[0; 6 + 8 + 8]); // Background, position, and a reserved field.
        out.extend_from_slice(&[0; 2 + 2 + 1 + 2 + 6]); // Font, style, reserved fields, and colour.
        out.push(0); // Name of the font.
    });
    entry
}

/// Returns the header that QuickTime wants for tracks of texts.
fn encode_header() -> Vec<u8> {
    let mut header = Vec::new();
    put_box(&mut header, *b"gmhd", |out| {
        put_full_box(out, *b"gmin", 0, 0, |out| {
            put_u16(out, 0x40); // Mode: a copy.
            out.extend_from_slice(&[0x80, 0, 0x80, 0, 0x80, 0]); // Colour.
            put_u32(out, 0); // Balance, and a reserved field.
        });
        put_box(out, *b"text", |out| {
            IDENTITY_MATRIX.iter().for_each(|value| put_u32(out, *value));
        });
    });
    header
}

/// Returns the chapters of the part of a movie that starts at `start_ns`.
pub(super) fn cut(chapters: &[Chapter], start_ns: u64, end_ns: u64) -> Vec<Chapter> {
    let ends = chapters.iter().skip(1).map(|next| next.start_ns).chain([u64::MAX]);
    let kept = chapters.iter().zip(ends);
    let kept = kept.filter(|(chapter, end)| *end > start_ns && chapter.start_ns < end_ns);
    let moved = kept.map(|(chapter, _)| Chapter {
        start_ns: chapter.start_ns.saturating_sub(start_ns),
        title: chapter.title.clone(),
    });
    moved.collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chapter(start_ns: u64, title: &str) -> Chapter {
        Chapter {
            start_ns,
            title: title.to_owned(),
        }
    }

    #[test]
    fn lists_are_replaced_among_other_boxes() {
        let mut data = Vec::new();
        put_box(&mut data, kind::UDTA, |out| {
            put_box(out, *b"abcd", |out| out.extend_from_slice(b"before"));
        });
        let mut extras = vec![data];
        assert_eq!(read(&extras), []);
        let chapters = [
            chapter(0, "One"),
            chapter(5_000_000_000, "Two"),
            chapter(8_000_000_100, ""),
        ];
        replace(&mut extras, &chapters);
        assert_eq!(read(&extras), chapters);
        replace(&mut extras, &chapters[1..]);
        assert_eq!(read(&extras), chapters[1..]);
        assert!(extras[0].windows(10).any(|bytes| bytes == b"abcdbefore"));
        assert_eq!(cut(&chapters, 6_000_000_000, 8_000_000_000), [chapter(0, "Two")]);
        assert_eq!(
            cut(&chapters, 1_000_000_000, 5_000_000_001),
            [chapter(0, "One"), chapter(4_000_000_000, "Two")]
        );

        let mut nothing = Vec::new();
        replace(&mut nothing, &[]);
        assert!(nothing.is_empty());
        replace(&mut nothing, &chapters);
        assert_eq!(read(&nothing), chapters);
    }

    #[test]
    fn old_and_damaged_lists_can_be_read() {
        let list = [
            &[0, 0, 0, 0, 2][..],
            &5u64.to_be_bytes(),
            b"\x01a",
            &7u64.to_be_bytes(),
            b"\x05b",
        ]
        .concat();
        assert_eq!(parse(&list), [chapter(500, "a")]);
        for len in 0..list.len() {
            assert!(parse(&list[..len]).len() < 2);
        }
    }
}
