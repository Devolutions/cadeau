//! Changes the title, tags, chapters and attached files of a file without copying its frames.
//!
//! The elements that change are written where the old ones were if they fit, else in other free places, else at the end of the
//! file. Clusters never move, so the index stays right. What is not used any more becomes `Void` elements.
//!
//! What is overwritten is saved in a [`journal`] first, so a change that stops halfway loses nothing.

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::ops::Range;
use std::path::Path;
use std::{error, fmt, mem};

use crate::attachment::read_attachment;
use crate::chapters::fill_uids;
use crate::ebml::{encode_in_room, fixed_size, id, other_id, put_bytes, put_id, put_long_size, put_master, put_uint};
use crate::event_list::{FoundList, MARK};
use crate::header::SegmentHeader;
use crate::journal::{self, Journal, Saved, HEAD_LEN, MARK_OFFSET, MAX_ENTRIES};
use crate::metadata::{put_tags, TagTarget};
use crate::parse::{find_finished_segment, read_seek_head, valid, AnySource, Detail, Element, Source};
use crate::{Attachment, ChapterList, MuxError, ParseError, Reader, Tag};

/// Largest element that is made in memory. Attachments that take more are always written at the end of the file.
const MAX_IN_MEMORY: u64 = 16 * 1024 * 1024;

/// Memory that the place of a child takes.
const CHILD_LEN: u64 = 32;

/// How much is copied or erased at once.
const CHUNK_LEN: usize = 64 * 1024;

/// A file has more elements than that, without its clusters, only to take time.
const MAX_ELEMENTS: usize = 10_000;

/// Error returned when a file cannot be changed in place.
///
/// The recording is as it was before, except after an [`Io`](Self::Io) error, which can also come after the change was made.
#[derive(Debug)]
#[non_exhaustive]
pub enum ChangeError {
    /// The file cannot be read.
    Parse(ParseError),
    /// The new title, tags, chapters or attachments are not valid.
    Header(MuxError),
    /// Reading the content of a new attachment failed.
    Attachment(io::Error),
    /// The file does not have the attachment to remove.
    NoAttachment(usize),
    /// The file is a live recording, or was not finished. A copy of it can be changed.
    Unfinished,
    /// The signatures of the file would not be right any more.
    Signed,
    /// There is not enough free space at the start of the file, as for a long title in a WebM one, or something follows the
    /// recording. A copy of it can be changed.
    NoRoom,
    /// Reading or writing failed.
    Io(io::Error),
}

impl fmt::Display for ChangeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Parse(error) => write!(f, "cannot read the file: {error}"),
            Self::Header(error) => write!(f, "cannot write the changes: {error}"),
            Self::Attachment(error) => write!(f, "cannot read the file to attach: {error}"),
            Self::NoAttachment(index) => write!(f, "there is no attachment {index}"),
            Self::Unfinished => f.write_str("the file is not finished, so it can only be changed in a copy"),
            Self::Signed => f.write_str("the file is signed, and a change would make its signatures wrong"),
            Self::NoRoom => f.write_str("the file has no room for the changes, which are only possible in a copy"),
            Self::Io(error) => write!(f, "cannot change the file: {error}"),
        }
    }
}

impl error::Error for ChangeError {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        match self {
            Self::Parse(error) => Some(error),
            Self::Header(error) => Some(error),
            Self::Attachment(error) | Self::Io(error) => Some(error),
            Self::NoAttachment(_) | Self::Unfinished | Self::Signed | Self::NoRoom => None,
        }
    }
}

impl From<ParseError> for ChangeError {
    fn from(error: ParseError) -> Self {
        match error {
            ParseError::Io(error) => Self::Io(error),
            error => Self::Parse(error),
        }
    }
}

impl From<MuxError> for ChangeError {
    fn from(error: MuxError) -> Self {
        Self::Header(error)
    }
}

impl From<io::Error> for ChangeError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

type Result<T> = std::result::Result<T, ChangeError>;

/// What to change in a file that exists, without copying it. What is not set stays as it is.
///
/// This takes the same short time for any size of recording. A [complete](Reader::new_complete) reader gives what the file has now.
///
/// ```
/// # use std::io::Cursor;
/// # use xmf_webm::{Changes, CodecId, Dimensions, Frame, Muxer, Reader, SegmentHeader, Track};
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// # let mut header = SegmentHeader::new("example");
/// # header.title = Some(b"A first title".to_vec());
/// # let track = header.add_track(Track::video(CodecId::Vp8, Dimensions::new(2, 2)))?;
/// # let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header)?;
/// # muxer.write_frame(Frame {
/// #     track,
/// #     timestamp_ns: 0,
/// #     is_keyframe: true,
/// #     discard_padding_ns: None,
/// #     data: b"frame",
/// # })?;
/// # let mut file = muxer.finalize()?;
/// let mut changes = Changes::new();
/// changes.set_title("A title");
/// changes.apply(&mut file)?;
///
/// let reader = Reader::new(file)?;
/// assert_eq!(reader.header().title.as_deref(), Some(&b"A title"[..]));
/// # Ok(())
/// # }
/// ```
#[derive(Default)]
pub struct Changes<'a> {
    title: Option<Vec<u8>>,
    tags: Option<Vec<Tag>>,
    chapters: Option<Vec<ChapterList>>,
    removed: Vec<usize>,
    added: Vec<(Attachment, Box<dyn Read + 'a>)>,
}

impl fmt::Debug for Changes<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let added: Vec<_> = self.added.iter().map(|(attachment, _)| attachment).collect();
        f.debug_struct("Changes")
            .field("title", &self.title)
            .field("tags", &self.tags)
            .field("chapters", &self.chapters)
            .field("removed", &self.removed)
            .field("added", &added)
            .finish()
    }
}

