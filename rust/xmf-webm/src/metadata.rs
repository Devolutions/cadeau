//! Chapters and tags.

use crate::ebml::{id, put_bytes, put_master, put_uint};
use crate::header::{random_uid, OtherElement, SegmentHeader, TrackNumber};
use crate::parse::{valid, AnySource, Detail, Element, ParseError, Result};
use crate::MuxError;

/// What an empty tag or chapter costs in memory, to count it against the limit on metadata.
pub(crate) const ITEM_OVERHEAD: u64 = 128;

/// Tags inside tags are ignored below this level.
const MAX_TAG_DEPTH: usize = 8;

/// Named moment of a file. Players show them as marks to seek to.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct Chapter {
    /// Unique ID, for the tags about this chapter. A random one is used when it is absent.
    pub uid: Option<u64>,
    /// ID as text, such as the identifier of a cue in a WebVTT file.
    pub string_uid: Option<Vec<u8>>,
    /// Start, in nanoseconds.
    pub start_ns: u64,
    /// End, in nanoseconds. Without it, the chapter ends where the next one starts.
    pub end_ns: Option<u64>,
    /// Title, in one language or more.
    pub titles: Vec<ChapterTitle>,
    /// Whether players should not show the chapter. As for the next ones, only Matroska files have this.
    pub is_hidden: bool,
    /// Whether players must skip the chapter, in a list that is [ordered](crate::Edition::is_ordered).
    pub is_disabled: bool,
    /// Chapters inside this one. In a WebM file, they are written after it.
    pub chapters: Vec<Chapter>,
    /// Settings that this crate does not know.
    pub other_elements: Vec<OtherElement>,
}

/// Title of a chapter in one language.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ChapterTitle {
    /// Title, as UTF-8.
    pub text: Vec<u8>,
    /// Language, as three letters of ISO 639-2 such as `fre`. Readers assume English when it is absent.
    pub language: Option<Vec<u8>>,
    /// Language, as a BCP 47 tag such as `fr-CA`. Recent readers prefer it to [`language`](Self::language).
    pub language_bcp47: Option<Vec<u8>>,
    /// Countries where the title is used, as domains of the Internet such as `ca`. A BCP 47 tag is better.
    pub countries: Vec<Vec<u8>>,
}

impl Chapter {
    /// Creates a chapter that lasts until the next one.
    #[must_use]
    pub fn new(start_ns: u64, title: &str) -> Self {
        Self {
            start_ns,
            titles: vec![ChapterTitle {
                text: title.as_bytes().to_vec(),
                ..ChapterTitle::default()
            }],
            ..Self::default()
        }
    }

    /// Sets the start, and ignores an end that is before.
    pub(crate) fn starting_at(self, start_ns: u64) -> Self {
        Self {
            start_ns,
            end_ns: self.end_ns.filter(|end_ns| *end_ns >= start_ns),
            ..self
        }
    }

    pub(crate) fn validate(&self) -> Result<(), MuxError> {
        if self.end_ns.is_some_and(|end_ns| end_ns < self.start_ns) {
            return Err(MuxError::InvalidHeader("a chapter ends before it starts"));
        }
        let last_ns = self.end_ns.unwrap_or(self.start_ns);
        if i64::try_from(last_ns).is_err() {
            return Err(MuxError::InvalidHeader("the time of a chapter is too large"));
        }
        self.chapters.iter().try_for_each(Self::validate)
    }

    /// Writes what WebM allows, without the element around it.
    pub(crate) fn write_contents(&self, out: &mut Vec<u8>) {
        put_uint(out, id::CHAPTER_UID, self.uid.unwrap_or_else(random_uid));
        if let Some(uid) = &self.string_uid {
            put_bytes(out, id::CHAPTER_STRING_UID, uid);
        }
        put_uint(out, id::CHAPTER_TIME_START, self.start_ns);
        if let Some(end_ns) = self.end_ns {
            put_uint(out, id::CHAPTER_TIME_END, end_ns);
        }
        for title in &self.titles {
            put_master(out, id::CHAPTER_DISPLAY, |out| {
                put_bytes(out, id::CHAP_STRING, &title.text);
                let default: &[u8] = if title.language_bcp47.is_some() { b"und" } else { b"eng" };
                // This element is mandatory, even for English.
                put_bytes(out, id::CHAP_LANGUAGE, title.language.as_deref().unwrap_or(default));
                if let Some(language) = &title.language_bcp47 {
                    put_bytes(out, id::CHAP_LANGUAGE_BCP47, language);
                }
                for country in &title.countries {
                    put_bytes(out, id::CHAP_COUNTRY, country);
                }
            });
        }
    }
}

