//! List of the events after the last cluster of a file. `PORTING.md` has the format.
//!
//! The events are spread between the pictures, so a player would have to read the whole file to show them. The list has their
//! blocks again, in one place. It is in a `Void` element: other programs ignore it, and do not take it into the copies that they
//! make, where it would show events that were cut.

use std::io::{Read, Seek};
use std::ops::Range;

use crate::ebml::{fixed_size, id, put_id};
use crate::encryption::{put_stored_text, split_stored_text, IV_LEN};
use crate::header::{CodecId, SegmentHeader, Track, TrackNumber, TrackSettings};
use crate::parse::{read_header, valid, AnySource, Block, Detail, Element, InputHeader, InputTrack, Result, Source};
use crate::reader::{Cursor, Step};
use crate::text::TextKind;

/// What a list starts and ends with.
pub(crate) const MARK: &[u8; 13] = b"CADEAU_EVENTS";

const VERSION: u8 = 1;

/// Size of the size of the element.
const SIZE_LEN: usize = 8;

/// The header of the element, the mark, the version, the position and the track.
const HEAD_LEN: usize = 1 + SIZE_LEN + MARK.len() + 1 + 8 + 1;

/// The size of the element and the mark.
const TAIL_LEN: usize = 8 + MARK.len();

/// Largest size of the events of a list. A file with more of them has none, so that a long recording never needs more memory.
const MAX_LEN: usize = 32 * 1024 * 1024;

/// The list grows by parts of this size, and is never moved.
const PART_LEN: usize = 64 * 1024;

/// Most bytes before the data of an event: three integers.
const MAX_ENTRY_HEAD_LEN: usize = 3 * 10;

impl SegmentHeader {
    /// Returns the track whose events can be in a list.
    pub(crate) fn listed_track(&self) -> Option<TrackNumber> {
        only_event_track(self.tracks.iter().map(has_events)).and_then(|index| self.track_number(index))
    }
}

/// Returns the number in the file of the track whose events are in the list, if there is one. The headers alone tell it.
pub(crate) fn listed_track(input: &InputHeader) -> Option<u8> {
    let has_events = |track: &InputTrack| track.description.as_ref().is_some_and(has_events);
    let index = only_event_track(input.tracks.iter().map(has_events))?;
    u8::try_from(input.tracks[index].number).ok()
}

/// Takes whether each track has events, and returns the position of the only one that does.
fn only_event_track(are_events: impl Iterator<Item = bool>) -> Option<usize> {
    let mut events = are_events.enumerate().filter(|(_, is_events)| *is_events);
    let (first, _) = events.next()?;
    // A list does not tell the track of each event.
    events.next().is_none().then_some(first)
}

fn has_events(track: &Track) -> bool {
    // A damaged file can have this codec in a track of another type.
    let has_texts = matches!(track.settings, TrackSettings::Text);
    has_texts && track.codec_id == CodecId::WebVtt(TextKind::Metadata) && !track.is_signatures()
}

/// Encodes the events, each one after the previous one.
#[derive(Debug, Default)]
struct EventEncoder {
    last_timecode: u64,
}

impl EventEncoder {
    /// Adds an event at the end of `out`. Two events that are not the same never have the same bytes.
    fn put(&mut self, out: &mut Vec<u8>, timecode: u64, duration: Option<u64>, data: &[u8]) {
        // Files that are not sorted can go back.
        put_integer(out, zigzag(timecode.wrapping_sub(self.last_timecode)));
        self.last_timecode = timecode;
        put_integer(out, duration.map_or(0, |duration| duration.saturating_add(1)));
        // All of the data is there if one of the bytes to leave out is not the usual one.
        if let Some((iv, text)) = split_stored_text(data) {
            put_integer(out, ((iv.len() + text.len()) as u64) << 1 | 1);
            out.extend_from_slice(iv);
            out.extend_from_slice(text);
        } else {
            put_integer(out, (data.len() as u64) << 1);
            out.extend_from_slice(data);
        }
    }
}

fn encode_head(size: u64, position: u64, track: u8) -> Vec<u8> {
    let mut head = Vec::with_capacity(HEAD_LEN);
    put_id(&mut head, id::VOID);
    head.extend_from_slice(&fixed_size(size - 1 - SIZE_LEN as u64));
    head.extend_from_slice(MARK);
    head.push(VERSION);
    head.extend_from_slice(&position.to_be_bytes());
    head.push(track);
    head
}