impl<'a> Changes<'a> {
    /// Changes nothing yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns whether there is nothing to change.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        let has_texts = self.title.is_some() || self.tags.is_some() || self.chapters.is_some();
        !has_texts && self.removed.is_empty() && self.added.is_empty()
    }

    /// Replaces the title. An empty one removes it.
    pub fn set_title(&mut self, title: &str) {
        self.title = Some(title.as_bytes().to_vec());
    }

    /// Replaces all the tags.
    pub fn set_tags(&mut self, tags: Vec<Tag>) {
        self.tags = Some(tags);
    }

    /// Replaces all the chapters. WebM files only keep the first list, without what WebM does not allow.
    pub fn set_chapters(&mut self, lists: Vec<ChapterList>) {
        self.chapters = Some(lists);
    }

    /// Removes the file at a position in [`Reader::attachments`].
    pub fn remove_attachment(&mut self, index: usize) {
        self.removed.push(index);
    }

    /// Adds a file after the other ones. WebM files cannot have any.
    ///
    /// `content` must give at least as many bytes as the size of the attachment.
    pub fn add_attachment(&mut self, attachment: Attachment, content: impl Read + 'a) {
        self.added.push((attachment, Box::new(content)));
    }

    /// Changes the file, whose position can be anywhere.
    ///
    /// What is removed is erased. The file never becomes shorter, and can get room at its end to save what is overwritten, which
    /// the next changes use again. [`apply_to_file`](Self::apply_to_file) removes this room, and what is free at the end.
    ///
    /// # Errors
    ///
    /// Fails as [`ChangeError`] tells. Nothing is written before all that can be checked is right.
    ///
    /// If this stops halfway, for example after an error of `file`, the recording has all of the changes or none of them for the
    /// readers of this crate, as [`apply_to_file`](Self::apply_to_file) tells. The next change uses what was added at the end again,
    /// but only if all the old bytes were saved there. Else, what needs more room is refused with [`ChangeError::NoRoom`].
    pub fn apply<F: Read + Write + Seek>(self, file: F) -> Result<()> {
        self.run(&mut Any(file))
    }

    /// Changes the file at `path`.
    ///
    /// What is overwritten is saved at the end of the file until the change is done. If the program or the computer stops before, the
    /// file has all of the changes or none of them for [`Reader`], [`Recovery`](crate::Recovery) and the other functions of this
    /// crate. Other programs may not open it until it is copied, or changed again. What is removed can then still be in the file,
    /// where players do not see it.
    ///
    /// # Errors
    ///
    /// Same as [`apply`](Self::apply). This also fails when the file cannot be opened for writing.
    pub fn apply_to_file(self, path: impl AsRef<Path>) -> Result<()> {
        // Opening a folder gives an error that tells less.
        if fs::metadata(&path)?.is_dir() {
            return Err(ChangeError::Io(io::ErrorKind::InvalidInput.into()));
        }
        let file = File::options().read(true).write(true).open(path)?;
        self.run(&mut OnDisk(file))
    }

    fn run<S: Storage>(mut self, storage: &mut S) -> Result<()> {
        if self.is_empty() {
            return Ok(());
        }
        let header = self.new_header(storage)?;
        let mut source = Source::new(&mut *storage)?;
        let layout = Layout::read(&mut source)?;
        let (parts, old_ids) = self.encode(&mut source, &layout, &header)?;
        let plan = Plan::make(&mut source, &layout, parts, &old_ids, header.is_webm(), S::CAN_SHRINK)?;
        drop(source);
        plan.write(storage, &layout, &mut self.added)
    }

    /// Returns what the file will have, after checking it.
    fn new_header<S: Storage>(&mut self, storage: &mut S) -> Result<SegmentHeader> {
        let reader = Reader::new_complete(&mut *storage)?;
        let mut header = reader.header().clone();
        if header.tracks.iter().any(crate::Track::is_signatures) {
            return Err(ChangeError::Signed);
        }
        if !reader.is_matroska() && !self.added.is_empty() {
            return Err(MuxError::InvalidHeader("WebM files cannot have attached files").into());
        }
        // The reader already left out what this kind of file cannot have.
        header.is_matroska = reader.is_matroska();
        if let Some(title) = &self.title {
            header.title = Some(title.clone()).filter(|title| !title.is_empty());
        }
        if let Some(chapters) = self.chapters.take() {
            header.set_chapter_lists(chapters);
            fill_uids(&mut header);
            self.chapters = Some(Vec::new());
        }
        if let Some(tags) = self.tags.take() {
            header.tags = tags;
            self.tags = Some(Vec::new());
        }
        header.validate()?;
        let has_no_uid = |target: &TagTarget| match target {
            TagTarget::Track(number) => header.track(*number).is_some_and(|track| track.uid.is_none()),
            _ => false,
        };
        // Otherwise, the tag would be about the whole file.
        if self.tags.is_some() && header.tags.iter().flat_map(|tag| &tag.targets).any(has_no_uid) {
            return Err(MuxError::InvalidHeader("a tag is about a track that has no ID in the file").into());
        }
        Ok(header)
    }

    /// Returns the new elements, and the kinds of those that they replace.
    fn encode(
        &self,
        source: &mut AnySource<'_>,
        layout: &Layout,
        header: &SegmentHeader,
    ) -> Result<(Vec<Part>, Vec<u32>)> {
        let mut parts = Vec::new();
        let mut old_ids = Vec::new();
        if let Some(title) = &self.title {
            let info = layout.items.iter().find(|item| item.id == id::INFO);
            let info = info.ok_or(ChangeError::Unfinished)?;
            parts.push(Part::from_bytes(id::INFO, with_title(source, info, title)?));
            old_ids.push(id::INFO);
        }
        if self.tags.is_some() {
            if !header.tags.is_empty() {
                let mut bytes = Vec::new();
                put_tags(&mut bytes, &header.tags, header);
                parts.push(Part::from_bytes(id::TAGS, bytes));
            }
            old_ids.push(id::TAGS);
        }
        if self.chapters.is_some() {
            if header.has_chapters() {
                let mut bytes = Vec::new();
                header.put_chapter_lists(&mut bytes);
                parts.push(Part::from_bytes(id::CHAPTERS, bytes));
            }
            old_ids.push(id::CHAPTERS);
        }
        if !(self.added.is_empty() && self.removed.is_empty()) {
            parts.extend(self.encode_attachments(source, layout)?);
            old_ids.push(id::ATTACHMENTS);
        }
        Ok((parts, old_ids))
    }

    fn encode_attachments(&self, source: &mut AnySource<'_>, layout: &Layout) -> Result<Option<Part>> {
        const MAX_SIZE: u64 = 1 << 55;

        let mut pieces = Vec::new();
        let mut count = 0;
        for item in layout.items.iter().filter(|item| item.id == id::ATTACHMENTS) {
            for child in children(source, item)? {
                let is_file = child.element.id == id::ATTACHED_FILE
                    && valid(read_attachment(source, child.element, Detail::All))?
                        .flatten()
                        .is_some();
                let is_removed = is_file && self.removed.contains(&count);
                count += usize::from(is_file);
                if !is_removed {
                    pieces.push(Piece::Old(child.start..child.element.end));
                }
            }
        }
        if let Some(index) = self.removed.iter().find(|index| **index >= count) {
            return Err(ChangeError::NoAttachment(*index));
        }
        for (index, (attachment, _)) in self.added.iter().enumerate() {
            if attachment.size > MAX_SIZE {
                return Err(MuxError::InvalidHeader("the attached files are too large").into());
            }
            pieces.push(Piece::Bytes(attachment.encode_start()));
            pieces.push(Piece::New {
                index,
                size: attachment.size,
            });
        }
        let size = pieces.iter().map(Piece::len).fold(0, u64::saturating_add);
        if size > MAX_SIZE {
            return Err(MuxError::InvalidHeader("the attached files are too large").into());
        }
        if size == 0 {
            return Ok(None);
        }
        let mut start = Vec::new();
        put_id(&mut start, id::ATTACHMENTS);
        put_long_size(&mut start, size);
        let len = start.len() as u64 + size;
        pieces.insert(0, Piece::Bytes(start));
        Ok(Some(Part {
            id: id::ATTACHMENTS,
            pieces,
            len,
        }))
    }
}

/// What the changes are written to.
trait Storage: Read + Write + Seek {
    /// Whether [`shrink`](Self::shrink) works.
    const CAN_SHRINK: bool;

    /// Waits until the disk has what was written.
    fn sync(&mut self) -> io::Result<()>;

    fn shrink(&mut self, len: u64) -> io::Result<()>;
}

struct OnDisk(File);

impl Storage for OnDisk {
    const CAN_SHRINK: bool = true;

    fn sync(&mut self) -> io::Result<()> {
        self.0.sync_data()
    }

