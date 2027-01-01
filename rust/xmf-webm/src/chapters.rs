//! Lists of chapters of Matroska files, which can have chapters inside others.

use std::{iter, mem};

use crate::ebml::{id, matroska_id, put_bytes, put_master, put_uint};
use crate::header::{put_others, random_uid, OtherElement, SegmentHeader};
use crate::metadata::{read_chapter_element, read_uid, Chapter, ITEM_OVERHEAD};
use crate::parse::{keep_other, valid, AnySource, Element, Result};

/// Chapters inside chapters are ignored below this level.
const MAX_DEPTH: usize = 8;

/// Settings of a list of chapters, which Matroska calls an edition. WebM files do not have them.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct Edition {
    /// Unique ID, for the tags about this list.
    pub uid: Option<u64>,
    /// Whether players should not offer this list.
    pub is_hidden: bool,
    /// Whether this is the list to use when there are several.
    pub is_default: bool,
    /// Whether players must play the chapters in the order of the list, and nothing else of the file.
    ///
    /// Such a list can leave out a part of the file, play one twice, or take parts of other files.
    pub is_ordered: bool,
    /// Settings that this crate does not know, such as the names of the list.
    pub other_elements: Vec<OtherElement>,
}

/// List of chapters, with its settings.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct ChapterList {
    /// Settings of the list.
    pub edition: Edition,
    /// The chapters, in order.
    pub chapters: Vec<Chapter>,
}

impl ChapterList {
    /// Creates a list.
    #[must_use]
    pub fn new(edition: Edition, chapters: Vec<Chapter>) -> Self {
        Self { edition, chapters }
    }
}

impl Chapter {
    /// Returns whether this chapter plays a part of another file.
    pub(crate) fn is_linked(&self) -> bool {
        let mut others = self.other_elements.iter();
        others.any(|element| element.id == matroska_id::CHAPTER_SEGMENT_UID)
    }
}

/// Calls `visit` for each chapter, and for those inside them.
pub(crate) fn for_each_chapter(chapters: &mut [Chapter], visit: &mut impl FnMut(&mut Chapter)) {
    for chapter in chapters {
        visit(chapter);
        for_each_chapter(&mut chapter.chapters, visit);
    }
}

/// Changes the times of the chapters, except those of other files.
pub(crate) fn move_times(chapters: &mut [Chapter], move_time: &impl Fn(u64) -> u64) {
    for chapter in chapters.iter_mut().filter(|chapter| !chapter.is_linked()) {
        chapter.start_ns = move_time(chapter.start_ns);
        chapter.end_ns = chapter.end_ns.map(move_time);
        move_times(&mut chapter.chapters, move_time);
    }
}

/// Returns whether one of the chapters, or of those inside them, is the one that is looked for.
pub(crate) fn any_chapter(chapters: &[Chapter], is_it: &impl Fn(&Chapter) -> bool) -> bool {
    let mut chapters = chapters.iter();
    chapters.any(|chapter| is_it(chapter) || any_chapter(&chapter.chapters, is_it))
}

/// Puts the chapters that are inside others after them, and leaves out the hidden ones, as WebM needs it.
pub(crate) fn flatten(chapters: &[Chapter]) -> Vec<Chapter> {
    let mut flat = Vec::new();
    for chapter in chapters.iter().filter(|chapter| !chapter.is_hidden) {
        flat.push(Chapter {
            uid: chapter.uid,
            string_uid: chapter.string_uid.clone(),
            start_ns: chapter.start_ns,
            end_ns: chapter.end_ns,
            titles: chapter.titles.clone(),
            ..Chapter::default()
        });
        flat.extend(flatten(&chapter.chapters));
    }
    flat
}

impl SegmentHeader {
    /// Returns the lists that are not empty. WebM files only have the first one.
    fn chapter_lists(&self) -> impl Iterator<Item = (&Edition, &[Chapter])> {
        let is_webm = self.is_webm();
        let others = self.other_chapters.iter().filter(move |_| !is_webm);
        let others = others.map(|list| (&list.edition, list.chapters.as_slice()));
        let lists = iter::once((&self.edition, self.chapters.as_slice())).chain(others);
        lists.filter(move |(_, chapters)| chapters.iter().any(|chapter| !is_webm || !chapter.is_hidden))
    }