fn encode_tail(size: u64) -> Vec<u8> {
    [&size.to_be_bytes()[..], MARK].concat()
}

/// Makes the list while the blocks are written.
#[derive(Debug, Default)]
pub(crate) struct EventListWriter {
    encoder: EventEncoder,
    parts: Vec<Vec<u8>>,
    len: usize,
    /// Whether the list would not have everything.
    is_incomplete: bool,
}

impl EventListWriter {
    /// Adds an event, with the data and the duration that its block has.
    pub(crate) fn push(&mut self, timecode: u64, duration: Option<u64>, data: &[u8]) {
        if self.is_incomplete {
            return;
        }
        let mut entry = Vec::with_capacity(MAX_ENTRY_HEAD_LEN + data.len());
        self.encoder.put(&mut entry, timecode, duration, data);
        self.len += entry.len();
        if self.len > MAX_LEN {
            self.give_up();
            return;
        }
        match self.parts.last_mut() {
            Some(part) if part.capacity() - part.len() >= entry.len() => part.extend_from_slice(&entry),
            _ => {
                let mut part = Vec::with_capacity(PART_LEN.max(entry.len()));
                part.extend_from_slice(&entry);
                self.parts.push(part);
            }
        }
    }

    /// Makes no list: it would not have everything.
    pub(crate) fn give_up(&mut self) {
        self.parts = Vec::new();
        self.is_incomplete = true;
    }

    /// Gives the bytes of the element to `write`, or nothing when there is no event. `position` is where the element is in the
    /// segment.
    pub(crate) fn write<E>(
        &self,
        position: u64,
        track: u8,
        mut write: impl FnMut(&[u8]) -> Result<(), E>,
    ) -> Result<(), E> {
        if self.parts.is_empty() {
            return Ok(());
        }
        let size = (HEAD_LEN + self.len + TAIL_LEN) as u64;
        write(&encode_head(size, position, track))?;
        for part in &self.parts {
            write(part)?;
        }
        write(&encode_tail(size))
    }
}

/// Event of a list, as its block has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StoredEvent {
    pub(crate) timecode: u64,
    pub(crate) duration: Option<u64>,
    /// Where the data is in the list.
    data: Range<usize>,
    /// Whether what is always the same in an encrypted text was left out.
    is_short: bool,
}

/// Events of a file, from the list at its end. [`Reader::event_list`](crate::Reader::event_list) returns it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventList {
    /// Without what is before the first event and after the last one.
    bytes: Vec<u8>,
    next: usize,
    last_timecode: u64,
    pub(crate) track: TrackNumber,
    /// Position of the first event in the file.
    pub(crate) offset: u64,
}

impl EventList {
    /// Checks all the events, and returns `None` if one is not valid.
    pub(crate) fn new(bytes: Vec<u8>, track: TrackNumber, offset: u64) -> Option<Self> {
        let list = Self {
            bytes,
            next: 0,
            last_timecode: 0,
            track,
            offset,
        };
        let (mut next, mut last_timecode) = (0, 0);
        while next < list.bytes.len() {
            let event = list.event_at(&mut next, last_timecode)?;
            last_timecode = event.timecode;
        }
        Some(list)
    }

    fn event_at(&self, next: &mut usize, last_timecode: u64) -> Option<StoredEvent> {
        let mut rest = self.bytes.get(*next..)?;
        let timecode = last_timecode.wrapping_add(unzigzag(take_integer(&mut rest)?));
        let duration = take_integer(&mut rest)?.checked_sub(1);
        let len = take_integer(&mut rest)?;
        let is_short = len & 1 != 0;
        let len = usize::try_from(len >> 1).ok().filter(|len| *len <= rest.len())?;
        let start = self.bytes.len() - rest.len();
        *next = start + len;
        let is_valid = i64::try_from(timecode).is_ok() && len >= if is_short { IV_LEN } else { 1 };
        is_valid.then_some(StoredEvent {
            timecode,
            duration,
            data: start..*next,
            is_short,
        })
    }