    fn shrink(&mut self, len: u64) -> io::Result<()> {
        self.0.set_len(len)
    }
}

struct Any<F>(F);

impl<F: Read + Write + Seek> Storage for Any<F> {
    const CAN_SHRINK: bool = false;

    fn sync(&mut self) -> io::Result<()> {
        self.0.flush()
    }

    fn shrink(&mut self, _len: u64) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

/// Implements the traits of the standard library through the field.
macro_rules! forward {
    ($($kind:ident)?, $name:ty) => {
        impl$(<$kind: Read>)? Read for $name {
            fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
                self.0.read(buffer)
            }
        }

        impl$(<$kind: Write>)? Write for $name {
            fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
                self.0.write(buffer)
            }

            fn flush(&mut self) -> io::Result<()> {
                self.0.flush()
            }
        }

        impl$(<$kind: Seek>)? Seek for $name {
            fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
                self.0.seek(position)
            }
        }
    };
}

forward!(, OnDisk);
forward!(F, Any<F>);

/// Element in the segment.
#[derive(Debug, Clone, Copy)]
struct Item {
    id: u32,
    start: u64,
    payload: u64,
    end: u64,
    /// Whether the room that it takes can be used.
    is_free: bool,
}

impl Item {
    fn element(&self) -> Element {
        Element {
            id: self.id,
            start: self.payload,
            end: self.end,
        }
    }
}

/// Where everything is in the file.
#[derive(Debug)]
struct Layout {
    items: Vec<Item>,
    /// Start of the payload of the segment.
    start: u64,
    /// End of the segment.
    end: u64,
    /// Where the size of the segment is.
    size_field: Range<u64>,
    /// Start of the first cluster, or the end if there is none.
    head_end: u64,
    /// Whether the file ends with the segment.
    is_last: bool,
    /// Length of the file, without what a change that stopped has left after it.
    file_len: u64,
    /// The list of the events if it is the last element, which it must stay: readers look for it there.
    last_list: Option<FoundList>,
}

impl Layout {
    fn read(source: &mut AnySource<'_>) -> Result<Self> {
        let (size_field, end) = find_finished_segment(source)?.ok_or(ChangeError::Unfinished)?;
        let start = size_field.end;
        let mut items = Vec::new();
        let mut position = start;
        while position < end {
            let (_, size_offset) = source.read_id(position, Some(end))?;
            if source.read_size(size_offset, Some(end))?.is_unknown {
                return Err(ChangeError::Unfinished);
            }
            let element = source.child(position, end)?;
            // A long recording has many clusters, which all stay where they are.
            if let Some(last) = items.last_mut().filter(|last: &&mut Item| last.id == id::CLUSTER) {
                if element.id == id::CLUSTER {
                    last.end = element.end;
                    position = element.end;
                    continue;
                }
            }
            if items.len() == MAX_ELEMENTS {
                return Err(ParseError::invalid(position, "the file has too many elements").into());
            }
            // The checksum of the segment would be wrong, and seek heads are written again.
            let is_free = match element.id {
                id::VOID => !is_event_list(source, element)?,
                other_id::CRC_32 | id::SEEK_HEAD => true,
                _ => false,
            };
            items.push(Item {
                id: element.id,
                start: position,
                payload: element.start,
                end: element.end,
                is_free,
            });
            position = element.end;
        }
        check_listed(source, &items, start)?;
        let file_len = len_without_journal(source, end)?;
        let first_cluster = items.iter().find(|item| item.id == id::CLUSTER);
        Ok(Self {
            head_end: first_cluster.map_or(end, |cluster| cluster.start),
            items,
            start,
            end,
            size_field,
            is_last: end == file_len,
            file_len,
            last_list: FoundList::before(source, end, start)?,
        })
    }
}

/// Refuses a file whose seek heads list an element that is inside another one, or after the segment. Readers find it there, but it
/// would be lost: the new seek head only has the elements of the segment, and something could be written over it.
fn check_listed(source: &mut AnySource<'_>, items: &[Item], segment_start: u64) -> Result<()> {
    const IDS: [u32; 7] = [
        id::SEEK_HEAD,
        id::INFO,
        id::TRACKS,
        id::CUES,
        id::TAGS,
        id::CHAPTERS,
        id::ATTACHMENTS,
    ];

    for item in items.iter().filter(|item| item.id == id::SEEK_HEAD) {
        for (listed_id, offset) in valid(read_seek_head(source, item.element()))?.unwrap_or_default() {
            let position = segment_start.saturating_add(offset);
            let is_known = items.binary_search_by_key(&position, |item| item.start).is_ok();
            if is_known || position >= source.len() || !IDS.iter().any(|id| u64::from(*id) == listed_id) {
                continue;
            }
            let element = valid(source.child(position, source.len()))?;
            if element.is_some_and(|element| u64::from(element.id) == listed_id) {
                return Err(ParseError::invalid(position, "an element is inside another one").into());
            }
        }
    }
    Ok(())
}

fn is_event_list(source: &mut AnySource<'_>, element: Element) -> Result<bool> {
    let mut start = [0; MARK.len()];
    if element.len() < start.len() as u64 {
        return Ok(false);
    }
    source.read_at(element.start, &mut start)?;
    Ok(&start == MARK)
}

struct Child {
    start: u64,
    element: Element,
}

/// Returns what is in an element, without what would be wrong or useless in a changed one.
fn children(source: &mut AnySource<'_>, parent: &Item) -> Result<Vec<Child>> {
    let mut children = Vec::new();
    let mut start = parent.payload;
    while start < parent.end {
        let element = source.child(start, parent.end)?;
        if !matches!(element.id, id::VOID | other_id::CRC_32) {
            source.charge_metadata(start, CHILD_LEN)?;
            children.push(Child { start, element });
        }
        start = element.end;
    }
    Ok(children)
}

/// Encodes the general information of a file with another title, and the rest as it was.
fn with_title(source: &mut AnySource<'_>, info: &Item, title: &[u8]) -> Result<Vec<u8>> {
    let mut payload = Vec::new();
    for child in children(source, info)? {
        if child.element.id != id::TITLE {
            payload.extend(source.bytes(Element {
                start: child.start,
                ..child.element
            })?);
        }
    }
    if !title.is_empty() {
        put_bytes(&mut payload, id::TITLE, title);
    }
    let mut bytes = Vec::new();
    put_bytes(&mut bytes, id::INFO, &payload);
    Ok(bytes)
}

/// Part of an element to write.
#[derive(Debug)]
enum Piece {
    Bytes(Vec<u8>),
    /// From another place in the file.
    Old(Range<u64>),
    /// Content of an attachment that is added.
    New {
        index: usize,
        size: u64,
    },
}

impl Piece {
    fn len(&self) -> u64 {
        match self {
            Self::Bytes(bytes) => bytes.len() as u64,
            Self::Old(range) => range.end - range.start,
            Self::New { size, .. } => *size,
        }
    }
}

/// Element to write.
#[derive(Debug)]
struct Part {
    id: u32,
    pieces: Vec<Piece>,
    len: u64,
}

impl Part {
    fn from_bytes(id: u32, bytes: Vec<u8>) -> Self {
        Self {
            id,
            len: bytes.len() as u64,
            pieces: vec![Piece::Bytes(bytes)],
        }
    }