/// Group of tags about the same thing.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Tag {
    /// What the tags are about. When there is nothing here, this is the whole file.
    pub targets: Vec<TagTarget>,
    /// Level of what the tags are about, such as 50 for a movie or an album and 30 for a part of it. The default is 50.
    pub level: Option<u64>,
    /// Name of the level, such as `MOVIE` or `CHAPTER`.
    pub level_name: Option<Vec<u8>>,
    /// Names and values of the group.
    pub simple_tags: Vec<SimpleTag>,
}

/// Part of a file that tags are about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum TagTarget {
    /// A track.
    Track(TrackNumber),
    /// The chapter with this [ID](Chapter::uid).
    Chapter(u64),
    /// The list of chapters with this [ID](crate::Edition::uid). Only Matroska files have this.
    Edition(u64),
    /// The attached file with this [ID](crate::Attachment::uid). Only Matroska files have this.
    Attachment(u64),
}

/// Name and value, as UTF-8.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimpleTag {
    /// What the tag describes, such as `TITLE`.
    pub name: Vec<u8>,
    /// Text of the tag. It is not used when there is [binary data](Self::binary).
    pub value: Vec<u8>,
    /// Data of a tag that is not text.
    pub binary: Option<Vec<u8>>,
    /// Language, as three letters of ISO 639-2 such as `fre`. It is unknown when it is absent.
    pub language: Option<Vec<u8>>,
    /// Language, as a BCP 47 tag such as `fr-CA`. Recent readers prefer it to [`language`](Self::language).
    pub language_bcp47: Option<Vec<u8>>,
    /// Whether this is the language to prefer, among the tags with the same name. This is the default.
    pub is_default: bool,
    /// Tags about this one.
    pub simple_tags: Vec<SimpleTag>,
}

impl Default for SimpleTag {
    fn default() -> Self {
        Self {
            name: Vec::new(),
            value: Vec::new(),
            binary: None,
            language: None,
            language_bcp47: None,
            is_default: true,
            simple_tags: Vec::new(),
        }
    }
}

impl Tag {
    /// Creates a tag about the whole file.
    #[must_use]
    pub fn new(name: &str, value: &str) -> Self {
        Self {
            simple_tags: vec![SimpleTag {
                name: name.as_bytes().to_vec(),
                value: value.as_bytes().to_vec(),
                ..SimpleTag::default()
            }],
            ..Self::default()
        }
    }

    /// The tracks of the header must have IDs.
    fn write(&self, out: &mut Vec<u8>, header: &SegmentHeader) {
        put_master(out, id::TAG, |out| {
            // libwebm never writes this element.
            if !self.targets.is_empty() || self.level.is_some() || self.level_name.is_some() {
                put_master(out, id::TARGETS, |out| {
                    if let Some(level) = self.level {
                        put_uint(out, id::TARGET_TYPE_VALUE, level);
                    }
                    if let Some(name) = &self.level_name {
                        put_bytes(out, id::TARGET_TYPE, name);
                    }
                    for target in &self.targets {
                        match target {
                            TagTarget::Track(number) => {
                                if let Some(uid) = header.track(*number).and_then(|track| track.uid) {
                                    put_uint(out, id::TAG_TRACK_UID, uid);
                                }
                            }
                            TagTarget::Chapter(uid) => put_uint(out, id::TAG_CHAPTER_UID, *uid),
                            TagTarget::Edition(_) | TagTarget::Attachment(_) if header.is_webm() => {}
                            TagTarget::Edition(uid) => put_uint(out, id::TAG_EDITION_UID, *uid),
                            TagTarget::Attachment(uid) => put_uint(out, id::TAG_ATTACHMENT_UID, *uid),
                        }
                    }
                });
            }
            for tag in &self.simple_tags {
                tag.write(out);
            }
        });
    }