    /// Returns whether there is a chapter to write.
    pub(crate) fn has_chapters(&self) -> bool {
        self.chapter_lists().next().is_some()
    }

    /// Removes the IDs that would be wrong for a file with other frames.
    pub(crate) fn remove_ids(&mut self) {
        let families = mem::take(&mut self.ids.families);
        let uid = mem::take(&mut self.ids).uid;
        self.ids.families = families;
        // A chapter can also tell that it is in this file.
        if let Some(uid) = uid {
            let is_own = |element: &OtherElement| element.id == matroska_id::CHAPTER_SEGMENT_UID && element.data == uid;
            self.for_each_chapter(|chapter| chapter.other_elements.retain(|element| !is_own(element)));
        }
    }

    /// Calls `visit` for each chapter of all the lists, also those inside others.
    pub(crate) fn for_each_chapter(&mut self, mut visit: impl FnMut(&mut Chapter)) {
        for_each_chapter(&mut self.chapters, &mut visit);
        for list in &mut self.other_chapters {
            for_each_chapter(&mut list.chapters, &mut visit);
        }
    }

    /// Returns whether a chapter of any list has this ID.
    pub(crate) fn has_chapter(&self, uid: u64) -> bool {
        let is_it = |chapter: &Chapter| chapter.uid == Some(uid);
        let mut others = self.other_chapters.iter();
        any_chapter(&self.chapters, &is_it) || others.any(|list| any_chapter(&list.chapters, &is_it))
    }

    /// Returns whether a list of chapters has this ID.
    pub(crate) fn has_edition(&self, uid: u64) -> bool {
        self.chapter_lists().any(|(edition, _)| edition.uid == Some(uid))
    }

    /// Removes all the lists, and returns them.
    pub(crate) fn take_chapter_lists(&mut self) -> Vec<ChapterList> {
        let first = ChapterList {
            edition: mem::take(&mut self.edition),
            chapters: mem::take(&mut self.chapters),
        };
        let others = mem::take(&mut self.other_chapters);
        let mut lists: Vec<_> = iter::once(first).chain(others).collect();
        lists.retain(|list| !list.chapters.is_empty());
        lists
    }

    /// Replaces all the lists, without those that are empty.
    pub(crate) fn set_chapter_lists(&mut self, mut lists: Vec<ChapterList>) {
        // WebM files only have one, and none when it is empty.
        if cfg!(feature = "matroska") {
            lists.retain(|list| !list.chapters.is_empty());
        }
        let ChapterList { edition, chapters } = if lists.is_empty() {
            ChapterList::default()
        } else {
            lists.remove(0)
        };
        self.edition = edition;
        self.chapters = chapters;
        self.other_chapters = lists;
    }

    /// Writes all the lists.
    pub(crate) fn put_chapter_lists(&self, out: &mut Vec<u8>) {
        let is_webm = self.is_webm();
        put_master(out, id::CHAPTERS, |out| {
            for (edition, chapters) in self.chapter_lists() {
                put_chapters(out, edition, chapters, is_webm);
            }
        });
    }
}

/// Writes a list.
pub(crate) fn put_chapters(out: &mut Vec<u8>, edition: &Edition, chapters: &[Chapter], is_webm: bool) {
    put_master(out, id::EDITION_ENTRY, |out| {
        if is_webm {
            for chapter in flatten(chapters) {
                put_master(out, id::CHAPTER_ATOM, |out| chapter.write_contents(out));
            }
            return;
        }
        if let Some(uid) = edition.uid {
            put_uint(out, matroska_id::EDITION_UID, uid);
        }
        let flags = [
            (matroska_id::EDITION_FLAG_HIDDEN, edition.is_hidden),
            (matroska_id::EDITION_FLAG_DEFAULT, edition.is_default),
            (matroska_id::EDITION_FLAG_ORDERED, edition.is_ordered),
        ];
        for (id, _) in flags.into_iter().filter(|(_, is_set)| *is_set) {
            put_uint(out, id, 1);
        }
        put_others(out, &edition.other_elements);
        for chapter in chapters {
            put_complete_chapter(out, chapter);
        }
    });
}

