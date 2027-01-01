//! Tags and covers of any file: what people want to know about it.
//!
//! Programs write them in several forms, which this module reads and replaces:
//!
//! - the list of iTunes, in `udta/meta/ilst`, which most programs read;
//! - a list with any names, in `meta/keys` and `meta/ilst`, of QuickTime and of the recordings of XMF;
//! - the texts of older QuickTime files, in `udta`, whose type starts with `©`;
//! - those of phones, in `udta` too, which follow 3GPP.

use crate::boxes::{boxes, kind, put_box, put_full_box, put_u16, put_u32, FourCc, BOX_HEADER_LEN};
use crate::tags::{put_handler, NAME_SPACE, OLD_HANDLER, TEXT};

/// Type of an item of iTunes that has any name.
const ANY_NAME: FourCc = *b"----";
const COVER: FourCc = *b"covr";

/// Types of values.
const JPEG: u32 = 13;
const PNG: u32 = 14;
const INTEGER: u32 = 21;
const BMP: u32 = 27;

/// Limit on the number of tags, or of covers.
const MAX_ITEMS: usize = 4096;

/// How the value of a tag is stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Form {
    Text,
    /// An integer of this number of bytes.
    Integer(usize),
    /// A number, and how many there are, such as `3/12`. The whole has this number of bytes.
    Position(usize),
}

/// The names that iTunes has, and their types. The first one of a name is the one that is written.
const NAMES: [(&str, FourCc, Form); 33] = [
    ("TITLE", *b"\xA9nam", Form::Text),
    ("ARTIST", *b"\xA9ART", Form::Text),
    ("ALBUM_ARTIST", *b"aART", Form::Text),
    ("ALBUM", *b"\xA9alb", Form::Text),
    ("COMPOSER", *b"\xA9wrt", Form::Text),
    ("DATE", *b"\xA9day", Form::Text),
    ("GENRE", *b"\xA9gen", Form::Text),
    ("COMMENT", *b"\xA9cmt", Form::Text),
    ("DESCRIPTION", *b"desc", Form::Text),
    ("SYNOPSIS", *b"ldes", Form::Text),
    ("COPYRIGHT", *b"cprt", Form::Text),
    ("LYRICS", *b"\xA9lyr", Form::Text),
    ("GROUPING", *b"\xA9grp", Form::Text),
    ("ENCODER", *b"\xA9too", Form::Text),
    ("KEYWORDS", *b"keyw", Form::Text),
    ("CATEGORY", *b"catg", Form::Text),
    ("SHOW", *b"tvsh", Form::Text),
    ("NETWORK", *b"tvnn", Form::Text),
    ("EPISODE_ID", *b"tven", Form::Text),
    ("SORT_NAME", *b"sonm", Form::Text),
    ("SORT_ARTIST", *b"soar", Form::Text),
    ("SORT_ALBUM", *b"soal", Form::Text),
    ("SORT_ALBUM_ARTIST", *b"soaa", Form::Text),
    ("SORT_COMPOSER", *b"soco", Form::Text),
    ("SEASON_NUMBER", *b"tvsn", Form::Integer(4)),
    ("EPISODE_SORT", *b"tves", Form::Integer(4)),
    ("BPM", *b"tmpo", Form::Integer(2)),
    ("MEDIA_TYPE", *b"stik", Form::Integer(1)),
    ("HD_VIDEO", *b"hdvd", Form::Integer(1)),
    ("COMPILATION", *b"cpil", Form::Integer(1)),
    ("GAPLESS_PLAYBACK", *b"pgap", Form::Integer(1)),
    ("TRACK", *b"trkn", Form::Position(8)),
    ("DISC", *b"disk", Form::Position(6)),
];

/// The texts of QuickTime, by the end of their type.
const QUICKTIME_NAMES: [(&str, [u8; 3]); 20] = [
    ("TITLE", *b"nam"),
    ("ARTIST", *b"ART"),
    ("ALBUM", *b"alb"),
    ("COMPOSER", *b"wrt"),
    ("DATE", *b"day"),
    ("GENRE", *b"gen"),
    ("COMMENT", *b"cmt"),
    ("COMMENT", *b"inf"),
    ("DESCRIPTION", *b"des"),
    ("COPYRIGHT", *b"cpy"),
    ("KEYWORDS", *b"key"),
    ("ENCODER", *b"too"),
    ("ENCODER", *b"swr"),
    ("ENCODER", *b"enc"),
    ("DIRECTOR", *b"dir"),
    ("PRODUCER", *b"prd"),
    ("PERFORMER", *b"prf"),
    ("MAKE", *b"mak"),
    ("MODEL", *b"mod"),
    ("LOCATION", *b"xyz"),
];