    pub(crate) fn validate(&self, header: &SegmentHeader) -> Result<(), MuxError> {
        self.targets.iter().try_for_each(|target| match target {
            TagTarget::Track(number) if header.track(*number).is_none() => Err(MuxError::UnknownTrack(*number)),
            _ => Ok(()),
        })
    }
}

impl SimpleTag {
    fn write(&self, out: &mut Vec<u8>) {
        put_master(out, id::SIMPLE_TAG, |out| {
            put_bytes(out, id::TAG_NAME, &self.name);
            if let Some(language) = &self.language {
                put_bytes(out, id::TAG_LANGUAGE, language);
            }
            if let Some(language) = &self.language_bcp47 {
                put_bytes(out, id::TAG_LANGUAGE_BCP47, language);
            }
            if !self.is_default {
                put_uint(out, id::TAG_DEFAULT, 0);
            }
            match &self.binary {
                Some(data) => put_bytes(out, id::TAG_BINARY, data),
                None => put_bytes(out, id::TAG_STRING, &self.value),
            }
            for tag in &self.simple_tags {
                tag.write(out);
            }
        });
    }
}

/// Writes tags. The tracks of the header must have IDs.
pub(crate) fn put_tags(out: &mut Vec<u8>, tags: &[Tag], header: &SegmentHeader) {
    let is_webm = header.is_webm();
    let is_kept = |target: &TagTarget| !is_webm || matches!(target, TagTarget::Track(_) | TagTarget::Chapter(_));
    put_master(out, id::TAGS, |out| {
        for tag in tags {
            if !tag.targets.is_empty() && !tag.targets.iter().any(is_kept) {
                continue;
            }
            tag.write(out, header);
        }
    });
}

/// Tag whose tracks are not known yet.
#[derive(Debug)]
pub(crate) struct InputTag {
    tag: Tag,
    track_uids: Vec<u64>,
    /// Whether it is about something that this crate ignores, such as an attachment.
    has_unknown_target: bool,
}

/// Finds the tracks of the tags. Those about something that is not in `header` are left out.
pub(crate) fn resolve_tags(tags: Vec<InputTag>, header: &SegmentHeader) -> Vec<Tag> {
    let resolve = |mut input: InputTag| {
        let has_target = !input.track_uids.is_empty() || !input.tag.targets.is_empty() || input.has_unknown_target;
        let tracks = input.track_uids.iter().filter_map(|uid| header.track_with_uid(*uid));
        input.tag.targets.extend(tracks.map(TagTarget::Track));
        let is_kept = !has_target || !input.tag.targets.is_empty();
        is_kept.then_some(input.tag)
    };
    tags.into_iter().filter_map(resolve).collect()
}

pub(crate) fn read_tags(source: &mut AnySource<'_>, parent: Element, detail: Detail) -> Result<Vec<InputTag>> {
    let mut tags = Vec::new();
    let mut position = parent.start;
    while position < parent.end {
        let element = source.child(position, parent.end)?;
        if element.id == id::TAG && element.len() > 0 {
            source.charge_metadata(position, ITEM_OVERHEAD)?;
            let tag = read_tag(source, element, detail);
            if detail == Detail::Libxmf {
                tags.push(tag?);
            } else if let Some(tag) = valid(tag)?.filter(|tag| !tag.tag.simple_tags.is_empty()) {
                tags.push(tag);
            }
        }
        position = element.end;
    }
    Ok(tags)
}

fn read_tag(source: &mut AnySource<'_>, parent: Element, detail: Detail) -> Result<InputTag> {
    let mut tag = InputTag {
        tag: Tag::default(),
        track_uids: Vec::new(),
        has_unknown_target: false,
    };
    let mut position = parent.start;
    while position < parent.end {
        let element = source.child(position, parent.end)?;
        match element.id {
            id::SIMPLE_TAG if element.len() > 0 => {
                let simple_tag = read_simple_tag(source, element, detail, 1);
                if detail == Detail::Libxmf {
                    tag.tag.simple_tags.push(simple_tag?);
                } else {
                    tag.tag.simple_tags.extend(valid(simple_tag)?);
                }
            }
            id::TARGETS if detail >= Detail::All => read_targets(source, element, &mut tag, detail)?,
            _ => {}
        }
        position = element.end;
    }
    Ok(tag)
}

