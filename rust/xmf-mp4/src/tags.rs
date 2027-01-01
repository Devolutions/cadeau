//! Tags of a file: texts that have a name.
//!
//! They are in a `meta` box with any name, which FFmpeg and QuickTime read. The title and the comment are in the older form of
//! iTunes, the only one that Windows reads. They are not in both, because FFmpeg would show them twice.

use crate::boxes::{kind, put_box, put_full_box, put_u32, to_u32, FourCc};
use crate::file::CoverFormat;

/// Type of the names that can be anything, and of the handler that reads them.
pub(crate) const NAME_SPACE: FourCc = *b"mdta";

/// Type of the handler of the older form.
pub(crate) const OLD_HANDLER: FourCc = *b"mdir";

/// Kind of the covers, which are in the older form too.
pub(crate) const COVER: FourCc = *b"covr";

/// Type of a value in UTF-8.
pub(crate) const TEXT: u32 = 1;

/// The names that are in the older form.
pub(crate) const OLD_NAMES: [(&str, FourCc); 2] = [("TITLE", *b"\xA9nam"), ("COMMENT", *b"\xA9cmt")];

/// Writes the boxes at the end of a `moov`. Each name is there once.
pub(crate) fn put_tags(out: &mut Vec<u8>, tags: &[(String, String)], covers: &[(CoverFormat, Vec<u8>)]) {
    let old_tags: Vec<_> = OLD_NAMES
        .iter()
        .filter_map(|(name, kind)| {
            let (_, value) = tags.iter().find(|(other, _)| other == name)?;
            Some((*kind, value))
        })
        .collect();
    if !old_tags.is_empty() || !covers.is_empty() {
        // FFmpeg would expect the names of the other form after it, so this must come first.
        put_box(out, kind::UDTA, |out| {
            put_full_box(out, kind::META, 0, 0, |out| {
                put_handler(out, OLD_HANDLER, *b"appl");
                put_box(out, kind::ILST, |out| {
                    put_texts(out, &old_tags);
                    if !covers.is_empty() {
                        put_box(out, COVER, |out| {
                            for (format, data) in covers {
                                put_value(out, format.number(), data);
                            }
                        });
                    }
                });
            });
        });
    }
    let is_old = |name: &str| OLD_NAMES.iter().any(|(old, _)| *old == name);
    let tags: Vec<_> = tags.iter().filter(|(name, _)| !is_old(name)).collect();
    if !tags.is_empty() {
        put_full_box(out, kind::META, 0, 0, |out| {
            put_handler(out, NAME_SPACE, [0; 4]);
            put_full_box(out, kind::KEYS, 0, 0, |out| {
                put_u32(out, to_u32(tags.len()));
                for (name, _) in &tags {
                    put_box(out, NAME_SPACE, |out| out.extend_from_slice(name.as_bytes()));
                }
            });
            let numbers = (1u32..).map(u32::to_be_bytes);
            let values: Vec<_> = numbers.zip(tags.iter().map(|(_, value)| value)).collect();
            put_box(out, kind::ILST, |out| put_texts(out, &values));
        });
    }
}

pub(crate) fn put_handler(out: &mut Vec<u8>, handler: FourCc, manufacturer: FourCc) {
    put_full_box(out, kind::HDLR, 0, 0, |out| {
        put_u32(out, 0);
        out.extend_from_slice(&handler);
        out.extend_from_slice(&manufacturer);
        out.extend_from_slice(&[0; 9]);
    });
}

fn put_texts(out: &mut Vec<u8>, values: &[(FourCc, &String)]) {
    for (kind, value) in values {
        put_box(out, *kind, |out| put_value(out, TEXT, value.as_bytes()));
    }
}

/// Writes a value, whose type is a number of QuickTime.
pub(crate) fn put_value(out: &mut Vec<u8>, kind: u32, value: &[u8]) {
    put_box(out, kind::DATA, |out| {
        put_u32(out, kind);
        put_u32(out, 0); // Language.
        out.extend_from_slice(value);
    });
}