/// The texts of 3GPP.
const PHONE_NAMES: [(&str, FourCc); 7] = [
    ("TITLE", *b"titl"),
    ("AUTHOR", *b"auth"),
    ("ARTIST", *b"perf"),
    ("ALBUM", *b"albm"),
    ("GENRE", *b"gnre"),
    ("DESCRIPTION", *b"dscp"),
    ("COPYRIGHT", *b"cprt"),
];

/// Type of a picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum CoverFormat {
    /// JPEG.
    Jpeg,
    /// PNG.
    Png,
    /// Windows bitmap.
    Bmp,
}

impl CoverFormat {
    /// Returns the name of the format on the Web, such as `image/png`.
    #[must_use]
    pub const fn mime_type(self) -> &'static str {
        match self {
            Self::Jpeg => "image/jpeg",
            Self::Png => "image/png",
            Self::Bmp => "image/bmp",
        }
    }

    /// Recognizes the format of a picture.
    #[must_use]
    pub fn detect(data: &[u8]) -> Option<Self> {
        match data {
            [0xFF, 0xD8, 0xFF, ..] => Some(Self::Jpeg),
            [0x89, b'P', b'N', b'G', ..] => Some(Self::Png),
            [b'B', b'M', ..] => Some(Self::Bmp),
            _ => None,
        }
    }

    const fn number(self) -> u32 {
        match self {
            Self::Jpeg => JPEG,
            Self::Png => PNG,
            Self::Bmp => BMP,
        }
    }
}

/// A picture that programs show for a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cover<'data> {
    /// Type of the picture.
    pub format: CoverFormat,
    /// The picture, as in a file of its type.
    pub data: &'data [u8],
}

/// Returns the content of the boxes in `bytes`.
fn contents(bytes: &[u8]) -> impl Iterator<Item = (FourCc, &[u8])> {
    boxes(bytes).map(|(kind, whole)| (kind, &whole[BOX_HEADER_LEN..]))
}

/// A `meta` box.
#[derive(Debug, Clone, Copy)]
struct Meta<'a> {
    handler: FourCc,
    children: &'a [u8],
}

impl<'a> Meta<'a> {
    fn parse(content: &'a [u8]) -> Option<Self> {
        // QuickTime has no version there.
        let has_version = content.get(4..8)? != kind::HDLR;
        let children = &content[if has_version { 4 } else { 0 }..];
        let handler = find(children, kind::HDLR)?;
        Some(Self {
            handler: handler.get(8..12)?.try_into().ok()?,
            children,
        })
    }

    fn items(&self) -> impl Iterator<Item = (FourCc, &'a [u8])> {
        contents(find(self.children, kind::ILST).unwrap_or_default())
    }
}

fn find(bytes: &[u8], kind: FourCc) -> Option<&[u8]> {
    contents(bytes)
        .find(|(other, _)| *other == kind)
        .map(|(_, content)| content)
}

/// Iterates over the `meta` boxes at the end of a movie, which can be in a `udta`.
fn metas(extras: &[Vec<u8>]) -> impl Iterator<Item = Meta<'_>> {
    let all = extras.iter().flat_map(|extra| contents(extra));
    let all = all.flat_map(|(kind, content)| match kind {
        kind::META => vec![content],
        kind::UDTA => contents(content)
            .filter(|(kind, _)| *kind == kind::META)
            .map(|(_, content)| content)
            .collect(),
        _ => Vec::new(),
    });
    all.filter_map(Meta::parse)
}

/// Iterates over what is in the `udta` of a movie.
fn user_data(extras: &[Vec<u8>]) -> impl Iterator<Item = (FourCc, &[u8])> {
    let all = extras.iter().flat_map(|extra| contents(extra));
    let all = all.filter(|(kind, _)| *kind == kind::UDTA);
    all.flat_map(|(_, content)| contents(content))
}

/// Returns the type and the content of the first value of an item.
fn value_of(item: &[u8]) -> Option<(u32, &[u8])> {
    let data = find(item, kind::DATA)?;
    let kind = u32::from_be_bytes(data.get(..4)?.try_into().ok()?);
    Some((kind, data.get(8..)?))
}