fn read_targets(source: &mut AnySource<'_>, parent: Element, tag: &mut InputTag, detail: Detail) -> Result<()> {
    let mut position = parent.start;
    while position < parent.end {
        let element = source.child(position, parent.end)?;
        // An ID of 0 means all of them, thus the whole file.
        match element.id {
            id::TARGET_TYPE_VALUE => tag.tag.level = valid(source.uint(element))?,
            id::TARGET_TYPE => tag.tag.level_name = Some(source.text(element)?).filter(|name| !name.is_empty()),
            id::TAG_TRACK_UID => {
                source.charge_metadata(position, ITEM_OVERHEAD)?;
                tag.track_uids.extend(read_uid(source, element)?);
            }
            id::TAG_CHAPTER_UID => {
                source.charge_metadata(position, ITEM_OVERHEAD)?;
                tag.tag
                    .targets
                    .extend(read_uid(source, element)?.map(TagTarget::Chapter));
            }
            id::TAG_EDITION_UID | id::TAG_ATTACHMENT_UID if detail.is_complete() => {
                source.charge_metadata(position, ITEM_OVERHEAD)?;
                let to_target = if element.id == id::TAG_EDITION_UID {
                    TagTarget::Edition
                } else {
                    TagTarget::Attachment
                };
                tag.tag.targets.extend(read_uid(source, element)?.map(to_target));
            }
            id::TAG_EDITION_UID | id::TAG_ATTACHMENT_UID => {
                tag.has_unknown_target |= read_uid(source, element)?.is_some();
            }
            _ => {}
        }
        position = element.end;
    }
    Ok(())
}

/// Unlike other integers, IDs often use all the 64 bits.
pub(crate) fn read_uid(source: &mut AnySource<'_>, element: Element) -> Result<Option<u64>> {
    let uid = u64::from_be_bytes(source.integer_bytes(element)?);
    Ok(Some(uid).filter(|uid| *uid != 0))
}

fn read_simple_tag(source: &mut AnySource<'_>, parent: Element, detail: Detail, depth: usize) -> Result<SimpleTag> {
    source.charge_metadata(parent.start, ITEM_OVERHEAD)?;
    let mut name = None;
    let mut value = None;
    let mut tag = SimpleTag::default();
    let mut position = parent.start;
    while position < parent.end {
        let element = source.child(position, parent.end)?;
        match element.id {
            id::TAG_NAME if element.len() > 0 => name = Some(source.text(element)?),
            id::TAG_STRING if element.len() > 0 => value = Some(source.text(element)?),
            id::TAG_BINARY if detail >= Detail::All => tag.binary = Some(source.bytes(element)?),
            id::TAG_DEFAULT if detail >= Detail::All => tag.is_default = valid(source.uint(element))? != Some(0),
            id::TAG_LANGUAGE if detail >= Detail::All => tag.language = read_language(source, element)?,
            id::TAG_LANGUAGE_BCP47 if detail >= Detail::All => tag.language_bcp47 = read_language(source, element)?,
            id::SIMPLE_TAG if detail >= Detail::All && depth < MAX_TAG_DEPTH && element.len() > 0 => {
                let child = valid(read_simple_tag(source, element, detail, depth + 1))?;
                tag.simple_tags.extend(child);
            }
            _ => {}
        }
        position = element.end;
    }
    match (name, value) {
        // A tag has a text or data, but not both.
        (Some(name), Some(value)) => Ok(SimpleTag {
            name,
            value,
            binary: None,
            ..tag
        }),
        (Some(name), None) if tag.binary.is_some() => Ok(SimpleTag { name, ..tag }),
        // libxmf fails too, rather than dropping the tag.
        _ => Err(ParseError::invalid(parent.start, "a tag has no name or no text")),
    }
}