    fn is_in_memory(&self) -> bool {
        self.len <= MAX_IN_MEMORY
    }
}

/// Free or used place in the file.
type Place = Range<u64>;

/// Whether an element fits at the start of a place. What is left must be empty or have the room of a `Void` element.
fn fits(place: &Place, len: u64) -> bool {
    let room = place.end - place.start;
    room == len || room >= len.saturating_add(2)
}

/// Where everything goes.
#[derive(Debug)]
struct Plan {
    parts: Vec<(u64, Part)>,
    /// The place of the seek head, and what it has.
    seek_head: Option<(Place, Vec<(u32, u64)>)>,
    /// What must be marked as free, with whether its content must be erased.
    voids: Vec<(Place, bool)>,
    /// End of the segment.
    end: u64,
    /// What was already free at the end of the file, and still is.
    spare: Option<Place>,
}

/// What a seek head has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Listed {
    /// Everything, also the first cluster.
    All,
    AllButClusters,
    /// Only what players do not find before the frames.
    OnlyNeeded,
}

/// How to look for places.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Order {
    /// Each element stays where it was, or near.
    Kept,
    /// The first ones are at the start of the file, without room between them.
    Packed,
    /// Same as [`Packed`](Self::Packed), and the general information can be after the frames, as with `mkvpropedit`. Not all the
    /// players of WebM files would find it.
    InfoLast,
}

impl Plan {
    fn make(
        source: &mut AnySource<'_>,
        layout: &Layout,
        mut parts: Vec<Part>,
        old_ids: &[u32],
        is_webm: bool,
        can_shrink: bool,
    ) -> Result<Self> {
        const LISTED: [Listed; 3] = [Listed::All, Listed::AllButClusters, Listed::OnlyNeeded];

        let mut items = layout.items.clone();
        for item in &mut items {
            item.is_free |= old_ids.contains(&item.id);
        }
        for listed in LISTED {
            if let Some(places) = Places::find(layout, &items, &parts, listed, Order::Kept) {
                return Ok(places.into_plan(layout, &items, parts, can_shrink));
            }
        }

        // The free places at the start are too small, so everything there moves to have only one.
        let is_moved = |item: &Item| !item.is_free && item.end <= layout.head_end && item.id != id::VOID;
        let moved = items.iter().filter(|item| is_moved(item));
        if moved.map(|item| item.end - item.start).sum::<u64>() > MAX_IN_MEMORY {
            return Err(ChangeError::NoRoom);
        }
        for item in items.iter_mut().filter(|item| is_moved(item)) {
            let whole = Element {
                start: item.start,
                ..item.element()
            };
            parts.push(Part::from_bytes(item.id, source.bytes(whole)?));
            item.is_free = true;
        }
        // The last ones may have to go after the frames.
        parts.sort_by_key(|part| match part.id {
            id::INFO => 0,
            id::TRACKS => 1,
            id::CUES => 2,
            _ => 3,
        });
        let last_order = if is_webm { Order::Packed } else { Order::InfoLast };
        for order in [Order::Packed, last_order] {
            if order == Order::InfoLast {
                parts.sort_by_key(|part| part.id == id::INFO);
            }
            for listed in LISTED {
                if let Some(places) = Places::find(layout, &items, &parts, listed, order) {
                    return Ok(places.into_plan(layout, &items, parts, can_shrink));
                }
            }
        }
        Err(ChangeError::NoRoom)
    }