/// Returns the name of a tag of iTunes, and its value.
fn read_item(kind: FourCc, item: &[u8]) -> Option<(String, String)> {
    let (value_kind, value) = value_of(item)?;
    let text = || String::from_utf8(value.to_vec()).ok().filter(|_| value_kind == TEXT);
    if kind == ANY_NAME {
        let name = find(item, kind::NAME)?.get(4..)?;
        return Some((String::from_utf8(name.to_vec()).ok()?, text()?));
    }
    let (name, _, form) = NAMES.iter().find(|(_, other, _)| *other == kind)?;
    let value = match form {
        Form::Text => text()?,
        Form::Integer(_) => {
            let bytes = value.get(..value.len().min(8))?;
            let number = bytes.iter().fold(0u64, |number, byte| number << 8 | u64::from(*byte));
            number.to_string()
        }
        Form::Position(_) => {
            let number = |at| Some(u16::from_be_bytes([*value.get(at)?, *value.get(at + 1)?]));
            match (number(2)?, number(4).unwrap_or(0)) {
                (position, 0) => position.to_string(),
                (position, count) => format!("{position}/{count}"),
            }
        }
    };
    Some((name.to_string(), value))
}

/// Returns a text of a `udta`.
fn read_old_text(kind: FourCc, content: &[u8]) -> Option<(&'static str, String)> {
    let (name, text) = match kind {
        [0xA9, end @ ..] => {
            let (name, _) = QUICKTIME_NAMES.iter().find(|(_, other)| *other == end)?;
            let len = usize::from(u16::from_be_bytes([*content.first()?, *content.get(1)?]));
            (*name, content.get(4..)?.get(..len)?)
        }
        _ => {
            let (name, _) = PHONE_NAMES.iter().find(|(_, other)| *other == kind)?;
            let text = content.get(6..)?;
            (*name, text.strip_suffix(&[0]).unwrap_or(text))
        }
    };
    let text = match text {
        [0xFE, 0xFF, rest @ ..] => {
            let units: Vec<_> = rest
                .chunks_exact(2)
                .map(|unit| u16::from_be_bytes([unit[0], unit[1]]))
                .collect();
            String::from_utf16(&units).ok()?
        }
        _ => String::from_utf8(text.to_vec()).ok()?,
    };
    Some((name, text))
}

/// Returns the tags of a file, from the boxes at the end of its `moov`. Each name is there once.
pub(super) fn read_tags(extras: &[Vec<u8>]) -> Vec<(String, String)> {
    let mut tags: Vec<(String, String)> = Vec::new();
    let mut add = |name: String, value: String| {
        let is_known = tags.iter().any(|(other, _)| other.eq_ignore_ascii_case(&name));
        if !is_known && !name.is_empty() && tags.len() < MAX_ITEMS {
            tags.push((name, value));
        }
    };
    for meta in metas(extras).filter(|meta| meta.handler == NAME_SPACE) {
        let names = find(meta.children, kind::KEYS).and_then(|names| names.get(8..));
        let names: Vec<_> = contents(names.unwrap_or_default()).take(MAX_ITEMS).collect();
        for (number, item) in meta.items() {
            let position = usize::try_from(u32::from_be_bytes(number)).unwrap_or(0);
            let name = position.checked_sub(1).and_then(|position| names.get(position));
            let Some((_, name)) = name.filter(|(space, _)| *space == NAME_SPACE) else {
                continue;
            };
            let value = value_of(item).filter(|(kind, _)| *kind == TEXT);
            let text = |bytes: &[u8]| String::from_utf8(bytes.to_vec()).ok();
            if let Some((name, value)) = text(name).zip(value.and_then(|(_, value)| text(value))) {
                add(name, value);
            }
        }
    }
    for meta in metas(extras).filter(|meta| meta.handler == OLD_HANDLER) {
        for (name, value) in meta.items().filter_map(|(kind, item)| read_item(kind, item)) {
            add(name, value);
        }
    }
    for (name, value) in user_data(extras).filter_map(|(kind, content)| read_old_text(kind, content)) {
        add(name.to_owned(), value);
    }
    tags
}

/// Returns the covers of a file, from the same boxes.
pub(super) fn read_covers(extras: &[Vec<u8>]) -> Vec<Cover<'_>> {
    let items = metas(extras).filter(|meta| meta.handler == OLD_HANDLER);
    let items = items.flat_map(|meta| meta.items()).filter(|(kind, _)| *kind == COVER);
    let values = items.flat_map(|(_, item)| contents(item).filter(|(kind, _)| *kind == kind::DATA));
    let covers = values.filter_map(|(_, value)| {
        let kind = u32::from_be_bytes(value.get(..4)?.try_into().ok()?);
        let data = value.get(8..)?;
        // The type is wrong in some files.
        let format = CoverFormat::detect(data).or(match kind {
            JPEG => Some(CoverFormat::Jpeg),
            PNG => Some(CoverFormat::Png),
            BMP => Some(CoverFormat::Bmp),
            _ => None,
        })?;
        Some(Cover { format, data })
    });
    covers.take(MAX_ITEMS).collect()
}

