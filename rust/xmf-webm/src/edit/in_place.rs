//! Changes the title, tags, chapters and attached files of a file without copying its frames.
//!
//! The elements that change are written where the old ones were if they fit, else in other free places, else at the end of the
//! file. Clusters never move, so the index stays right. What is not used any more becomes `Void` elements.

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::ops::Range;
use std::path::Path;
use std::{error, fmt, mem};

use crate::attachment::read_attachment;
use crate::chapters::fill_uids;
use crate::ebml::{encode_in_room, fixed_size, id, other_id, put_bytes, put_id, put_long_size, put_master, put_uint};
use crate::event_list::MARK;
use crate::header::SegmentHeader;
use crate::metadata::{put_tags, TagTarget};
use crate::parse::{find_finished_segment, valid, AnySource, Detail, Element, Source};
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
/// The file is as it was before, except after an [`Io`](Self::Io) error.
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
    /// What is removed is erased. The file keeps its size when it has less than before: [`apply_to_file`](Self::apply_to_file) can
    /// also make it shorter.
    ///
    /// # Errors
    ///
    /// Fails as [`ChangeError`] tells. Nothing is written before all that can be checked is right.
    pub fn apply<F: Read + Write + Seek>(self, file: F) -> Result<()> {
        self.run(&mut Any(file))
    }

    /// Changes the file at `path`.
    ///
    /// The steps are written to the disk in an order that keeps the recording readable if the computer stops between them.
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
        let first_cluster = items.iter().find(|item| item.id == id::CLUSTER);
        Ok(Self {
            head_end: first_cluster.map_or(end, |cluster| cluster.start),
            items,
            start,
            end,
            size_field,
            is_last: end == source.len(),
        })
    }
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

    /// Writes what is after the old end first, then the size of the segment that has it, and then the rest.
    fn write<S: Storage>(
        self,
        storage: &mut S,
        layout: &Layout,
        added: &mut [(Attachment, Box<dyn Read + '_>)],
    ) -> Result<()> {
        // What another element replaces must be read before.
        let mut parts = Vec::with_capacity(self.parts.len());
        for (start, mut part) in self.parts {
            if part.is_in_memory() {
                let mut bytes = Vec::new();
                copy_pieces(storage, &part.pieces, added, |_, chunk| {
                    bytes.extend_from_slice(chunk);
                    Ok(())
                })?;
                part.pieces = vec![Piece::Bytes(bytes)];
            }
            parts.push((start, part));
        }
        let (last, others): (Vec<_>, Vec<_>) = parts
            .into_iter()
            .partition(|(start, part)| start + part.len > layout.end);

        for (start, part) in last {
            let mut position = start;
            let result = copy_pieces(storage, &part.pieces, added, |storage, chunk| {
                write_at(storage, position, chunk)?;
                position += chunk.len() as u64;
                Ok(())
            });
            if result.is_err() && S::CAN_SHRINK {
                // Without this, something that nothing uses would stay. The first error matters more than this one.
                let _ = storage.shrink(layout.end);
            }
            result?;
        }
        if self.end > layout.end {
            storage.sync()?;
            write_segment_size(storage, layout, self.end)?;
            storage.sync()?;
        }

        // In the order of the file, so that what follows is written at once.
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
        for place in &mut erased {
            // The small ones are part of the same writes.
            let len = (place.end - place.start).min(CHUNK_LEN as u64);
            writes.push((place.start, vec![0; usize::try_from(len).unwrap_or(0)]));
            place.start += len;
        }
        writes.sort_by_key(|(start, _)| *start);
        let mut writes = writes.into_iter().peekable();
        while let Some((start, mut bytes)) = writes.next() {
            while let Some((_, next)) = writes.next_if(|(next, _)| *next == start + bytes.len() as u64) {
                bytes.extend_from_slice(&next);
            }
            write_at(storage, start, &bytes)?;
        }
        for place in erased {
            let mut position = place.start;
            while position < place.end {
                let len = (place.end - position).min(CHUNK_LEN as u64);
                write_at(storage, position, &vec![0; usize::try_from(len).unwrap_or(0)])?;
                position += len;
            }
        }
        if self.end < layout.end {
            storage.sync()?;
            write_segment_size(storage, layout, self.end)?;
            storage.sync()?;
            storage.shrink(self.end)?;
        }
        storage.sync()?;
        Ok(())
    }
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

fn write_segment_size<S: Storage>(storage: &mut S, layout: &Layout, end: u64) -> Result<()> {
    let size = segment_size(layout, end).ok_or(ChangeError::NoRoom)?;
    write_at(storage, layout.size_field.start, &size)
}

fn write_at<S: Storage>(storage: &mut S, position: u64, bytes: &[u8]) -> Result<()> {
    storage.seek(SeekFrom::Start(position))?;
    storage.write_all(bytes)?;
    Ok(())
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