    /// Moves over the next event, and puts its data in `data`.
    pub(crate) fn next_event(&mut self, data: &mut Vec<u8>) -> Option<StoredEvent> {
        let mut next = self.next;
        let event = self.event_at(&mut next, self.last_timecode)?;
        self.next = next;
        self.last_timecode = event.timecode;
        data.clear();
        let stored = &self.bytes[event.data.clone()];
        if event.is_short {
            put_stored_text(data, stored);
        } else {
            data.extend_from_slice(stored);
        }
        Some(event)
    }

    /// Goes back to the first event.
    pub fn rewind(&mut self) {
        self.next = 0;
        self.last_timecode = 0;
    }
}

/// Returns where a list that ends at `end` starts, from its last bytes only.
pub(crate) fn list_start(source: &mut AnySource<'_>, end: u64) -> Result<Option<u64>> {
    let Some(tail_position) = end.checked_sub(TAIL_LEN as u64) else {
        return Ok(None);
    };
    let mut tail = [0; TAIL_LEN];
    if valid(source.read_at(tail_position, &mut tail))?.is_none() || !tail.ends_with(MARK) {
        return Ok(None);
    }
    let mut size = [0; 8];
    size.copy_from_slice(&tail[..8]);
    let size = u64::from_be_bytes(size);
    let is_possible = ((HEAD_LEN + TAIL_LEN) as u64..=(HEAD_LEN + MAX_LEN + TAIL_LEN) as u64).contains(&size);
    Ok(end.checked_sub(size).filter(|_| is_possible))
}

/// List that was found in a file, but not read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FoundList {
    /// Of the whole element.
    pub(crate) range: Range<u64>,
    /// Number of the track in the file.
    pub(crate) track: u64,
}

impl FoundList {
    /// Looks for a list that ends at `end`.
    pub(crate) fn before(source: &mut AnySource<'_>, end: u64, segment_start: u64) -> Result<Option<Self>> {
        let Some(start) = list_start(source, end)?.filter(|start| *start >= segment_start) else {
            return Ok(None);
        };
        let size = end - start;
        let mut head = [0; HEAD_LEN];
        if valid(source.read_at(start, &mut head))?.is_none() {
            return Ok(None);
        }
        let track = head[HEAD_LEN - 1];
        // The position is wrong if another program copied the file with other frames.
        let is_right = head[..] == encode_head(size, start - segment_start, track);
        Ok(is_right.then(|| Self {
            range: start..end,
            track: track.into(),
        }))
    }

    /// Returns the bytes of the same element for another position.
    pub(crate) fn moved(&self, source: &mut AnySource<'_>, start: u64, segment_start: u64) -> Result<Vec<u8>> {
        let size = self.range.end - self.range.start;
        let mut bytes = vec![0; usize::try_from(size).unwrap_or(0)];
        source.read_at(self.range.start, &mut bytes)?;
        let head = encode_head(size, start - segment_start, bytes[HEAD_LEN - 1]);
        bytes[..HEAD_LEN].copy_from_slice(&head);
        Ok(bytes)
    }

    /// What to erase so that the element is only a `Void` element: its marks.
    pub(crate) fn marks(&self) -> [Range<u64>; 2] {
        let first = self.range.start + 1 + SIZE_LEN as u64;
        let len = MARK.len() as u64;
        [first..first + len, self.range.end - len..self.range.end]
    }

    /// Reads the events, for a track of the reader. Returns `None` if they are damaged.
    pub(crate) fn read(&self, source: &mut AnySource<'_>, track: TrackNumber) -> Result<Option<EventList>> {
        let start = self.range.start + HEAD_LEN as u64;
        let len = usize::try_from(self.range.end - TAIL_LEN as u64 - start).unwrap_or(0);
        let mut bytes = vec![0; len];
        if valid(source.read_at(start, &mut bytes))?.is_none() {
            return Ok(None);
        }
        Ok(EventList::new(bytes, track, start))
    }
}

/// Compares a list with the blocks, one after the other, without having all of it in memory.
#[derive(Debug)]
pub(crate) struct EventListComparison {
    encoder: EventEncoder,
    /// What the file must have at `position`.
    expected: Vec<u8>,
    found: Vec<u8>,
    position: u64,
    end: u64,
    data: Vec<u8>,
    is_same: bool,
}