fn put_complete_chapter(out: &mut Vec<u8>, chapter: &Chapter) {
    put_master(out, id::CHAPTER_ATOM, |out| {
        chapter.write_contents(out);
        if chapter.is_hidden {
            put_uint(out, id::CHAPTER_FLAG_HIDDEN, 1);
        }
        if chapter.is_disabled {
            put_uint(out, matroska_id::CHAPTER_FLAG_ENABLED, 0);
        }
        put_others(out, &chapter.other_elements);
        for chapter in &chapter.chapters {
            put_complete_chapter(out, chapter);
        }
    });
}

/// Reads all the lists, with the chapters inside others. What is not valid is left out.
pub(crate) fn read_chapter_lists(source: &mut AnySource<'_>, parent: Element) -> Result<Vec<ChapterList>> {
    let mut lists = Vec::new();
    let mut position = parent.start;
    while position < parent.end {
        let Some(element) = valid(source.child(position, parent.end))? else {
            break;
        };
        if element.id == id::EDITION_ENTRY && element.len() > 0 {
            source.charge_metadata(position, ITEM_OVERHEAD)?;
            let list = valid(read_list(source, element))?;
            lists.extend(list.filter(|list| !list.chapters.is_empty()));
        }
        position = element.end;
    }
    Ok(lists)
}

fn read_list(source: &mut AnySource<'_>, parent: Element) -> Result<ChapterList> {
    let mut list = ChapterList::default();
    let edition = &mut list.edition;
    let mut position = parent.start;
    while position < parent.end {
        let element = source.child(position, parent.end)?;
        match element.id {
            matroska_id::EDITION_UID => edition.uid = valid(read_uid(source, element))?.flatten(),
            matroska_id::EDITION_FLAG_HIDDEN => edition.is_hidden = read_flag(source, element, false)?,
            matroska_id::EDITION_FLAG_DEFAULT => edition.is_default = read_flag(source, element, false)?,
            matroska_id::EDITION_FLAG_ORDERED => edition.is_ordered = read_flag(source, element, false)?,
            id::CHAPTER_ATOM => list.chapters.extend(valid(read_chapter(source, element, 1))?.flatten()),
            _ => keep_other(source, element, &mut edition.other_elements)?,
        }
        position = element.end;
    }
    Ok(list)
}

/// Returns `None` if the chapter has no time.
fn read_chapter(source: &mut AnySource<'_>, parent: Element, depth: usize) -> Result<Option<Chapter>> {
    source.charge_metadata(parent.start, ITEM_OVERHEAD)?;
    let mut chapter = Chapter::default();
    let mut start_ns = None;
    let mut position = parent.start;
    while position < parent.end {
        let element = source.child(position, parent.end)?;
        match element.id {
            id::CHAPTER_TIME_START => start_ns = Some(source.uint(element)?),
            id::CHAPTER_FLAG_HIDDEN => chapter.is_hidden = read_flag(source, element, false)?,
            matroska_id::CHAPTER_FLAG_ENABLED => chapter.is_disabled = !read_flag(source, element, true)?,
            id::CHAPTER_ATOM if depth < MAX_DEPTH => {
                let inside = valid(read_chapter(source, element, depth + 1))?;
                chapter.chapters.extend(inside.flatten());
            }
            id::CHAPTER_ATOM => {}
            _ => {
                if !read_chapter_element(source, element, &mut chapter)? {
                    keep_other(source, element, &mut chapter.other_elements)?;
                }
            }
        }
        position = element.end;
    }
    Ok(start_ns.map(|start_ns| chapter.starting_at(start_ns)))
}