/// Writes an item with one value.
fn put_item(out: &mut Vec<u8>, kind: FourCc, value_kind: u32, value: &[u8]) {
    put_box(out, kind, |out| put_value(out, value_kind, value));
}

fn put_value(out: &mut Vec<u8>, kind: u32, value: &[u8]) {
    put_box(out, kind::DATA, |out| {
        put_u32(out, kind);
        put_u32(out, 0); // Language.
        out.extend_from_slice(value);
    });
}

fn put_tag(out: &mut Vec<u8>, name: &str, value: &str) {
    let known = NAMES.iter().find(|(other, ..)| other.eq_ignore_ascii_case(name));
    let parse = |text: &str| text.trim().parse::<u16>().ok();
    match known {
        Some((_, kind, Form::Text)) => return put_item(out, *kind, TEXT, value.as_bytes()),
        Some((_, kind, Form::Integer(len))) => {
            let bytes = value.trim().parse::<u32>().ok().map(u32::to_be_bytes);
            let bytes = bytes.as_ref().map(|bytes| bytes.split_at(4 - len));
            if let Some((_, number)) = bytes.filter(|(rest, _)| rest.iter().all(|byte| *byte == 0)) {
                return put_item(out, *kind, INTEGER, number);
            }
        }
        Some((_, kind, Form::Position(len))) => {
            let (position, count) = value.split_once('/').unwrap_or((value, "0"));
            if let Some((position, count)) = parse(position).zip(parse(count)) {
                let mut bytes = Vec::new();
                [0, position, count, 0]
                    .iter()
                    .for_each(|value| put_u16(&mut bytes, *value));
                return put_item(out, *kind, 0, &bytes[..*len]);
            }
        }
        None => {}
    }
    // Any other name, or a value that is not a number.
    put_box(out, ANY_NAME, |out| {
        put_full_box(out, *b"mean", 0, 0, |out| out.extend_from_slice(b"com.apple.iTunes"));
        put_full_box(out, kind::NAME, 0, 0, |out| out.extend_from_slice(name.as_bytes()));
        put_value(out, TEXT, value.as_bytes());
    });
}