impl EventListComparison {
    /// `track` is the one that the headers tell.
    pub(crate) fn new(list: &FoundList, segment_start: u64, track: u8) -> Self {
        let Range { start, end } = list.range;
        Self {
            encoder: EventEncoder::default(),
            expected: encode_head(end - start, start - segment_start, track),
            found: Vec::new(),
            position: start,
            end,
            data: Vec::new(),
            is_same: true,
        }
    }

    /// Compares the next block of the track.
    pub(crate) fn add(&mut self, source: &mut AnySource<'_>, block: &Block) -> Result<()> {
        if !self.is_same {
            return Ok(());
        }
        // The list cannot tell these. The muxer then writes none, and never writes the other ones.
        let is_simple = block.is_keyframe && block.additions.is_empty() && block.discard_padding_ns.is_none();
        let ([range], Ok(timecode), true) = (block.frames.as_slice(), u64::try_from(block.timecode), is_simple) else {
            self.is_same = false;
            return Ok(());
        };
        if valid(source.read_frame(*range, &[], &mut self.data))?.is_none() {
            self.is_same = false;
            return Ok(());
        }
        self.encoder
            .put(&mut self.expected, timecode, block.duration, &self.data);
        if self.expected.len() >= PART_LEN {
            self.compare(source)?;
        }
        Ok(())
    }

    fn compare(&mut self, source: &mut AnySource<'_>) -> Result<()> {
        let position = self.position;
        self.position += self.expected.len() as u64;
        self.is_same &= self.position <= self.end;
        if self.is_same {
            self.found.resize(self.expected.len(), 0);
            self.is_same = valid(source.read_at(position, &mut self.found))?.is_some() && self.found == self.expected;
        }
        self.expected.clear();
        Ok(())
    }

    /// Returns whether the list has all these blocks and nothing else.
    pub(crate) fn finish(mut self, source: &mut AnySource<'_>, list: &FoundList) -> Result<bool> {
        self.expected
            .extend_from_slice(&encode_tail(list.range.end - list.range.start));
        self.compare(source)?;
        Ok(self.is_same && self.position == self.end)
    }
}

/// Whether the [list of the events](SegmentHeader::has_event_list) of a file is right.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum EventListCheck {
    /// There is no list, or only what a program left of one when it changed the file. There can still be events.
    Missing,
    /// The list has all the events of the file, and nothing else.
    Right,
    /// The list has something else than the events of the file, or misses some. This is also the result where the file is damaged,
    /// or when there are several lists.
    Wrong,
}

/// Compares the [list of the events](SegmentHeader::has_event_list) of a file with its events.
///
/// [`Reader::event_list`](crate::Reader::event_list) does not do this, since it does not read the whole file. This needs
/// no key: an encrypted list has the same bytes as the events. [`check_signatures`](crate::check_signatures) does the same for a
/// signed file.
///
/// # Errors
///
/// Fails when the input fails, or when its start is not the one of a WebM file.
pub fn check_event_list<R: Read + Seek>(input: R) -> Result<EventListCheck> {
    check_source(Source::new(input)?.as_dyn())
}

fn check_source(source: &mut AnySource<'_>) -> Result<EventListCheck> {
    let input = read_header(source, Detail::All)?;
    let mut checker = EventListChecker::new(source, &input)?;
    let mut cursor = Cursor::at(input.clusters_position());
    let is_whole = loop {
        let position = cursor.position();
        match valid(cursor.step(source, input.segment_stop()))? {
            Some(Step::Block(block)) => checker.add_block(source, &block)?,
            Some(Step::Other(element)) => checker.add_element(source, position, element)?,
            Some(Step::Cluster) => {}
            Some(Step::End) => break true,
            None => break false,
        }
    };
    checker.finish(source, &input, is_whole)
}

/// Compares the list of a file with its events, while something else goes through its clusters.
#[derive(Debug)]
pub(crate) struct EventListChecker {
    /// The one that the reader takes. It is never larger than what the muxer writes.
    found: Option<FoundList>,
    /// Positions of all the elements that are lists.
    lists: Vec<Range<u64>>,
    track: Option<u8>,
    comparison: Option<EventListComparison>,
}