fn read_flag(source: &mut AnySource<'_>, element: Element, default: bool) -> Result<bool> {
    Ok(valid(source.uint(element))?.map_or(default, |value| value != 0))
}

/// Identity of a Matroska file, and of the files that go before and after it. WebM files do not have it.
///
/// Players that know this play such files one after the other. A list of chapters can also [take parts](Edition::is_ordered) of other
/// files by their IDs.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct FileIds {
    /// ID of this file, which should be random.
    pub uid: Option<[u8; 16]>,
    /// Name of this file, as UTF-8.
    pub name: Option<Vec<u8>>,
    /// ID of the file to play before this one.
    pub previous_uid: Option<[u8; 16]>,
    /// Name of the file to play before this one, as UTF-8.
    pub previous_name: Option<Vec<u8>>,
    /// ID of the file to play after this one.
    pub next_uid: Option<[u8; 16]>,
    /// Name of the file to play after this one, as UTF-8.
    pub next_name: Option<Vec<u8>>,
    /// IDs that are the same in all the files that belong together.
    pub families: Vec<[u8; 16]>,
}

impl FileIds {
    fn uid_mut(&mut self, id: u32) -> Option<&mut Option<[u8; 16]>> {
        match id {
            matroska_id::SEGMENT_UID => Some(&mut self.uid),
            matroska_id::PREVIOUS_UID => Some(&mut self.previous_uid),
            matroska_id::NEXT_UID => Some(&mut self.next_uid),
            _ => None,
        }
    }

    fn name_mut(&mut self, id: u32) -> Option<&mut Option<Vec<u8>>> {
        match id {
            matroska_id::SEGMENT_FILE_NAME => Some(&mut self.name),
            matroska_id::PREVIOUS_FILE_NAME => Some(&mut self.previous_name),
            matroska_id::NEXT_FILE_NAME => Some(&mut self.next_name),
            _ => None,
        }
    }

    /// Reads an element, and returns whether it is one of these. An ID that is not valid is left out.
    pub(crate) fn read(&mut self, source: &mut AnySource<'_>, element: Element) -> Result<bool> {
        if let Some(uid) = self.uid_mut(element.id) {
            *uid = read_long_uid(source, element)?;
        } else if let Some(name) = self.name_mut(element.id) {
            *name = Some(source.text(element)?).filter(|name| !name.is_empty());
        } else if element.id == matroska_id::SEGMENT_FAMILY {
            source.charge_metadata(element.start, ITEM_OVERHEAD)?;
            self.families.extend(read_long_uid(source, element)?);
        } else {
            return Ok(false);
        }
        Ok(true)
    }

    pub(crate) fn write(&self, out: &mut Vec<u8>) {
        let uids = [
            (matroska_id::SEGMENT_UID, &self.uid),
            (matroska_id::PREVIOUS_UID, &self.previous_uid),
            (matroska_id::NEXT_UID, &self.next_uid),
        ];
        for (id, uid) in uids {
            if let Some(uid) = uid {
                put_bytes(out, id, uid);
            }
        }
        let names = [
            (matroska_id::SEGMENT_FILE_NAME, &self.name),
            (matroska_id::PREVIOUS_FILE_NAME, &self.previous_name),
            (matroska_id::NEXT_FILE_NAME, &self.next_name),
        ];
        for (id, name) in names {
            if let Some(name) = name {
                put_bytes(out, id, name);
            }
        }
        for family in &self.families {
            put_bytes(out, matroska_id::SEGMENT_FAMILY, family);
        }
    }
}

fn read_long_uid(source: &mut AnySource<'_>, element: Element) -> Result<Option<[u8; 16]>> {
    let mut uid = [0; 16];
    if element.len() != uid.len() as u64 {
        return Ok(None);
    }
    source.read_at(element.start, &mut uid)?;
    Ok(Some(uid).filter(|uid| *uid != [0; 16]))
}

/// Gives an ID to the chapters that have none.
pub(crate) fn fill_uids(header: &mut SegmentHeader) {
    header.for_each_chapter(|chapter| {
        chapter.uid.get_or_insert_with(random_uid);
    });
}