fn read_language(source: &mut AnySource<'_>, element: Element) -> Result<Option<Vec<u8>>> {
    Ok(Some(source.text(element)?).filter(|language| !language.is_empty() && language != b"und"))
}

/// Reads the chapters of the first edition. Those inside a chapter follow it.
pub(crate) fn read_chapters(source: &mut AnySource<'_>, parent: Element) -> Result<Vec<Chapter>> {
    let mut chapters = Vec::new();
    let mut position = parent.start;
    while position < parent.end {
        let element = source.child(position, parent.end)?;
        if element.id == id::EDITION_ENTRY && element.len() > 0 {
            read_chapters_in(source, element, &mut chapters)?;
            break;
        }
        position = element.end;
    }
    Ok(chapters)
}

/// Reads the chapters in an edition, or in another chapter.
fn read_chapters_in(source: &mut AnySource<'_>, edition: Element, chapters: &mut Vec<Chapter>) -> Result<()> {
    // Where to continue in each of the elements that are open. Their depth is not trusted.
    let mut open = vec![(edition.start, edition.end)];
    while let Some((position, end)) = open.last_mut() {
        if position >= end {
            open.pop();
            continue;
        }
        let element = source.child(*position, *end)?;
        *position = element.end;
        if element.id == id::CHAPTER_ATOM && element.len() > 0 {
            source.charge_metadata(element.start, ITEM_OVERHEAD)?;
            if let Some(chapter) = valid(read_chapter(source, element))?.flatten() {
                chapters.push(chapter);
                open.push((element.start, element.end));
            }
        }
    }
    Ok(())
}

/// Returns `None` if the chapter is hidden or has no time.
fn read_chapter(source: &mut AnySource<'_>, parent: Element) -> Result<Option<Chapter>> {
    let mut chapter = Chapter::default();
    let mut start_ns = None;
    let mut is_hidden = false;
    let mut position = parent.start;
    while position < parent.end {
        let element = source.child(position, parent.end)?;
        match element.id {
            id::CHAPTER_TIME_START => start_ns = Some(source.uint(element)?),
            id::CHAPTER_FLAG_HIDDEN => is_hidden = valid(source.uint(element))?.unwrap_or(0) != 0,
            _ => {
                read_chapter_element(source, element, &mut chapter)?;
            }
        }
        position = element.end;
    }
    let start_ns = start_ns.filter(|_| !is_hidden);
    Ok(start_ns.map(|start_ns| chapter.starting_at(start_ns)))
}

/// Reads what WebM allows in a chapter, except its start. Returns whether the element is a part of this.
pub(crate) fn read_chapter_element(
    source: &mut AnySource<'_>,
    element: Element,
    chapter: &mut Chapter,
) -> Result<bool> {
    match element.id {
        id::CHAPTER_UID => chapter.uid = valid(read_uid(source, element))?.flatten(),
        id::CHAPTER_STRING_UID => chapter.string_uid = Some(source.text(element)?).filter(|uid| !uid.is_empty()),
        id::CHAPTER_TIME_END => chapter.end_ns = valid(source.uint(element))?,
        id::CHAPTER_DISPLAY => {
            source.charge_metadata(element.start, ITEM_OVERHEAD)?;
            chapter.titles.extend(valid(read_chapter_title(source, element))?);
        }
        _ => return Ok(false),
    }
    Ok(true)
}

fn read_chapter_title(source: &mut AnySource<'_>, parent: Element) -> Result<ChapterTitle> {
    let mut title = ChapterTitle::default();
    let mut position = parent.start;
    while position < parent.end {
        let element = source.child(position, parent.end)?;
        match element.id {
            id::CHAP_STRING => title.text = source.text(element)?,
            id::CHAP_LANGUAGE if title.language.is_none() => title.language = Some(source.text(element)?),
            id::CHAP_LANGUAGE_BCP47 if title.language_bcp47.is_none() => {
                title.language_bcp47 = Some(source.text(element)?);
            }
            id::CHAP_COUNTRY if element.len() > 0 => {
                source.charge_metadata(position, ITEM_OVERHEAD)?;
                title.countries.push(source.text(element)?);
            }
            _ => {}
        }
        position = element.end;
    }
    Ok(title)
}