    /// Writes what is after the old end first, then saves what will be overwritten, and then writes the rest.
    fn write<S: Storage>(
        self,
        storage: &mut S,
        layout: &Layout,
        added: &mut [(Attachment, Box<dyn Read + '_>)],
    ) -> Result<()> {
        // What another element replaces must be read before. The source also knows what a change that stopped has saved.
        let mut source = Source::new(&mut *storage)?;
        let source = source.as_dyn();
        let mut parts = Vec::with_capacity(self.parts.len());
        for (start, mut part) in self.parts {
            if part.is_in_memory() {
                part.pieces = vec![Piece::Bytes(read_pieces(source, &part.pieces, added)?)];
            }
            parts.push((start, part));
        }
        let (appended, others): (Vec<_>, Vec<_>) = parts
            .into_iter()
            .partition(|(start, part)| start + part.len > layout.end);

        let mut writes = Vec::new();
        for (start, part) in others {
            for piece in part.pieces {
                if let Piece::Bytes(bytes) = piece {
                    writes.push((start, bytes));
                }
            }
        }
        if let Some((place, entries)) = &self.seek_head {
            let room = usize::try_from(place.end - place.start).map_err(|_| ChangeError::NoRoom)?;
            let payload = encode_entries(entries);
            writes.push((
                place.start,
                encode_in_room(id::SEEK_HEAD, &payload, room).ok_or(ChangeError::NoRoom)?,
            ));
        }
        let mut erased = Vec::new();
        for (place, is_erased) in self.voids {
            let head = void_head(place.end - place.start);
            if is_erased {
                erased.push(place.start + head.len() as u64..place.end);
            }
            writes.push((place.start, head));
        }
        let size_len = usize::try_from(layout.size_field.end - layout.size_field.start).unwrap_or(0);
        writes.push((layout.size_field.start, vec![0; size_len]));
        let mut writes = merge(writes);

        let real_len = source.real_len()?;
        // The journal is always at the end of the file, where only a file on a disk can lose it again. Other ones keep its place as a
        // free one, for the next change.
        let mut saved = places_to_save(layout, &writes);
        let mut journal_len = encoded_len(&saved);
        let spare = self.spare.filter(|place| {
            let is_end = !S::CAN_SHRINK && self.end == layout.end;
            is_end && real_len == layout.file_len && place.end - place.start >= journal_len
        });
        // Nothing can go after the list of the events, so a copy of it follows what is added.
        let is_added = self.end > layout.end || !S::CAN_SHRINK && spare.is_none();
        let list = layout.last_list.as_ref().filter(|_| is_added);
        if let Some(list) = list {
            writes.extend(list.marks().map(|place| (place.start, vec![0; MARK.len()])));
            writes = merge(writes);
            saved = places_to_save(layout, &writes);
            journal_len = encoded_len(&saved);
        }
        let list_len = list.map_or(0, |list| list.range.end - list.range.start);
        let (journal_start, list_start, end) = match spare {
            Some(place) => (place.end - journal_len, self.end, self.end),
            None if S::CAN_SHRINK => {
                let end = self.end + list_len;
                (end.max(layout.file_len), self.end, end)
            }
            None if layout.is_last => {
                // It also covers what a change that stopped has left.
                journal_len = journal_len.max(real_len.saturating_sub(self.end + list_len));
                let list_start = self.end + journal_len;
                (self.end, list_start, list_start + list_len)
            }
            None => return Err(ChangeError::NoRoom),
        };
        let list = match list {
            Some(list) => list.moved(source, list_start, layout.start)?,
            None => Vec::new(),
        };
        // The mark is before all the elements. A file with something before its header has no place for it.
        let mut start = [0; 4];
        source.read_at(0, &mut start)?;
        if start != id::EBML.to_be_bytes() || saved.len() > MAX_ENTRIES {
            return Err(ChangeError::NoRoom);
        }
        let size = segment_size(layout, end).ok_or(ChangeError::NoRoom)?;
        for (start, bytes) in &mut writes {
            if *start == layout.size_field.start {
                bytes[..size.len()].copy_from_slice(&size);
            }
        }
        for (start, bytes) in &mut saved {
            source.read_at(*start, bytes)?;
        }
        let [mark, ..] = saved[0].1[..] else {
            return Err(ChangeError::NoRoom);
        };
        let new_len = if layout.is_last { end } else { layout.file_len };
        let journal_head = journal::encode_head(journal_len - HEAD_LEN);
        let mut journal = journal::encode(&saved, layout.file_len, new_len, journal_start);
        let journal_end = journal_start + journal_len;
        if HEAD_LEN + journal.len() as u64 == journal_len {
            // A single write leaves fewer moments where the program can stop.
            journal.splice(..0, journal_head.iter().copied());
        }

        // Nothing is refused any more.
        undo(storage)?;
        let prepared = write_parts(storage, appended, added)
            .and_then(|()| write_at(storage, list_start, &list))
            .and_then(|()| write_at(storage, journal_start, &journal_head))
            .and_then(|()| write_at(storage, journal_end - journal.len() as u64, &journal))
            .and_then(|()| Ok(storage.sync()?));
        if prepared.is_err() && S::CAN_SHRINK {
            // Without this, something that nothing uses would stay. The first error matters more than this one.
            let _ = storage.shrink(layout.file_len);
        }
        prepared?;

        let changed = write_marked(storage, &writes);
        if changed.is_err() {
            // The next change does this too, if it cannot be done now.
            let _ = undo(storage);
        }
        changed?;
        write_at(storage, MARK_OFFSET, &[mark])?;
        storage.sync()?;

        // From here, the change is made.
        if S::CAN_SHRINK {
            storage.shrink(new_len)?;
        } else {
            erased.push(journal_start + HEAD_LEN..journal_end);
        }
        for place in erased {
            let mut position = place.start;
            while position < place.end {
                let len = (place.end - position).min(CHUNK_LEN as u64);
                write_at(storage, position, &vec![0; usize::try_from(len).unwrap_or(0)])?;
                position += len;
            }
        }
        storage.sync()?;
        Ok(())
    }
}

/// Bytes, and where they are.
type Bytes = (u64, Vec<u8>);

/// Sorts what to write, and puts together what follows.
fn merge(mut writes: Vec<Bytes>) -> Vec<Bytes> {
    writes.sort_by_key(|(start, _)| *start);
    let mut merged: Vec<Bytes> = Vec::with_capacity(writes.len());
    for (start, bytes) in writes {
        match merged.last_mut() {
            Some((last_start, last)) if *last_start + last.len() as u64 == start => last.extend_from_slice(&bytes),
            _ => merged.push((start, bytes)),
        }
    }
    merged
}

/// Returns the places of the mark and of what is overwritten, without their content. What was already free has nothing to save.
fn places_to_save(layout: &Layout, writes: &[Bytes]) -> Vec<Bytes> {
    let free = layout.items.iter().filter(|item| item.id == id::VOID && item.is_free);
    let free: Vec<Place> = free.map(|item| item.payload..item.end).collect();
    let mut saved = vec![(MARK_OFFSET, vec![0])];
    let mut add = |place: Place| {
        if !place.is_empty() {
            saved.push((
                place.start,
                vec![0; usize::try_from(place.end - place.start).unwrap_or(0)],
            ));
        }
    };
    for (start, bytes) in writes {
        let end = start + bytes.len() as u64;
        let mut position = *start;
        let first = free.partition_point(|place| place.end <= position);
        for place in free[first..].iter().take_while(|place| place.start < end) {
            add(position..place.start);
            position = place.end;
        }
        add(position..end);
    }
    saved
}

fn encoded_len(saved: &[Bytes]) -> u64 {
    journal::encoded_len(saved.len(), saved.iter().map(|(_, bytes)| bytes.len() as u64).sum())
}

/// Writes what is after the old end of the segment.
fn write_parts<S: Storage>(
    storage: &mut S,
    parts: Vec<(u64, Part)>,
    added: &mut [(Attachment, Box<dyn Read + '_>)],
) -> Result<()> {
    for (start, part) in parts {
        let mut position = start;
        copy_pieces(storage, &part.pieces, added, |storage, chunk| {
            write_at(storage, position, chunk)?;
            position += chunk.len() as u64;
            Ok(())
        })?;
    }
    Ok(())
}

/// Sets the mark, and then writes over what the journal has.
fn write_marked<S: Storage>(storage: &mut S, writes: &[Bytes]) -> Result<()> {
    write_at(storage, MARK_OFFSET, &[0])?;
    storage.sync()?;
    for (start, bytes) in writes {
        write_at(storage, *start, bytes)?;
    }
    storage.sync()?;
    Ok(())
}

/// Returns the length of the file without what a change that stopped has left after it. `end` is the end of the segment.
///
/// The journal tells this only if it is exactly where [`Plan::write`] puts it.
fn len_without_journal(source: &mut AnySource<'_>, end: u64) -> Result<u64> {
    let len = source.len();
    if !source.saved().is_empty() {
        return Ok(len);
    }
    let Some(Journal {
        footer,
        end: journal_end,
        ..
    }) = source.find_journal()?
    else {
        return Ok(len);
    };
    let (old_len, new_len) = (footer.old_len, footer.new_len);
    let known = if old_len == new_len { old_len } else { end };
    let is_possible = known >= end && (known == old_len || known == new_len);
    let is_after = journal_end == len && footer.start == old_len.max(new_len);
    // In a file that cannot become shorter, it is a part of the new segment, and the change did not start.
    let is_inside = known == old_len && new_len == len && footer.start >= old_len;
    Ok(if is_possible && (is_after || is_inside) {
        known
    } else {
        len
    })
}

/// Gives a file that a change did not finish its old content back, and removes what the change left at the end.
fn undo<S: Storage>(storage: &mut S) -> Result<()> {
    let mut source = Source::new(&mut *storage)?;
    let source = source.as_dyn();
    let saved = source.saved().to_vec();
    let Some((mark, others)) = saved.split_first() else {
        // Without the mark, the change did not start, or only its journal is left.
        if S::CAN_SHRINK {
            if let Ok(Some((_, end))) = find_finished_segment(source) {
                let len = len_without_journal(source, end)?;
                if len < source.len() {
                    storage.shrink(len)?;
                }
            }
        }
        return Ok(());
    };
    let old_len = source.len();
    let mut put_back = |saved: &Saved| -> Result<()> {
        let mut position = saved.place.start;
        while position < saved.place.end {
            let len = (saved.place.end - position).min(CHUNK_LEN as u64);
            let mut bytes = vec![0; usize::try_from(len).unwrap_or(CHUNK_LEN)];
            storage.seek(SeekFrom::Start(saved.from + (position - saved.place.start)))?;
            storage.read_exact(&mut bytes)?;
            write_at(storage, position, &bytes)?;
            position += len;
        }
        Ok(storage.sync()?)
    };
    for saved in others {
        put_back(saved)?;
    }
    put_back(mark)?;
    if S::CAN_SHRINK {
        storage.shrink(old_len)?;
    }
    Ok(())
}

/// Places of the elements to write.
struct Places {
    /// For each part.
    starts: Vec<u64>,
    seek_head: Option<Place>,
    listed: Listed,
    /// What is still free.
    free: Vec<Place>,
    end: u64,
}

impl Places {
    /// Returns `None` if there is not enough room.
    fn find(layout: &Layout, items: &[Item], parts: &[Part], listed: Listed, order: Order) -> Option<Self> {
        // Players must find these ones before the frames.
        let is_first = |id: u32| id == id::TRACKS || id == id::INFO && order != Order::InfoLast;
        let mut free = free_places(layout, items);
        let end = parts.iter().map(|part| part.len).fold(layout.end, u64::saturating_add);

        // Its size is reserved first, with the largest positions that are possible.
        let listed_items = items.iter().filter(|item| !item.is_free);
        let listed_items = listed_items.filter(|item| is_listed(listed, layout, item.id, item.start));
        // Only the first cluster is there.
        let mut has_cluster = false;
        let listed_items = listed_items.filter(|item| item.id != id::CLUSTER || !mem::replace(&mut has_cluster, true));
        let possible_ids = listed_items.map(|item| item.id).chain(
            parts
                .iter()
                .map(|part| part.id)
                .filter(|id| listed != Listed::OnlyNeeded || !is_first(*id)),
        );
        let entries: Vec<_> = possible_ids.map(|id| (id, end)).collect();
        let mut bytes = Vec::new();
        put_bytes(&mut bytes, id::SEEK_HEAD, &encode_entries(&entries));
        let old = items
            .iter()
            .find(|item| item.id == id::SEEK_HEAD && item.end <= layout.head_end);
        let old = old.map(|item| item.start).filter(|_| order == Order::Kept);
        let mut take = |len: u64, old: Option<u64>, limit: u64| -> Option<u64> {
            let has_old = |place: &Place, start: u64| {
                let is_inside = place.start <= start && start < place.end;
                is_inside && place.start + 1 != start && fits(&(start..place.end), len)
            };
            let index = old
                .and_then(|start| free.iter().position(|place| has_old(place, start)))
                .map(|index| (index, old.unwrap_or_default()))
                .or_else(|| {
                    let index = free.iter().position(|place| place.end <= limit && fits(place, len))?;
                    Some((index, free[index].start))
                });
            let (index, start) = index?;
            let place = free.remove(index);
            for rest in [start + len..place.end, place.start..start] {
                if !rest.is_empty() {
                    free.insert(index, rest);
                }
            }
            Some(start)
        };
        let seek_head = take(bytes.len() as u64, old, layout.head_end).map(|start| start..start + bytes.len() as u64);

        let mut starts = Vec::with_capacity(parts.len());
        let mut new_end = layout.end;
        for part in parts {
            let is_first = is_first(part.id);
            let limit = if is_first { layout.head_end } else { layout.end };
            let old = || {
                let old = items.iter().find(|item| item.id == part.id && item.is_free)?;
                Some(old.start).filter(|start| *start < limit)
            };
            let old = if order == Order::Kept { old() } else { None };
            let found = part.is_in_memory().then(|| take(part.len, old, limit)).flatten();
            let start = match found {
                Some(start) => start,
                None if is_first || !layout.is_last => return None,
                None => {
                    let start = new_end;
                    new_end = new_end.checked_add(part.len)?;
                    start
                }
            };
            starts.push(start);
        }
        if seek_head.is_none() {
            // A shorter one may fit. Without any, nothing would tell where the elements after the frames are.
            let is_told = |item: &Item| !item.is_free && is_listed(Listed::OnlyNeeded, layout, item.id, item.start);
            let had_one = items.iter().any(|item| item.id == id::SEEK_HEAD);
            let is_needed =
                starts.iter().any(|start| *start >= layout.head_end) || had_one && items.iter().any(is_told);
            if listed != Listed::OnlyNeeded || is_needed {
                return None;
            }
        }
        segment_size(layout, new_end)?;
        Some(Self {
            starts,
            seek_head,
            listed,
            free,
            end: new_end,
        })
    }

    fn into_plan(mut self, layout: &Layout, items: &[Item], parts: Vec<Part>, can_shrink: bool) -> Plan {
        let kept = items.iter().filter(|item| !item.is_free && item.id != id::VOID);
        let mut all: Vec<_> = kept.map(|item| (item.id, item.start)).collect();
        all.extend(parts.iter().map(|part| part.id).zip(self.starts.iter().copied()));
        all.sort_by_key(|(_, start)| *start);
        let mut has_cluster = false;
        all.retain(|(id, start)| {
            let is_other_cluster = *id == id::CLUSTER && mem::replace(&mut has_cluster, true);
            !is_other_cluster && is_listed(self.listed, layout, *id, *start)
        });
        let entries = all.into_iter().map(|(id, start)| (id, start - layout.start)).collect();

        let mut end = self.end;
        if can_shrink && layout.is_last && self.free.last().is_some_and(|place| place.end == end) {
            end = self.free.pop().map_or(end, |place| place.start);
        }
        let last_item = items.iter().rev().nth(usize::from(layout.last_list.is_some()));
        let last_item = last_item.filter(|item| item.id == id::VOID && item.is_free && layout.is_last);
        let spare = last_item.and_then(|item| {
            let place = self.free.last().filter(|place| place.end == item.end)?;
            // The start of the place has the header of its element.
            Some(item.payload.max(place.start + HEAD_LEN)..place.end)
        });
        let is_void = |place: &Place| {
            let mut inside = items
                .iter()
                .filter(|item| item.start < place.end && place.start < item.end);
            let first = inside.next().filter(|item| item.id == id::VOID);
            first.map_or((false, false), |item| {
                let is_only = item.start == place.start && item.end == place.end;
                (is_only, inside.all(|item| item.id == id::VOID))
            })
        };
        let voids = self.free.into_iter().filter_map(|place| match is_void(&place) {
            (true, _) => None,
            (false, has_only_voids) => Some((place, !has_only_voids)),
        });
        Plan {
            voids: voids.collect(),
            parts: self.starts.into_iter().zip(parts).collect(),
            seek_head: self.seek_head.map(|place| (place, entries)),
            end,
            spare: spare.filter(|place| !place.is_empty()),
        }
    }
}

fn is_listed(listed: Listed, layout: &Layout, id: u32, start: u64) -> bool {
    match (id, listed) {
        (id::VOID, _) => false,
        (_, Listed::All) => true,
        (id::CLUSTER, _) => false,
        (_, Listed::AllButClusters) => true,
        (_, Listed::OnlyNeeded) => start >= layout.head_end,
    }
}

/// Returns the free places, which never touch each other.
fn free_places(layout: &Layout, items: &[Item]) -> Vec<Place> {
    let mut places = Vec::new();
    let mut start = layout.start;
    for item in items.iter().filter(|item| !item.is_free) {
        if start < item.start {
            places.push(start..item.start);
        }
        start = item.end;
    }
    if start < layout.end {
        places.push(start..layout.end);
    }
    places
}

/// Encodes what is in a seek head.
fn encode_entries(entries: &[(u32, u64)]) -> Vec<u8> {
    let mut payload = Vec::new();
    for (id, position) in entries {
        put_master(&mut payload, id::SEEK, |out| {
            put_uint(out, id::SEEK_ID, (*id).into());
            put_uint(out, id::SEEK_POSITION, *position);
        });
    }
    payload
}

/// Encodes the start of a `Void` element, for a room of at least 2 bytes.
fn void_head(room: u64) -> Vec<u8> {
    let mut head = Vec::new();
    put_id(&mut head, id::VOID);
    match u8::try_from(room - 2) {
        Ok(len) if len < 0x7F => head.push(0x80 | len),
        _ => head.extend_from_slice(&fixed_size(room - 9)),
    }
    head
}

/// Encodes the size of the segment in the room that it has, or returns `None` if it is too large for it.
fn segment_size(layout: &Layout, end: u64) -> Option<Vec<u8>> {
    let size = end - layout.start;
    let len = layout.size_field.end - layout.size_field.start;
    // The largest value is the one for unknown sizes.
    let marker = 1u64 << (7 * len);
    (size < marker - 1).then(|| {
        let bytes = (marker | size).to_be_bytes();
        bytes[bytes.len() - usize::try_from(len).unwrap_or(bytes.len())..].to_vec()
    })
}

fn write_at<S: Storage>(storage: &mut S, position: u64, bytes: &[u8]) -> Result<()> {
    storage.seek(SeekFrom::Start(position))?;
    storage.write_all(bytes)?;
    Ok(())
}

/// Reads an element in memory.
fn read_pieces(
    source: &mut AnySource<'_>,
    pieces: &[Piece],
    added: &mut [(Attachment, Box<dyn Read + '_>)],
) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    for piece in pieces {
        let start = bytes.len();
        if let Piece::Bytes(more) = piece {
            bytes.extend_from_slice(more);
            continue;
        }
        bytes.resize(
            start + usize::try_from(piece.len()).map_err(|_| ChangeError::NoRoom)?,
            0,
        );
        match piece {
            Piece::New { index, .. } => {
                let (_, content) = &mut added[*index];
                content
                    .read_exact(&mut bytes[start..])
                    .map_err(ChangeError::Attachment)?;
            }
            Piece::Old(range) => source.read_at(range.start, &mut bytes[start..])?,
            Piece::Bytes(_) => {}
        }
    }
    Ok(bytes)
}

/// Gives the bytes of an element to `write`, in several parts.
fn copy_pieces<S: Storage>(
    storage: &mut S,
    pieces: &[Piece],
    added: &mut [(Attachment, Box<dyn Read + '_>)],
    mut write: impl FnMut(&mut S, &[u8]) -> Result<()>,
) -> Result<()> {
    let mut buffer = Vec::new();
    for piece in pieces {
        if let Piece::Bytes(bytes) = piece {
            write(storage, bytes)?;
            continue;
        }
        let mut offset = 0;
        while offset < piece.len() {
            let len = (piece.len() - offset).min(CHUNK_LEN as u64);
            buffer.resize(usize::try_from(len).unwrap_or(CHUNK_LEN), 0);
            match piece {
                Piece::New { index, .. } => {
                    let (_, content) = &mut added[*index];
                    content.read_exact(&mut buffer).map_err(ChangeError::Attachment)?;
                }
                Piece::Old(range) => {
                    storage.seek(SeekFrom::Start(range.start + offset))?;
                    storage.read_exact(&mut buffer)?;
                }
                Piece::Bytes(_) => {}
            }
            write(storage, &buffer)?;
            offset += len;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)] // A panic is how a test fails.

    use std::io::Cursor;

    use super::*;
    use crate::{CodecId, Dimensions, Frame, Muxer, Recovery, Track};

    /// The event, the other frames, and whether the list of the events is right.
    const FRAMES: usize = 8;

    /// File that fails for good after some bytes, as when the program stops.
    struct Stopping<const SHRINK: bool> {
        file: Cursor<Vec<u8>>,
        left: usize,
        written: usize,
    }

    impl<const SHRINK: bool> Read for Stopping<SHRINK> {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            self.file.read(buffer)
        }
    }

    impl<const SHRINK: bool> Seek for Stopping<SHRINK> {
        fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
            self.file.seek(position)
        }
    }

    impl<const SHRINK: bool> Write for Stopping<SHRINK> {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if self.left == 0 {
                return Err(io::ErrorKind::Other.into());
            }
            let len = bytes.len().min(self.left);
            self.left -= len;
            self.written += len;
            self.file.write(&bytes[..len])
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl<const SHRINK: bool> Storage for Stopping<SHRINK> {
        const CAN_SHRINK: bool = SHRINK;

        fn sync(&mut self) -> io::Result<()> {
            Ok(())
        }

        /// Counts as one byte, so that stopping just before it is also tested.
        fn shrink(&mut self, len: u64) -> io::Result<()> {
            if self.left == 0 {
                return Err(io::ErrorKind::Other.into());
            }
            self.left -= 1;
            self.written += 1;
            self.file.get_mut().truncate(usize::try_from(len).unwrap());
            Ok(())
        }
    }

    fn recording(is_matroska: bool, text: &str) -> Vec<u8> {
        recording_with(is_matroska, text, false)
    }

    /// With `has_list`, the file ends with the list of the events.
    fn recording_with(is_matroska: bool, text: &str, has_list: bool) -> Vec<u8> {
        let mut header = SegmentHeader::new("test");
        header.is_matroska = is_matroska;
        header.title = Some(text.as_bytes().to_vec());
        header.tags.push(Tag::new("OLD", text));
        let track = header
            .add_track(Track::video(CodecId::Vp8, Dimensions::new(64, 48)))
            .unwrap();
        let events = header.add_track(Track::text(crate::TextKind::Metadata)).unwrap();
        if has_list {
            header.has_event_list = true;
            header.cues_room = Some(200);
        }
        let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
        muxer
            .write_text(events, 0, None, &crate::TextCue::new("event"))
            .unwrap();
        for index in 0..6u8 {
            let frame = Frame {
                track,
                timestamp_ns: u64::from(index) * 100_000_000,
                is_keyframe: index % 3 == 0,
                data: &[index; 20],
                discard_padding_ns: None,
            };
            muxer.write_frame(frame).unwrap();
        }
        muxer.finalize().unwrap().into_inner()
    }

    /// Everything that a reader gives.
    fn content(file: &[u8]) -> Vec<String> {
        let mut reader = Reader::new_complete(Cursor::new(file)).unwrap();
        let header = reader.header();
        let mut content = vec![format!(
            "{:?} {:?} {:?} {:?}",
            header.title, header.tags, header.chapters, header.tracks
        )];
        for index in 0..reader.attachments().len() {
            let size = reader.attachments()[index].size;
            let mut bytes = vec![0; usize::try_from(size).unwrap()];
            let len = reader.read_attachment(index, 0, &mut bytes).unwrap();
            content.push(format!("{len} {bytes:?}"));
        }
        content.push(format!("{:?}", crate::check_event_list(Cursor::new(file)).unwrap()));
        while let Some(frame) = reader.next_frame().unwrap() {
            content.push(format!("{frame:?}"));
        }
        content
    }

    fn stop_everywhere<const SHRINK: bool>(original: &[u8], make: &dyn Fn() -> Changes<'static>) {
        let run = |file: &[u8], left: usize| {
            let mut storage = Stopping::<SHRINK> {
                file: Cursor::new(file.to_vec()),
                left,
                written: 0,
            };
            let result = make().run(&mut storage);
            (result, storage.written, storage.file.into_inner())
        };
        let before = content(original);
        let (result, total, changed) = run(original, usize::MAX);
        result.unwrap();
        let after = content(&changed);
        assert!(before != after && before[before.len() - FRAMES..] == after[after.len() - FRAMES..]);

        let mut is_changed = false;
        for left in 0..total {
            let (result, _, stopped) = run(original, left);
            assert!(matches!(result, Err(ChangeError::Io(_))), "{left}");
            let now = content(&stopped);
            assert!(now == before && !is_changed || now == after, "{left} of {total}");
            is_changed = now == after;
            let mut recovery = Recovery::new(Cursor::new(&stopped[..])).unwrap();
            let (copy, _) = recovery.repair(Cursor::new(Vec::new())).unwrap();
            let copy = content(copy.get_ref());
            // Copies always have a list of the events.
            let frames = FRAMES - 1;
            assert!(copy[copy.len() - frames..] == before[before.len() - frames..], "{left}");

            // The file can be changed again, also when this stops too. Only a file on a disk always has the same room.
            let (result, again_total, again) = run(&stopped, usize::MAX);
            if SHRINK && left % 7 == 0 {
                for left in (0..again_total).step_by(61) {
                    let now = content(&run(&stopped, left).2);
                    let is_same =
                        |expected: &Vec<String>| now[now.len() - FRAMES..] == expected[expected.len() - FRAMES..];
                    assert!(is_same(&before), "{left}");
                }
            }
            match result {
                Ok(()) => assert!(is_changed || content(&again) == after, "{left}"),
                // Only what the journal tells is known to be useless.
                Err(ChangeError::NoRoom) => {
                    assert!(!has_journal(&stopped), "{left}");
                    assert!(again == stopped, "{left}");
                }
                Err(error) => panic!("{left}: {error}"),
            }
        }
    }

    fn has_journal(file: &[u8]) -> bool {
        let mut source = Source::new(Cursor::new(file)).unwrap();
        let has_saved = !source.as_dyn().saved().is_empty();
        has_saved || source.as_dyn().find_journal().unwrap().is_some()
    }

    fn change<const SHRINK: bool>(file: &[u8], left: usize, changes: Changes<'_>) -> (Result<()>, Vec<u8>) {
        let mut storage = Stopping::<SHRINK> {
            file: Cursor::new(file.to_vec()),
            left,
            written: 0,
        };
        let result = changes.run(&mut storage);
        (result, storage.file.into_inner())
    }

    /// Returns a file that a change did not finish, with its mark.
    fn marked_file() -> Vec<u8> {
        let original = recording(true, "An old text");
        let files = (0..).map(|left| {
            let mut changes = Changes::new();
            changes.set_title(&"x".repeat(300));
            change::<true>(&original, left, changes).1
        });
        files.into_iter().find(|file| file[4] == 0).unwrap()
    }

    #[test]
    fn a_refused_change_writes_nothing_to_a_file_with_a_mark() {
        let file = marked_file();
        let mut changes = Changes::new();
        changes.remove_attachment(3);
        let (result, after) = change::<true>(&file, usize::MAX, changes);
        assert!(matches!(result, Err(ChangeError::NoAttachment(3))));
        assert!(after == file);
    }

    /// Then the mark is only a wrong size, and the file is refused as it is.
    #[test]
    fn journals_whose_numbers_disagree_are_ignored() {
        let file = marked_file();
        assert!(Reader::new_complete(Cursor::new(&file[..])).is_ok());
        let footer = file.len() - journal::FOOTER_LEN;
        let count = usize::try_from(u64::from_be_bytes(file[footer + 16..footer + 24].try_into().unwrap())).unwrap();
        let table = footer - 16 * count;
        let start = u64::from_be_bytes(file[footer + 40..].try_into().unwrap());
        let last = table + 16 * (count - 1);
        let wrong = [
            // The place of the mark, its length, and a place in the journal itself.
            (table, 3),
            (table + 8, 2),
            (last, start + HEAD_LEN),
            // The length of the file before, and the start of the element.
            (footer + 24, file.len() as u64 + 1),
            (footer + 40, start - 1),
            (footer + 40, u64::MAX),
        ];
        for (position, value) in wrong {
            let (len, mut file) = (file.len() as u64, file.clone());
            file[position..position + 8].copy_from_slice(&value.to_be_bytes());
            if position == last {
                // So that the place is in the file before.
                file[footer + 24..footer + 32].copy_from_slice(&len.to_be_bytes());
            }
            assert!(
                Reader::new_complete(Cursor::new(&file[..])).is_err(),
                "{position} {value}"
            );
            let mut changes = Changes::new();
            changes.set_title("New");
            let (result, after) = change::<true>(&file, usize::MAX, changes);
            assert!(result.is_err() && after == file, "{position} {value}");
        }
    }

    #[test]
    fn only_an_exact_journal_is_removed_from_the_end() {
        // Without the mark, and with its journal.
        let original = recording(true, "An old text");
        let mut file = marked_file();
        file[4] = original[4];
        let change_title = |file: &[u8]| {
            let mut changes = Changes::new();
            changes.set_title("New");
            let (result, after) = change::<true>(file, usize::MAX, changes);
            result.unwrap();
            after
        };
        assert!(change_title(&file).len() <= original.len() + 100);

        // Other bytes between the recording and the journal.
        let end = original.len();
        let mut followed = file[..end].to_vec();
        followed.extend([0xEC, 0x83, 1, 2, 3]);
        followed.extend_from_slice(&file[end..]);
        let after = change_title(&followed);
        assert!(after[end..] == followed[end..]);
    }

    #[test]
    fn a_change_that_stops_loses_nothing() {
        let files = [
            (false, recording(false, "An old text")),
            (true, recording(true, "An old text")),
            (true, recording_with(true, "", true)),
        ];
        for (is_matroska, original) in files {
            let title = |len: usize| {
                move || {
                    let mut changes = Changes::new();
                    changes.set_title(&"x".repeat(len));
                    changes
                }
            };
            let all = || {
                let mut changes = Changes::new();
                changes.set_title("Other");
                changes.set_tags(vec![Tag::new("NEW", &"y".repeat(300))]);
                changes.set_chapters(vec![ChapterList::new(
                    crate::Edition::default(),
                    vec![crate::Chapter {
                        uid: Some(5),
                        ..crate::Chapter::new(0, "Start")
                    }],
                )]);
                if is_matroska {
                    changes.add_attachment(Attachment::new("a", "b", 200), &[7; 200][..]);
                }
                changes
            };
            let fewer = || {
                let mut changes = Changes::new();
                changes.set_tags(Vec::new());
                changes.set_title("No tags");
                changes
            };
            let mut all_changes: Vec<&dyn Fn() -> Changes<'static>> = vec![&all, &fewer];
            let (short, middle, long) = (title(5), title(40), title(700));
            all_changes.extend([&short as &dyn Fn() -> _, &middle]);
            if is_matroska {
                all_changes.push(&long);
            }
            for make in all_changes {
                stop_everywhere::<true>(&original, make);
                stop_everywhere::<false>(&original, make);
            }
        }
    }
}