/// Replaces the tags, or the covers, or both. The other boxes do not change, nor the items that are not tags.
pub(super) fn replace(extras: &mut Vec<Vec<u8>>, tags: Option<&[(String, String)]>, covers: Option<&[Cover<'_>]>) {
    let is_kept = |kind: FourCc, item: &[u8]| match kind {
        COVER => covers.is_none(),
        kind => tags.is_none() || read_item(kind, item).is_none(),
    };
    let mut items = Vec::new();
    for (name, value) in tags.unwrap_or_default() {
        put_tag(&mut items, name, value);
    }
    let covers = covers.unwrap_or_default();
    if !covers.is_empty() {
        put_box(&mut items, COVER, |out| {
            for cover in covers {
                put_value(out, cover.format.number(), cover.data);
            }
        });
    }
    let old = metas(extras).filter(|meta| meta.handler == OLD_HANDLER);
    for (kind, item) in old.flat_map(|meta| meta.items()) {
        if is_kept(kind, item) {
            put_box(&mut items, kind, |out| out.extend_from_slice(item));
        }
    }

    // What stays of each box, without the lists that are replaced.
    let is_list = |kind: FourCc, content: &[u8]| {
        let handler = Meta::parse(content)
            .filter(|_| kind == kind::META)
            .map(|meta| meta.handler);
        handler == Some(OLD_HANDLER) || handler == Some(NAME_SPACE) && tags.is_some()
    };
    let is_removed = |kind: FourCc, content: &[u8]| {
        is_list(kind, content) || tags.is_some() && read_old_text(kind, content).is_some()
    };
    let mut kept = Vec::new();
    let mut others = Vec::new();
    for (kind, whole) in extras.iter().flat_map(|extra| boxes(extra)) {
        let content = &whole[BOX_HEADER_LEN..];
        match kind {
            kind::UDTA => {
                let children = boxes(content).filter(|(kind, child)| !is_removed(*kind, &child[BOX_HEADER_LEN..]));
                children.for_each(|(_, child)| others.extend_from_slice(child));
            }
            _ if is_list(kind, content) => {}
            _ => kept.push(whole.to_vec()),
        }
    }
    let mut data = Vec::new();
    put_box(&mut data, kind::UDTA, |out| {
        if !items.is_empty() {
            put_full_box(out, kind::META, 0, 0, |out| {
                put_handler(out, OLD_HANDLER, *b"appl");
                put_box(out, kind::ILST, |out| out.extend_from_slice(&items));
            });
        }
        out.extend_from_slice(&others);
    });
    if data.len() > BOX_HEADER_LEN {
        // FFmpeg would expect the names of the other form after it, so this must come first.
        kept.insert(0, data);
    }
    *extras = kept;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tags::put_tags;

    fn to_tags(tags: &[(&str, &str)]) -> Vec<(String, String)> {
        let to_owned = |(name, value): &(&str, &str)| ((*name).to_owned(), (*value).to_owned());
        tags.iter().map(to_owned).collect()
    }

    #[test]
    fn tags_and_covers_are_the_same_after_writing() {
        let tags = to_tags(&[
            ("TITLE", "Été 漢"),
            ("track", "3/12"),
            ("DISC", "2"),
            ("SEASON_NUMBER", "70000"),
            ("BPM", "fast"),
            ("MEDIA_TYPE", "300"),
            ("Any name", ""),
        ]);
        let png = [0x89, b'P', b'N', b'G', 1, 2];
        let covers = [
            Cover {
                format: CoverFormat::Png,
                data: &png,
            },
            Cover {
                format: CoverFormat::Jpeg,
                data: &[1],
            },
        ];
        let mut extras = vec![];
        replace(&mut extras, Some(&tags), Some(&covers));
        let mut expected = tags;
        expected[1].0 = "TRACK".to_owned();
        assert_eq!(read_tags(&extras), expected);
        assert_eq!(read_covers(&extras), covers);

        // The covers stay when only the tags change, and the other way round.
        replace(&mut extras, Some(&to_tags(&[("ARTIST", "A")])), None);
        assert_eq!(read_tags(&extras), to_tags(&[("ARTIST", "A")]));
        assert_eq!(read_covers(&extras), covers);
        replace(&mut extras, None, Some(&covers[1..]));
        assert_eq!(read_tags(&extras), to_tags(&[("ARTIST", "A")]));
        assert_eq!(read_covers(&extras), covers[1..]);
        replace(&mut extras, Some(&[]), Some(&[]));
        assert_eq!(extras, Vec::<Vec<u8>>::new());
    }

    #[test]
    fn all_the_forms_are_read_and_replaced() {
        let mut extras = Vec::new();
        let mut recording = Vec::new();
        put_tags(&mut recording, &to_tags(&[("TITLE", "New"), ("Key", "Value")]));
        extras.push(recording);
        let mut old = Vec::new();
        put_box(&mut old, kind::UDTA, |out| {
            put_box(out, *b"\xA9nam", |out| out.extend_from_slice(b"\0\x03\x55\xC4Old"));
            put_box(out, *b"\xA9mak", |out| {
                out.extend_from_slice(b"\0\x02\x55\xC4Me and more")
            });
            put_box(out, *b"auth", |out| {
                out.extend_from_slice(b"\0\0\0\0\x55\xC4\xFE\xFF\0A\x6F\x22");
            });
            put_box(out, *b"free", |out| out.push(7));
        });
        extras.push(old);
        assert_eq!(
            read_tags(&extras),
            to_tags(&[("Key", "Value"), ("TITLE", "New"), ("MAKE", "Me"), ("AUTHOR", "A漢")])
        );
        replace(&mut extras, Some(&to_tags(&[("TITLE", "Last")])), None);
        assert_eq!(read_tags(&extras), to_tags(&[("TITLE", "Last")]));
        assert!(extras.concat().ends_with(b"\0\0\0\x09free\x07"));
    }

    #[test]
    fn damaged_boxes_are_ignored() {
        let mut extras = Vec::new();
        let cover = Cover {
            format: CoverFormat::Bmp,
            data: b"BM",
        };
        let tags = to_tags(&[("TITLE", "One"), ("TRACK", "1"), ("X", "Y")]);
        replace(&mut extras, Some(&tags), Some(&[cover]));
        let bytes = extras.concat();
        for at in 0..bytes.len() {
            for value in [0, 1, 0xFF] {
                let mut damaged = bytes.clone();
                damaged[at] = value;
                for end in [at, bytes.len()] {
                    let mut extras = vec![damaged[..end].to_vec()];
                    let _ = (read_tags(&extras), read_covers(&extras));
                    replace(&mut extras, Some(&tags), None);
                    assert_eq!(read_tags(&extras).len(), 3);
                }
            }
        }
    }
}
