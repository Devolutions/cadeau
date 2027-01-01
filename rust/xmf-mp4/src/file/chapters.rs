//! The list of chapters that many programs write in the `udta` of a file. QuickTime has a track of texts instead.

use crate::boxes::{boxes, kind, put_box, put_full_box, put_u32, put_u64, FourCc, BOX_HEADER_LEN};

const CHPL: FourCc = *b"chpl";

/// Units per second of the times.
const TIMESCALE: u64 = 10_000_000;

/// Most chapters that a list can have.
const MAX_CHAPTERS: usize = 255;

/// A chapter of the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Chapter {
    pub(super) start_ns: u64,
    /// Up to 255 bytes, in UTF-8.
    pub(super) title: Vec<u8>,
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
            title: title.to_vec(),
        });
    }
    chapters
}

/// Replaces the list of chapters, or adds it. The other boxes do not change.
pub(super) fn replace(extras: &mut Vec<Vec<u8>>, chapters: &[Chapter]) {
    let is_data = |extra: &Vec<u8>| boxes(extra).next().is_some_and(|(kind, _)| kind == kind::UDTA);
    let mut others = Vec::new();
    let position = extras.iter().position(is_data);
    if let Some((_, data)) = position.and_then(|position| boxes(&extras[position]).next()) {
        for (_, other) in boxes(&data[BOX_HEADER_LEN..]).filter(|(kind, _)| *kind != CHPL) {
            others.extend_from_slice(other);
        }
    }
    let mut data = Vec::new();
    put_box(&mut data, kind::UDTA, |out| {
        out.extend_from_slice(&others);
        if !chapters.is_empty() {
            put_list(out, chapters);
        }
    });
    match position {
        Some(position) => extras[position] = data,
        None if chapters.is_empty() => {}
        None => extras.push(data),
    }
}

fn put_list(out: &mut Vec<u8>, chapters: &[Chapter]) {
    let chapters = &chapters[..chapters.len().min(MAX_CHAPTERS)];
    put_full_box(out, CHPL, 1, 0, |out| {
        put_u32(out, 0);
        out.push(u8::try_from(chapters.len()).unwrap_or(u8::MAX));
        for Chapter { start_ns, title } in chapters {
            put_u64(out, start_ns / (1_000_000_000 / TIMESCALE));
            let title = &title[..title.len().min(255)];
            out.push(u8::try_from(title.len()).unwrap_or(u8::MAX));
            out.extend_from_slice(title);
        }
    });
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
            title: title.into(),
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