impl EventListChecker {
    pub(crate) fn new(source: &mut AnySource<'_>, input: &InputHeader) -> Result<Self> {
        let lists = lists_before_clusters(source, input)?;
        let found = find(source, input.cues_position, input.segment_stop(), input.segment_start)?;
        let track = listed_track(input);
        let comparison = found
            .as_ref()
            .zip(track)
            .map(|(list, track)| EventListComparison::new(list, input.segment_start, track));
        Ok(Self {
            found,
            lists,
            track,
            comparison,
        })
    }

    /// Takes the next block of the file, of any track.
    pub(crate) fn add_block(&mut self, source: &mut AnySource<'_>, block: &Block) -> Result<()> {
        match &mut self.comparison {
            Some(comparison) if Some(block.track) == self.track.map(u64::from) => comparison.add(source, block),
            _ => Ok(()),
        }
    }

    /// Takes the next element that is neither a cluster nor a block. It starts at `position`.
    pub(crate) fn add_element(&mut self, source: &mut AnySource<'_>, position: u64, element: Element) -> Result<()> {
        if is_list(source, element)? {
            self.lists.push(position..element.end);
        }
        Ok(())
    }

    /// `is_whole` is whether everything up to the end of the file was given.
    pub(crate) fn finish(
        self,
        source: &mut AnySource<'_>,
        input: &InputHeader,
        is_whole: bool,
    ) -> Result<EventListCheck> {
        // Without a track of events, the reader shows no list.
        let Some(found) = self.found.filter(|_| self.track.is_some() || !is_whole) else {
            // When nothing is damaged, a mark that is not in one of these elements is in the data of a frame.
            let has_list = !self.lists.is_empty() || !is_whole && has_mark_at_end(source, input)?;
            return Ok(if has_list {
                EventListCheck::Wrong
            } else {
                EventListCheck::Missing
            });
        };
        let is_same = match self.comparison {
            Some(comparison) if is_whole && self.lists == [found.range.clone()] => comparison.finish(source, &found)?,
            _ => false,
        };
        Ok(if is_same {
            EventListCheck::Right
        } else {
            EventListCheck::Wrong
        })
    }
}

