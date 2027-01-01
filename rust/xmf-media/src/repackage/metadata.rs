//! Languages, tags and dates, which both types of files have in another form.

use xmf_mp4::file::{language_code, TrackRole};
use xmf_webm::{SegmentHeader, SimpleTag, Tag, Track};

/// Seconds from 1970, where the dates here start, to 2001, where those of Matroska do.
const SECONDS_TO_2001: i64 = 978_307_200;

const SECOND_NS: i64 = 1_000_000_000;

/// Limit on the number of tags.
const MAX_TAGS: usize = 1024;

/// The languages that have two codes of three letters. Matroska has the first one, and MP4 the second one.
const LANGUAGES: [(&str, &str); 20] = [
    ("alb", "sqi"),
    ("arm", "hye"),
    ("baq", "eus"),
    ("bur", "mya"),
    ("chi", "zho"),
    ("cze", "ces"),
    ("dut", "nld"),
    ("fre", "fra"),
    ("geo", "kat"),
    ("ger", "deu"),
    ("gre", "ell"),
    ("ice", "isl"),
    ("mac", "mkd"),
    ("mao", "mri"),
    ("may", "msa"),
    ("per", "fas"),
    ("rum", "ron"),
    ("slo", "slk"),
    ("tib", "bod"),
    ("wel", "cym"),
];

/// Code of a language that is not known.
const UNKNOWN: &str = "und";

/// Names of tags in Matroska files that are not those of the MP4 part.
const NAMES: [(&str, &str); 4] = [
    ("DATE_RELEASED", "DATE"),
    ("DATE_RECORDED", "DATE"),
    ("PART_NUMBER", "TRACK"),
    ("LEAD_PERFORMER", "ARTIST"),
];

/// Returns for whom a track of a Matroska file is. MP4 files cannot tell that a language is the original one.
///
/// Only a reader that gives [all](xmf_webm::Reader::new_complete) that the file has tells more than whether it is forced.
pub(super) fn roles_to_mp4(track: &Track) -> Vec<TrackRole> {
    let purpose = &track.purpose;
    let is_set = |flag: Option<bool>| flag == Some(true);
    [
        (track.is_forced, TrackRole::Forced),
        (is_set(purpose.hearing_impaired), TrackRole::HearingImpaired),
        (
            is_set(purpose.visual_impaired) || is_set(purpose.text_descriptions),
            TrackRole::VisualImpaired,
        ),
        (is_set(purpose.commentary), TrackRole::Commentary),
    ]
    .into_iter()
    .filter(|(is_set, _)| *is_set)
    .map(|(_, role)| role)
    .collect()
}

/// Sets for whom a track of a Matroska file is.
pub(super) fn set_roles(track: &mut Track, roles: &[TrackRole]) {
    for role in roles {
        match role {
            TrackRole::Forced => track.is_forced = true,
            TrackRole::HearingImpaired => track.purpose.hearing_impaired = Some(true),
            TrackRole::VisualImpaired => track.purpose.visual_impaired = Some(true),
            TrackRole::Commentary => track.purpose.commentary = Some(true),
            TrackRole::Dubbed => track.purpose.original = Some(false),
            _ => {}
        }
    }
}

/// Returns the language of a track of a Matroska file, for an MP4 file.
pub(super) fn language_to_mp4(track: &Track) -> Option<String> {
    let text = |bytes: &Option<Vec<u8>>| {
        let text = std::str::from_utf8(bytes.as_deref()?).ok()?;
        let is_valid =
            (2..=64).contains(&text.len()) && text.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-');
        (is_valid && text != UNKNOWN).then(|| text.to_owned())
    };
    text(&track.language_bcp47).or_else(|| {
        let language = text(&track.language)?;
        let other = LANGUAGES.iter().find(|(first, _)| *first == language);
        Some(other.map_or(language, |(_, second)| (*second).to_owned()))
    })
}

/// Sets the language of a track of a Matroska file from the one of an MP4 file.
pub(super) fn set_language(track: &mut Track, language: Option<&str>) {
    let language = language.unwrap_or(UNKNOWN);
    let is_short = language.len() == 3 && language.bytes().all(|byte| byte.is_ascii_lowercase());
    let code = language_code(language).unwrap_or(UNKNOWN);
    let other = LANGUAGES.iter().find(|(_, second)| *second == code);
    track.language = Some(other.map_or(code, |(first, _)| first).as_bytes().to_vec());
    track.language_bcp47 = (!is_short).then(|| language.as_bytes().to_vec());
}