/// Looks for the end of a damaged list, where the reader looks for one. This finds it even after damaged clusters.
fn has_mark_at_end(source: &mut AnySource<'_>, input: &InputHeader) -> Result<bool> {
    for end in [input.cues_position, input.segment_stop()].into_iter().flatten() {
        let mut mark = [0; MARK.len()];
        let position = end.saturating_sub(MARK.len() as u64);
        if valid(source.read_at(position, &mut mark))?.is_some() && mark == *MARK {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Returns whether an element is a list, or was one before a program changed its header, its start or its end.
fn is_list(source: &mut AnySource<'_>, element: Element) -> Result<bool> {
    if element.len() < MARK.len() as u64 {
        return Ok(false);
    }
    for position in [element.start, element.end - MARK.len() as u64] {
        let mut mark = [0; MARK.len()];
        if valid(source.read_at(position, &mut mark))?.is_some() && mark == *MARK {
            return Ok(true);
        }
    }
    Ok(false)
}

fn lists_before_clusters(source: &mut AnySource<'_>, input: &InputHeader) -> Result<Vec<Range<u64>>> {
    let mut lists = Vec::new();
    let mut position = input.segment_start;
    while position < input.clusters_position() {
        let Some(element) = valid(source.child(position, input.clusters_position()))? else {
            break;
        };
        if is_list(source, element)? {
            lists.push(position..element.end);
        }
        position = element.end;
    }
    Ok(lists)
}

/// Looks for the list of a file: it ends where the index starts, or at the end of the segment when the index is before the
/// clusters. Nothing else must look for it: what the reader shows must be what the checks compare.
pub(crate) fn find(
    source: &mut AnySource<'_>,
    cues_position: Option<u64>,
    segment_stop: Option<u64>,
    segment_start: u64,
) -> Result<Option<FoundList>> {
    for end in [cues_position, segment_stop].into_iter().flatten() {
        if let Some(list) = FoundList::before(source, end, segment_start)? {
            return Ok(Some(list));
        }
    }
    Ok(None)
}

/// Writes an integer with 7 bits in each byte, the lowest ones first. All the bytes but the last one have their highest bit set.
fn put_integer(out: &mut Vec<u8>, mut value: u64) {
    while value > 0x7F {
        out.push(value.to_le_bytes()[0] | 0x80);
        value >>= 7;
    }
    out.push(value.to_le_bytes()[0]);
}

fn take_integer(bytes: &mut &[u8]) -> Option<u64> {
    let mut value = 0;
    for shift in (0..u64::BITS).step_by(7) {
        let (byte, rest) = bytes.split_first()?;
        *bytes = rest;
        let bits = u64::from(byte & 0x7F);
        if bits << shift >> shift != bits {
            return None;
        }
        value |= bits << shift;
        if byte & 0x80 == 0 {
            return Some(value);
        }
    }
    None
}

/// Puts the sign of a difference in its lowest bit, so that small ones are short.
fn zigzag(difference: u64) -> u64 {
    difference << 1 ^ 0u64.wrapping_sub(difference >> 63)
}

fn unzigzag(value: u64) -> u64 {
    value >> 1 ^ 0u64.wrapping_sub(value & 1)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)] // A panic is how a test fails.

    use super::*;

    fn to_bytes(events: &EventListWriter) -> Vec<u8> {
        let mut bytes = Vec::new();
        events
            .write(1000, 2, |part| {
                bytes.extend_from_slice(part);
                Ok::<_, ()>(())
            })
            .unwrap();
        bytes
    }

    #[test]
    fn integers_keep_their_value() {
        for value in [0, 1, 127, 128, 300, 1 << 32, u64::MAX - 1, u64::MAX] {
            let mut bytes = Vec::new();
            put_integer(&mut bytes, value);
            let mut rest = bytes.as_slice();
            assert_eq!(take_integer(&mut rest), Some(value));
            assert!(rest.is_empty());
            assert_eq!(
                take_integer(&mut &bytes[..bytes.len() - 1]),
                None,
                "{value} is cut short"
            );
            assert_eq!(unzigzag(zigzag(value)), value);
        }
        assert_eq!((zigzag(1), zigzag(u64::MAX)), (2, 1));
        assert_eq!(take_integer(&mut [0xFF; 10].as_slice()), None);
        assert_eq!(take_integer(&mut [0x80; 11].as_slice()), None);
    }

    #[test]
    fn events_keep_their_times_and_data() {
        let long = vec![7; 3 * PART_LEN];
        let events: [(u64, Option<u64>, &[u8]); 5] = [
            (40, Some(1000), b"key\n\na"),
            (20, None, b"key\n\nb"),
            (90_000_000, Some(0), &long),
            (90_000_001, Some(u64::MAX - 1), b"x"),
            (90_000_001, Some(1), &[3, 1, 2]),
        ];
        let mut writer = EventListWriter::default();
        for (timecode, duration, data) in events {
            writer.push(timecode, duration, data);
        }
        let bytes = to_bytes(&writer);
        assert_eq!(
            &bytes[bytes.len() - TAIL_LEN..][..8],
            (bytes.len() as u64).to_be_bytes()
        );
        let content = bytes[HEAD_LEN..bytes.len() - TAIL_LEN].to_vec();
        let mut header = SegmentHeader::new("test");
        let track = header.add_track(Track::text(TextKind::Metadata)).unwrap();
        assert_eq!(header.listed_track(), Some(track));
        let mut list = EventList::new(content, track, 0).unwrap();
        let mut data = Vec::new();
        for _ in 0..2 {
            for (timecode, duration, expected) in events {
                let event = list.next_event(&mut data).unwrap();
                assert_eq!((event.timecode, event.duration), (timecode, duration));
                assert!(data == expected);
            }
            assert_eq!(list.next_event(&mut data), None);
            list.rewind();
        }
    }

    #[test]
    fn a_list_that_is_too_long_is_not_written() {
        let mut writer = EventListWriter::default();
        let data = vec![0; 60_000];
        let count = MAX_LEN / (data.len() + 7);
        for _ in 0..count {
            writer.push(0, None, &data);
        }
        assert!(to_bytes(&writer).len() > count * data.len());
        writer.push(0, None, &data);
        writer.push(0, None, b"last");
        assert!(to_bytes(&writer).is_empty());
    }

    #[test]
    fn a_file_without_events_has_no_list() {
        assert!(to_bytes(&EventListWriter::default()).is_empty());
    }
}