/// Returns the tags of a Matroska file that are about the whole file, and its title.
pub(super) fn tags_to_mp4(header: &SegmentHeader) -> Vec<(String, String)> {
    const WHOLE_FILE: u64 = 50;

    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    let mut tags: Vec<(String, String)> = Vec::new();
    let mut add = |name: String, value: String| {
        let is_new = tags.iter().all(|(other, _)| *other != name);
        if is_new && !name.is_empty() && !value.is_empty() && tags.len() < MAX_TAGS {
            tags.push((name, value));
        }
    };
    if let Some(title) = &header.title {
        add("TITLE".to_owned(), text(title));
    }
    let mut groups: Vec<&Tag> = header.tags.iter().filter(|tag| tag.targets.is_empty()).collect();
    // A name can be in several groups: the one about the whole file is the best.
    groups.sort_by_key(|tag| tag.level.unwrap_or(WHOLE_FILE) != WHOLE_FILE);
    let simple_tags = groups.iter().flat_map(|tag| &tag.simple_tags);
    for tag in simple_tags.filter(|tag| tag.binary.is_none() && !is_statistic(&tag.name)) {
        let name = text(&tag.name);
        let known = NAMES.iter().find(|(other, _)| *other == name);
        add(known.map_or(name, |(_, name)| (*name).to_owned()), text(&tag.value));
    }
    tags
}

/// Tells whether a tag counts what is in the file, which is no longer right in a copy.
fn is_statistic(name: &[u8]) -> bool {
    name.starts_with(b"_STATISTICS_")
        || [&b"BPS"[..], b"DURATION", b"NUMBER_OF_FRAMES", b"NUMBER_OF_BYTES"].contains(&name)
}

/// Adds the tags of an MP4 file to the header of a Matroska file.
pub(super) fn add_tags(header: &mut SegmentHeader, tags: &[(String, String)]) {
    let mut group = Tag::default();
    for (name, value) in tags {
        if name == "TITLE" && header.title.is_none() {
            header.title = Some(value.clone().into_bytes());
            continue;
        }
        group.simple_tags.push(SimpleTag {
            name: name.clone().into_bytes(),
            value: value.clone().into_bytes(),
            ..SimpleTag::default()
        });
    }
    if !group.simple_tags.is_empty() {
        header.tags.push(group);
    }
}

/// Converts a date of a Matroska file, in nanoseconds since 2001, to seconds since 1970.
pub(super) fn date_to_mp4(date_ns: i64) -> i64 {
    date_ns.div_euclid(SECOND_NS) + SECONDS_TO_2001
}

/// Converts a date in seconds since 1970 to the one of a Matroska file, if it can have it.
pub(super) fn date_to_matroska(date: i64) -> Option<i64> {
    date.checked_sub(SECONDS_TO_2001)?.checked_mul(SECOND_NS)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)] // A panic is how a test fails.
mod tests {
    use super::*;

    #[test]
    fn languages_are_the_same_in_both() {
        for (language, short, long) in [
            (Some("fra"), "fre", None),
            (Some("jpn"), "jpn", None),
            (Some("fr-CA"), "fre", Some("fr-CA")),
            (Some("pt"), "por", Some("pt")),
            (Some("x-other"), "und", Some("x-other")),
            (None, "und", None),
        ] {
            let mut track = Track::srt();
            set_language(&mut track, language);
            assert_eq!(track.language.as_deref(), Some(short.as_bytes()));
            assert_eq!(track.language_bcp47.as_deref(), long.map(str::as_bytes));
            assert_eq!(language_to_mp4(&track).as_deref(), language);
        }
        let mut track = Track::srt();
        assert_eq!(language_to_mp4(&track), None);
        track.language = Some(b"\xFF\xFF\xFF".to_vec());
        assert_eq!(language_to_mp4(&track), None);
    }

    #[test]
    fn tags_are_about_the_whole_file() {
        let mut header = SegmentHeader::new("test");
        header.title = Some(b"Title".to_vec());
        let mut part = Tag::new("PART_NUMBER", "3");
        part.level = Some(30);
        part.simple_tags.extend(Tag::new("TITLE", "Other").simple_tags);
        header.tags = vec![part, Tag::new("BPS", "1000"), Tag::new("ARTIST", "Someone")];
        let tags = tags_to_mp4(&header);
        let expected = [("TITLE", "Title"), ("ARTIST", "Someone"), ("TRACK", "3")];
        assert_eq!(tags, expected.map(|(name, value)| (name.to_owned(), value.to_owned())));

        let mut copy = SegmentHeader::new("test");
        add_tags(&mut copy, &tags);
        assert_eq!(copy.title, header.title);
        assert_eq!(tags_to_mp4(&copy), tags);
    }

    #[test]
    fn dates_are_the_same_in_both() {
        let date = 1_798_675_200; // 2026-12-31
        assert_eq!(date_to_mp4(date_to_matroska(date).unwrap()), date);
        assert_eq!(date_to_mp4(-1), SECONDS_TO_2001 - 1);
        assert_eq!(date_to_matroska(i64::MAX), None);
    }
}
