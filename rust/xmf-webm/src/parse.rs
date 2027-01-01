//! Reader for untrusted WebM files, tolerant to a damaged end.
//!
//! Sizes and offsets are checked against the length of the file before they are used, and every step moves forward, so
//! that memory and time stay proportional to the length of the file.

use std::io::{self, Read, Seek, SeekFrom};
use std::ops::Range;
use std::{error, fmt};

use crate::attachment::{read_attachments, Attachment};
use crate::chapters::{read_chapter_lists, ChapterList, Edition, FileIds};
use crate::ebml::{id, matroska_id, other_id};
use crate::encoding::{read_storage, Storage, TrackEncoding, TrackStorage};
use crate::event_list::list_start;
use crate::header::{
    AspectRatioType, BlockAddition, BlockAdditionMapping, Chromaticity, CodecId, Colour, Cropping, Dimensions,
    DisplayUnit, Interlacing, MasteringMetadata, OtherElement, Projection, StereoMode, Track, TrackNumber,
    TrackSettings, VideoSettings, MAX_BLACK_LUMINANCE, MAX_LUMINANCE, TRACK_TYPE_AUDIO, TRACK_TYPE_VIDEO,
};
use crate::journal::{Footer, Journal, Saved, FOOTER_LEN, MARKED};
use crate::metadata::{read_chapters, read_tags, InputTag};
use crate::mux::to_f32;
use crate::remux::TrackKind;
use crate::text::TextKind;
use crate::webvtt;

/// The EBML header may be preceded by garbage, up to this many bytes.
const MAX_LEADING_BYTES: u64 = 1024;

/// Limit on the memory used by names, tags and codec private data, all together.
const MAX_METADATA_BYTES: u64 = 64 * 1024 * 1024;

/// How much of a damaged file to search for its header.
const MAX_SEARCHED_HEADER: u64 = 1024 * 1024;

/// What an entry of a seek head costs in memory, to count it against [`MAX_METADATA_BYTES`].
const SEEK_ENTRY_LEN: u64 = 16;

/// What the description of additional data costs in memory, in the same way.
const MAPPING_LEN: u64 = 80;

/// Same for an [`OtherElement`], without its content.
const OTHER_LEN: u64 = 32;

/// Additional data of a block after this many are ignored. Real files have one or two.
const MAX_ADDITIONS: usize = 16;

/// Track numbers are read on one byte.
const MAX_TRACK_NUMBER: u64 = 127;

/// Largest frame that libwebm accepts.
const MAX_FRAME_LEN: u64 = i32::MAX as u64;

/// Sizes are below 2^56, so that no sum of an offset and a size can overflow.
const MAX_FILE_LEN: u64 = i64::MAX as u64 / 2;

/// How much is read at once. Larger reads do not go through the buffer.
const BUFFER_LEN: usize = 64 * 1024;

/// Error returned when a file cannot be read.
#[derive(Debug)]
#[non_exhaustive]
pub enum ParseError {
    /// The input failed.
    Io(io::Error),
    /// The file ends in the middle of its headers.
    Truncated {
        /// Offset of the incomplete element.
        offset: u64,
    },
    /// The file is not a valid WebM file.
    Invalid {
        /// Offset of the invalid data.
        offset: u64,
        /// What is wrong.
        reason: &'static str,
    },
    /// The frames of a track are compressed or encrypted, and this crate cannot undo it.
    Encoded {
        /// The track, by its position in the header.
        track: TrackNumber,
        /// How they are stored.
        encoding: TrackEncoding,
    },
    /// The key that was given for a track is not the one that its frames were encrypted with.
    WrongKey {
        /// The track, by its position in the header.
        track: TrackNumber,
    },
}

impl ParseError {
    pub(crate) fn invalid(offset: u64, reason: &'static str) -> Self {
        Self::Invalid { offset, reason }
    }
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(_) => write!(f, "failed to read the input"),
            Self::Truncated { offset } => write!(f, "the file is truncated at offset {offset}"),
            Self::Invalid { offset, reason } => write!(f, "invalid file at offset {offset}: {reason}"),
            Self::Encoded { track, encoding } => {
                let state = match encoding {
                    TrackEncoding::Compressed => "compressed",
                    TrackEncoding::Encrypted => "encrypted",
                };
                write!(f, "the frames of track {} are {state}", track.get())
            }
            Self::WrongKey { track } => write!(f, "the key of track {} is wrong", track.get()),
        }
    }
}

impl error::Error for ParseError {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for ParseError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

pub(crate) type Result<T, E = ParseError> = std::result::Result<T, E>;

/// Ignores a value that is not valid, for elements that libwebm does not check.
pub(crate) fn valid<T>(value: Result<T>) -> Result<Option<T>> {
    match value {
        Ok(value) => Ok(Some(value)),
        Err(error @ ParseError::Io(_)) => Err(error),
        Err(_) => Ok(None),
    }
}

/// Which settings to read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Detail {
    /// Only what libxmf copies.
    Libxmf,
    /// Everything that this crate can write in a WebM file.
    All,
    /// All the tracks, and what this crate does not know, for a Matroska file.
    Complete,
}

impl Detail {
    /// Returns whether to read what WebM does not allow. Without the feature, the compiler leaves out the code for it.
    #[inline]
    pub(crate) fn is_complete(self) -> bool {
        cfg!(feature = "matroska") && self == Self::Complete
    }
}

/// What files are read from.
pub(crate) trait Input: Read + Seek {}

impl<R: Read + Seek + ?Sized> Input for R {}

/// Random access to the bytes of a file.
///
/// The buffer is not a `BufReader`, which would be behind the `dyn` of [`AnySource`]: most reads are of a few bytes, and they
/// must not depend on the type of the input.
pub(crate) struct Source<R: ?Sized> {
    /// Bytes at `buffer_start` in the file. Only `buffer_len` of them are valid.
    buffer: Box<[u8]>,
    buffer_start: u64,
    buffer_len: usize,
    /// Where the input is. Absent after an error: nothing tells how much was read.
    position: Option<u64>,
    len: u64,
    /// What a change in place that did not finish has overwritten, sorted by place.
    saved: Vec<Saved>,
    metadata_left: u64,
    /// The last one, for [`AnySource`].
    input: R,
}

impl<R: fmt::Debug + ?Sized> fmt::Debug for Source<R> {
    /// Without the content of the buffer.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Source")
            .field("input", &&self.input)
            .field("position", &self.position)
            .field("len", &self.len)
            .finish_non_exhaustive()
    }
}

/// Source of any type. What reads it is only once in a program, whatever the types of its inputs are.
pub(crate) type AnySource<'input> = Source<dyn Input + 'input>;

/// Element whose payload is known to be within its parent.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Element {
    pub(crate) id: u32,
    pub(crate) start: u64,
    pub(crate) end: u64,
}

impl Element {
    pub(crate) fn len(&self) -> u64 {
        self.end - self.start
    }
}

/// Size field of an element.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ElementSize {
    pub(crate) value: u64,
    /// The size is the reserved value for unknown sizes. `value` is then meaningless.
    pub(crate) is_unknown: bool,
    pub(crate) payload: u64,
}

impl<R: Read + Seek> Source<R> {
    pub(crate) fn new(mut input: R) -> Result<Self> {
        let len = input.seek(SeekFrom::End(0))?;
        input.seek(SeekFrom::Start(0))?;
        if len > MAX_FILE_LEN {
            return Err(ParseError::invalid(0, "the file is too large"));
        }
        let mut source = Self {
            buffer: vec![0; BUFFER_LEN].into_boxed_slice(),
            buffer_start: 0,
            buffer_len: 0,
            position: Some(0),
            len,
            saved: Vec::new(),
            metadata_left: MAX_METADATA_BYTES,
            input,
        };
        source.as_dyn().find_saved()?;
        Ok(source)
    }

    /// Forgets the type of the input.
    pub(crate) fn as_dyn(&mut self) -> &mut AnySource<'_> {
        self
    }
}

impl<R: ?Sized> Source<R> {
    /// Length of the file.
    pub(crate) fn len(&self) -> u64 {
        self.len
    }
}

impl AnySource<'_> {
    /// Looks for what was added to the file since it was opened.
    pub(crate) fn refresh(&mut self) -> Result<()> {
        // The content of the buffer may have changed.
        self.buffer_len = 0;
        self.position = None;
        let len = self.input.seek(SeekFrom::End(0))?;
        self.position = Some(len);
        if len > MAX_FILE_LEN {
            return Err(ParseError::invalid(0, "the file is too large"));
        }
        self.len = len;
        self.metadata_left = MAX_METADATA_BYTES;
        // A file that grows is not changed in place, and its start should not be read each time.
        if !self.saved.is_empty() {
            self.saved.clear();
            self.find_saved()?;
        }
        Ok(())
    }

    /// Looks for what a change in place that did not finish has saved. From then on, the file is as it was before the change.
    fn find_saved(&mut self) -> Result<()> {
        let mut start = [0; MARKED.len()];
        if self.len < start.len() as u64 {
            return Ok(());
        }
        self.read_at(0, &mut start)?;
        if start != MARKED {
            return Ok(());
        }
        let Some(Journal { footer, saved, .. }) = self.find_journal()? else {
            return Ok(());
        };
        // The start of the file is only valid with another byte there.
        let mut mark = [0];
        if let Some(saved) = saved.first() {
            self.read_at(saved.from, &mut mark)?;
        }
        if mark != [0] {
            self.saved = saved;
            self.len = footer.old_len;
        }
        Ok(())
    }

    /// Returns the journal of a change in place at the end of the file, or before the list of the events that ends it.
    pub(crate) fn find_journal(&mut self) -> Result<Option<Journal>> {
        let len = self.len;
        if let Some(journal) = self.journal_before(len)? {
            return Ok(Some(journal));
        }
        match list_start(self, len)? {
            Some(end) => self.journal_before(end),
            None => Ok(None),
        }
    }

    fn journal_before(&mut self, end: u64) -> Result<Option<Journal>> {
        let Some(offset) = end.checked_sub(FOOTER_LEN as u64) else {
            return Ok(None);
        };
        let mut bytes = [0; FOOTER_LEN];
        self.read_at(offset, &mut bytes)?;
        let Some(footer) = Footer::parse(&bytes).filter(|footer| footer.old_len <= self.len) else {
            return Ok(None);
        };
        let Some((table, expected)) = footer.table(end).zip(footer.head(end)) else {
            return Ok(None);
        };
        let mut head = vec![0; expected.len()];
        self.read_at(footer.start, &mut head)?;
        if head != expected {
            return Ok(None);
        }
        let mut bytes = vec![0; usize::try_from(table.end - table.start).unwrap_or(0)];
        self.read_at(table.start, &mut bytes)?;
        let saved = footer.saved(&bytes, table.start);
        Ok(saved.map(|saved| Journal { footer, end, saved }))
    }

    /// Length of the file, with what a change in place that did not finish has added.
    pub(crate) fn real_len(&mut self) -> Result<u64> {
        let len = self.input.seek(SeekFrom::End(0))?;
        self.position = Some(len);
        Ok(len)
    }

    /// What a change in place that did not finish has overwritten, sorted by place.
    pub(crate) fn saved(&self) -> &[Saved] {
        &self.saved
    }

    /// Returns what the buffer has from `offset`.
    fn buffered(&self, offset: u64) -> &[u8] {
        let start = offset
            .checked_sub(self.buffer_start)
            .and_then(|start| usize::try_from(start).ok());
        let content = self.buffer.get(..self.buffer_len).unwrap_or_default();
        start.and_then(|start| content.get(start..)).unwrap_or_default()
    }

    /// Fills `out` with the bytes at `offset`. After an error, this can be called again.
    pub(crate) fn read_at(&mut self, offset: u64, out: &mut [u8]) -> Result<()> {
        if offset + out.len() as u64 > self.len {
            return Err(ParseError::Truncated { offset });
        }
        if !self.saved.is_empty() {
            return self.read_saved(offset, out);
        }
        match self.buffered(offset).get(..out.len()) {
            Some(bytes) => out.copy_from_slice(bytes),
            None => self.read_input(offset, out)?,
        }
        Ok(())
    }

    /// Does the same as [`read_at`](Self::read_at) for a file with saved bytes.
    #[cold]
    fn read_saved(&mut self, mut offset: u64, mut out: &mut [u8]) -> Result<()> {
        while !out.is_empty() {
            let index = self.saved.partition_point(|saved| saved.place.end <= offset);
            let (from, room) = match self.saved.get(index) {
                Some(saved) if saved.place.start <= offset => {
                    (saved.from + (offset - saved.place.start), saved.place.end - offset)
                }
                Some(saved) => (offset, saved.place.start - offset),
                None => (offset, u64::MAX),
            };
            let len = usize::try_from(room).map_or(out.len(), |room| room.min(out.len()));
            let (start, rest) = out.split_at_mut(len);
            self.read_input(from, start)?;
            offset += len as u64;
            out = rest;
        }
        Ok(())
    }

    /// Does the same as [`read_at`](Self::read_at) for what the buffer does not have, or only in part.
    fn read_input(&mut self, mut offset: u64, mut out: &mut [u8]) -> io::Result<()> {
        loop {
            let bytes = self.buffered(offset);
            let len = bytes.len().min(out.len());
            let (start, rest) = out.split_at_mut(len);
            start.copy_from_slice(&bytes[..len]);
            offset += len as u64;
            out = rest;
            if out.is_empty() {
                return Ok(());
            }
            if self.position.take() != Some(offset) {
                self.input.seek(SeekFrom::Start(offset))?;
            }
            if out.len() >= self.buffer.len() {
                self.input.read_exact(out)?;
                self.position = Some(offset + out.len() as u64);
                return Ok(());
            }
            self.buffer_len = 0;
            let len = loop {
                match self.input.read(&mut self.buffer) {
                    Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                    Ok(len) => break len,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    Err(error) => return Err(error),
                }
            };
            self.buffer_start = offset;
            self.buffer_len = len;
            self.position = Some(offset + len as u64);
        }
    }

    /// Reads a frame in `data`, which is replaced, and puts `prefix` before it.
    pub(crate) fn read_frame(&mut self, range: FrameRange, prefix: &[u8], data: &mut Vec<u8>) -> Result<()> {
        let len = prefix.len() + range.len;
        data.try_reserve(len.saturating_sub(data.len()))
            .map_err(|_| ParseError::Io(io::ErrorKind::OutOfMemory.into()))?;
        data.resize(len, 0);
        let (start, rest) = data.split_at_mut(prefix.len());
        start.copy_from_slice(prefix);
        self.read_at(range.offset, rest)
    }

    /// Reads the additional data of a block in `additions`, which is replaced.
    pub(crate) fn read_additions(
        &mut self,
        ranges: &[AdditionRange],
        additions: &mut Vec<BlockAddition>,
    ) -> Result<()> {
        additions.clear();
        for AdditionRange { id, range } in ranges {
            let mut data = Vec::new();
            self.read_frame(*range, &[], &mut data)?;
            additions.push(BlockAddition { id: *id, data });
        }
        Ok(())
    }

    /// Reads a variable-length integer that ends before `stop`, keeping its length marker.
    fn read_vint(&mut self, offset: u64, stop: Option<u64>) -> Result<(u64, u32)> {
        let bytes = self.buffered(offset).get(..8).and_then(|bytes| bytes.try_into().ok());
        // Not past the end of the file, which may have grown since it was opened.
        let next = bytes.map(u64::from_be_bytes);
        let next = next.filter(|_| offset + 8 <= self.len && self.saved.is_empty());
        let mut first = [0];
        match next {
            Some(next) => first = [next.to_be_bytes()[0]],
            None => self.read_at(offset, &mut first)?,
        }
        if first == [0] {
            return Err(ParseError::invalid(offset, "an integer is longer than 8 bytes"));
        }
        let len = first[0].leading_zeros() + 1;
        if stop.is_some_and(|stop| offset + u64::from(len) > stop) {
            return Err(ParseError::invalid(offset, "an integer overlaps the end of its parent"));
        }
        if let Some(next) = next {
            return Ok((next >> (64 - 8 * len), len));
        }
        let mut bytes = [0; 8];
        self.read_at(offset, &mut bytes[8 - len as usize..])?;
        Ok((u64::from_be_bytes(bytes), len))
    }

    /// Reads an element ID. Returns it with the offset that follows.
    pub(crate) fn read_id(&mut self, offset: u64, stop: Option<u64>) -> Result<(u32, u64)> {
        let (id, len) = self.read_vint(offset, stop)?;
        let id = u32::try_from(id).map_err(|_| ParseError::invalid(offset, "an element ID is longer than 4 bytes"))?;
        Ok((id, offset + u64::from(len)))
    }

    pub(crate) fn read_size(&mut self, offset: u64, stop: Option<u64>) -> Result<ElementSize> {
        let (value, len) = self.read_vint(offset, stop)?;
        let mask = (1 << (7 * len)) - 1;
        Ok(ElementSize {
            value: value & mask,
            is_unknown: value & mask == mask,
            payload: offset + u64::from(len),
        })
    }

    /// Reads the header of a child that must end before `stop`.
    pub(crate) fn child(&mut self, offset: u64, stop: u64) -> Result<Element> {
        let (id, size_offset) = self.read_id(offset, Some(stop))?;
        let size = self.read_size(size_offset, Some(stop))?;
        if size.value > stop - size.payload {
            return Err(ParseError::invalid(offset, "an element overlaps the end of its parent"));
        }
        Ok(Element {
            id,
            start: size.payload,
            end: size.payload + size.value,
        })
    }

    pub(crate) fn uint(&mut self, element: Element) -> Result<u64> {
        let bytes = self.integer_bytes(element)?;
        let value = u64::from_be_bytes(bytes);
        // libwebm handles integers as signed.
        if value > i64::MAX as u64 {
            return Err(ParseError::invalid(element.start, "an integer is too large"));
        }
        Ok(value)
    }

    fn positive_uint(&mut self, element: Element) -> Result<u64> {
        match self.uint(element)? {
            0 => Err(ParseError::invalid(element.start, "an integer is zero")),
            value => Ok(value),
        }
    }

    fn positive_u32(&mut self, element: Element) -> Result<u32> {
        u32::try_from(self.positive_uint(element)?)
            .map_err(|_| ParseError::invalid(element.start, "an integer does not fit in 32 bits"))
    }

    fn u32(&mut self, element: Element) -> Result<u32> {
        u32::try_from(self.uint(element)?)
            .map_err(|_| ParseError::invalid(element.start, "an integer does not fit in 32 bits"))
    }

    fn int(&mut self, element: Element) -> Result<i64> {
        let bytes = self.integer_bytes(element)?;
        // Moves the sign bit of the shortened integer in place, then extends it.
        let unused_bits = 64 - 8 * element.len();
        Ok((i64::from_be_bytes(bytes) << unused_bits) >> unused_bits)
    }

    pub(crate) fn integer_bytes(&mut self, element: Element) -> Result<[u8; 8]> {
        let mut bytes = [0; 8];
        match usize::try_from(element.len()) {
            Ok(len @ 1..=8) => self.read_at(element.start, &mut bytes[8 - len..])?,
            _ => return Err(ParseError::invalid(element.start, "an integer has an invalid length")),
        }
        Ok(bytes)
    }

    fn any_float(&mut self, element: Element) -> Result<f64> {
        match element.len() {
            4 => {
                let mut bytes = [0; 4];
                self.read_at(element.start, &mut bytes)?;
                Ok(f64::from(f32::from_be_bytes(bytes)))
            }
            8 => {
                let mut bytes = [0; 8];
                self.read_at(element.start, &mut bytes)?;
                Ok(f64::from_be_bytes(bytes))
            }
            _ => Err(ParseError::invalid(element.start, "a float has an invalid length")),
        }
    }

    fn float(&mut self, element: Element) -> Result<f64> {
        let value = self.any_float(element)?;
        if value.is_finite() {
            Ok(value)
        } else {
            Err(ParseError::invalid(element.start, "a float is not finite"))
        }
    }

    /// Reads a float in `range` that can be stored on 32 bits.
    fn float_in(&mut self, element: Element, range: std::ops::RangeInclusive<f64>) -> Result<f32> {
        self.known_float(element, range)?
            .ok_or_else(|| ParseError::invalid(element.start, "a float is out of range"))
    }

    /// Reads a float, or `None` if it is not in `range` or cannot be stored on 32 bits.
    fn known_float(&mut self, element: Element, range: std::ops::RangeInclusive<f64>) -> Result<Option<f32>> {
        let value = self.any_float(element)?;
        let is_subnormal = value > 0.0 && value < f64::from(f32::MIN_POSITIVE);
        Ok((!is_subnormal && range.contains(&value)).then(|| to_f32(value)))
    }

    pub(crate) fn charge_metadata(&mut self, offset: u64, bytes: u64) -> Result<()> {
        self.metadata_left = self
            .metadata_left
            .checked_sub(bytes)
            .ok_or_else(|| ParseError::invalid(offset, "the file has too much metadata"))?;
        Ok(())
    }

    pub(crate) fn bytes(&mut self, element: Element) -> Result<Vec<u8>> {
        self.charge_metadata(element.start, element.len())?;
        let len = usize::try_from(element.len())
            .map_err(|_| ParseError::invalid(element.start, "an element is too large"))?;
        let mut bytes = vec![0; len];
        self.read_at(element.start, &mut bytes)?;
        Ok(bytes)
    }

    /// Reads text, which may be padded with null bytes.
    pub(crate) fn text(&mut self, element: Element) -> Result<Vec<u8>> {
        let mut text = self.bytes(element)?;
        if let Some(end) = text.iter().position(|byte| *byte == 0) {
            text.truncate(end);
        }
        Ok(text)
    }
}

/// Everything read before the first cluster.
#[derive(Debug)]
pub(crate) struct InputHeader {
    pub(crate) info: InputInfo,
    pub(crate) tracks: Vec<InputTrack>,
    pub(crate) tags: Vec<InputTag>,
    /// Lists of chapters, which are not empty. Only with [`Detail::All`], and then only the first one.
    pub(crate) chapters: Vec<ChapterList>,
    /// Only with [`Detail::All`].
    pub(crate) attachments: Vec<Attachment>,
    pub(crate) clusters: ClusterScanner,
    /// Positions in the cues are relative to this one.
    pub(crate) segment_start: u64,
    /// Whether the size of the segment was not written, as in live recordings.
    pub(crate) is_unfinished: bool,
    /// Whether the file says that it is Matroska, and not WebM.
    pub(crate) is_matroska: bool,
    /// Whether this was read with [`Detail::Complete`], for a Matroska file.
    pub(crate) is_complete: bool,
    /// Where the cues are said to be. Only with [`Detail::All`].
    pub(crate) cues_position: Option<u64>,
    /// Where there may be tags, chapters and attachments after the first cluster. Only with [`Detail::All`].
    pub(crate) later_positions: Vec<u64>,
}

impl InputHeader {
    /// Duration in timecode units, unless it is only a placeholder.
    ///
    /// libwebm, and the muxer of this crate, write a duration of 1 until they know it. It stays there when a recording is interrupted.
    pub(crate) fn duration(&self) -> Option<f64> {
        let is_placeholder = |duration: &f64| self.is_unfinished && (*duration - 1.0).abs() < 0.01;
        self.info.duration.filter(|duration| !is_placeholder(duration))
    }

    /// End of the segment, when it is known and within the file.
    pub(crate) fn segment_stop(&self) -> Option<u64> {
        self.clusters.segment_stop
    }

    /// Ignores the texts that are stored as only Matroska allows, like the other tracks that WebM does not have.
    pub(crate) fn leave_out_matroska_texts(&mut self) {
        for track in &mut self.tracks {
            let is_webm = !track.is_matroska_webvtt;
            let description = track.description.take();
            track.description = description.filter(|track| is_webm && track.codec_id != CodecId::Srt);
        }
    }

    /// Ignores the track of the signatures, which are not right for a changed copy.
    pub(crate) fn leave_out_signatures(&mut self) {
        if let Some(track) = self.tracks.last_mut() {
            track.description = track.description.take().filter(|track| !track.is_signatures());
        }
    }

    /// Position of the first element that may be a cluster.
    pub(crate) fn clusters_position(&self) -> u64 {
        self.clusters.position
    }
}

/// Entry of the index of a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Cue {
    pub(crate) timecode: i64,
    /// From the start of the file.
    pub(crate) cluster_position: u64,
    /// Position of the block, from the start of the payload of the cluster.
    pub(crate) block_position: Option<u64>,
}

/// Index of a file.
#[derive(Debug, Default)]
pub(crate) struct Cues {
    pub(crate) points: Vec<Cue>,
    /// Whether some tell where their block is in its cluster, or how long it lasts.
    pub(crate) are_detailed: bool,
}

/// General information about the input.
#[derive(Debug)]
pub(crate) struct InputInfo {
    pub(crate) timecode_scale_ns: u64,
    /// In timecode units.
    pub(crate) duration: Option<f64>,
    pub(crate) title: Option<Vec<u8>>,
    pub(crate) date_utc_ns: Option<i64>,
    /// Only with [`Detail::Complete`], as well as the next ones.
    pub(crate) ids: FileIds,
    pub(crate) other_elements: Vec<OtherElement>,
}

/// Track of the input. Only video, audio, WebVTT and SRT tracks are described, and the last two only with [`Detail::All`].
#[derive(Debug)]
pub(crate) struct InputTrack {
    pub(crate) number: u64,
    pub(crate) kind: TrackKind,
    /// As it is in the file, even without a description.
    pub(crate) codec_id: Vec<u8>,
    pub(crate) description: Option<Track>,
    /// Only with [`Detail::All`].
    pub(crate) storage: Storage,
    /// Whether the texts are in WebVTT, but stored as in Matroska files. The description is then the one of a WebM track.
    pub(crate) is_matroska_webvtt: bool,
}

/// Position in the sequence of clusters.
#[derive(Debug, Clone)]
pub(crate) struct ClusterScanner {
    position: u64,
    segment_stop: Option<u64>,
}

/// Position in the blocks of a cluster.
#[derive(Debug)]
pub(crate) struct Cluster {
    timecode: u64,
    /// Whether it tells the size of the previous one.
    pub(crate) has_previous_size: bool,
    position: u64,
    /// Absent when the size of the cluster is unknown, as in live recordings.
    stop: Option<u64>,
}

/// Block, which contains several frames when it uses lacing.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Block {
    pub(crate) track: u64,
    /// Absolute timecode, which may be negative.
    pub(crate) timecode: i64,
    pub(crate) is_keyframe: bool,
    /// Whether its frames are only there for the next ones, and must not be shown.
    pub(crate) is_invisible: bool,
    /// Duration of all the frames together, in timecode units.
    pub(crate) duration: Option<u64>,
    pub(crate) discard_padding_ns: Option<i64>,
    pub(crate) additions: Vec<AdditionRange>,
    pub(crate) frames: Vec<FrameRange>,
}

/// Where additional data of a block is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AdditionRange {
    pub(crate) id: u64,
    pub(crate) range: FrameRange,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FrameRange {
    pub(crate) offset: u64,
    pub(crate) len: usize,
}

pub(crate) fn read_header(source: &mut AnySource<'_>, detail: Detail) -> Result<InputHeader> {
    let InputSegment {
        start: segment_start,
        stop: segment_stop,
        is_unfinished,
        is_matroska,
        ..
    } = find_segment(source)?;
    // A WebM file has nothing more.
    let detail = if is_matroska { detail } else { detail.min(Detail::All) };
    let mut position = segment_start;

    let mut cues_position = None;
    let mut info = None;
    let mut tracks = None;
    let mut tags = None;
    let mut chapters = Vec::new();
    let mut attachments = Vec::new();
    let mut seek_entries = Vec::new();
    while position < segment_stop.unwrap_or(source.len) {
        let (id, size_offset) = source.read_id(position, segment_stop)?;
        if id == id::CLUSTER {
            break;
        }
        let size = source.read_size(size_offset, segment_stop)?;
        let element = Element {
            id,
            start: size.payload,
            end: size.payload + size.value,
        };
        if segment_stop.is_some_and(|stop| element.end > stop) {
            return Err(ParseError::invalid(
                position,
                "an element overlaps the end of the segment",
            ));
        }
        if element.end > source.len {
            return Err(ParseError::Truncated { offset: position });
        }
        match id {
            id::SEEK_HEAD if detail >= Detail::All => {
                seek_entries.extend(valid(read_seek_head(source, element))?.unwrap_or_default());
            }
            id::CUES if detail >= Detail::All => cues_position = Some(position),
            id::INFO if info.is_some() => return Err(ParseError::invalid(position, "duplicate segment information")),
            id::INFO => info = Some(read_info(source, element, detail)?),
            id::TRACKS if tracks.is_some() => return Err(ParseError::invalid(position, "duplicate tracks")),
            id::TRACKS => tracks = Some(read_tracks(source, element, detail)?),
            id::TAGS if detail >= Detail::All => {
                let more = valid(read_tags(source, element, detail))?;
                tags.get_or_insert_with(Vec::new).extend(more.unwrap_or_default());
            }
            id::TAGS if tags.is_none() => tags = Some(read_tags(source, element, detail)?),
            id::CHAPTERS if detail >= Detail::All && chapters.is_empty() => {
                chapters = read_all_chapters(source, element, detail)?;
            }
            id::ATTACHMENTS if detail >= Detail::All && attachments.is_empty() => {
                attachments = valid(read_attachments(source, element, detail))?.unwrap_or_default();
            }
            _ => {}
        }
        position = element.end;
    }

    if detail >= Detail::All {
        // A seek head without enough room can have the rest of its entries in another one, after the clusters.
        let is_later = |entry: &&(u64, u64), id: u32| {
            entry.0 == u64::from(id) && segment_start.saturating_add(entry.1) >= position
        };
        let other = seek_entries.iter().find(|entry| is_later(entry, id::SEEK_HEAD));
        if let Some(element) = other.and_then(|entry| later_child(source, entry.1, segment_start)) {
            let element = valid(element)?.filter(|element| element.id == id::SEEK_HEAD);
            if let Some(element) = element {
                seek_entries.extend(valid(read_seek_head(source, element))?.unwrap_or_default());
            }
        }
        // `mkvpropedit` moves the information there when a longer title does not fit.
        let other = seek_entries.iter().find(|entry| is_later(entry, id::INFO));
        if let Some(element) = other.and_then(|entry| later_child(source, entry.1, segment_start)) {
            let element = valid(element)?.filter(|element| element.id == id::INFO && info.is_none());
            if let Some(element) = element {
                info = Some(read_info(source, element, detail)?);
            }
        }
    }

    let missing = |reason| {
        if segment_stop.is_none() && position >= source.len {
            ParseError::Truncated { offset: position }
        } else {
            ParseError::invalid(position, reason)
        }
    };
    let positions_of = |id: u32| {
        let entries = seek_entries.iter().filter(move |(target, _)| *target == u64::from(id));
        entries.map(|(_, offset)| segment_start.saturating_add(*offset))
    };
    let later_ids = [id::TAGS, id::CHAPTERS, id::ATTACHMENTS];
    let mut later_positions: Vec<_> = later_ids.into_iter().flat_map(positions_of).collect();
    later_positions.retain(|target| *target >= position);
    later_positions.sort_unstable();
    later_positions.dedup();
    Ok(InputHeader {
        info: info.ok_or_else(|| missing("the segment information is missing"))?,
        tracks: tracks.ok_or_else(|| missing("the tracks are missing"))?,
        tags: tags.unwrap_or_default(),
        chapters,
        attachments,
        clusters: ClusterScanner { position, segment_stop },
        segment_start,
        is_unfinished,
        is_matroska,
        is_complete: detail.is_complete(),
        cues_position: cues_position.or_else(|| positions_of(id::CUES).next()),
        later_positions,
    })
}

/// Returns the header of an element that a seek head lists, or `None` if it is after the end of the file.
fn later_child(source: &mut AnySource<'_>, offset: u64, segment_start: u64) -> Option<Result<Element>> {
    let position = segment_start.checked_add(offset)?;
    (position < source.len).then(|| source.child(position, source.len))
}

impl InputHeader {
    /// Looks for the information and the tracks of a file whose header is damaged, before `stop`.
    pub(crate) fn find(source: &mut AnySource<'_>, stop: u64, detail: Detail) -> Result<Option<Self>> {
        const ID_LEN: usize = 4;

        let len = usize::try_from(stop.min(MAX_SEARCHED_HEADER)).unwrap_or(0);
        let mut bytes = vec![0; len];
        source.read_at(0, &mut bytes)?;
        let mut info = None;
        let mut tracks = None;
        for (position, id) in (0..).zip(bytes.windows(ID_LEN)) {
            if info.is_none() && id == id::INFO.to_be_bytes() {
                let element = valid(source.child(position, stop))?;
                info = match element {
                    Some(element) => valid(read_info(source, element, detail))?,
                    None => None,
                };
            }
            if tracks.is_none() && id == id::TRACKS.to_be_bytes() {
                let element = valid(source.child(position, stop))?;
                tracks = match element {
                    Some(element) => valid(read_tracks(source, element, detail))?,
                    None => None,
                };
            }
        }
        let Some((info, tracks)) = info.zip(tracks) else {
            return Ok(None);
        };
        let mut header = Self::without_clusters(info, tracks);
        if detail.is_complete() {
            // What tells whether this is a Matroska file can be lost too.
            let is_matroska = |track: &InputTrack| {
                let track = track.description.as_ref();
                track.is_some_and(|track| matches!(track.codec_id, CodecId::Srt | CodecId::Other(_)))
            };
            if !header.tracks.iter().any(is_matroska) {
                return Self::find(source, stop, Detail::All);
            }
            header.is_complete = true;
        }
        Ok(Some(header))
    }

    /// Keeps only what another recording with the same settings also has.
    pub(crate) fn with_only_tracks(self) -> Self {
        let info = InputInfo {
            timecode_scale_ns: self.info.timecode_scale_ns,
            duration: None,
            title: None,
            date_utc_ns: None,
            ids: FileIds::default(),
            other_elements: Vec::new(),
        };
        Self::without_clusters(info, self.tracks)
    }

    fn without_clusters(info: InputInfo, tracks: Vec<InputTrack>) -> Self {
        Self {
            info,
            tracks,
            tags: Vec::new(),
            chapters: Vec::new(),
            attachments: Vec::new(),
            clusters: ClusterScanner {
                position: 0,
                segment_stop: None,
            },
            segment_start: 0,
            is_unfinished: true,
            // Only the damaged files that are repaired come here, where it does not matter.
            is_matroska: false,
            is_complete: false,
            cues_position: None,
            later_positions: Vec::new(),
        }
    }

    /// Forgets where the segment ends, for a file where this can be wrong.
    pub(crate) fn forget_end(&mut self) {
        self.clusters.segment_stop = None;
    }

    /// Adds the tags, chapters or attachments at `position`, if there are some there.
    pub(crate) fn read_later(&mut self, source: &mut AnySource<'_>, position: u64) -> Result<()> {
        let Some(element) = valid(source.child(position, source.len))? else {
            return Ok(());
        };
        let detail = if self.is_complete {
            Detail::Complete
        } else {
            Detail::All
        };
        match element.id {
            id::TAGS => self
                .tags
                .extend(valid(read_tags(source, element, detail))?.unwrap_or_default()),
            id::CHAPTERS if self.chapters.is_empty() => {
                self.chapters = read_all_chapters(source, element, detail)?;
            }
            id::ATTACHMENTS if self.attachments.is_empty() => {
                self.attachments = valid(read_attachments(source, element, detail))?.unwrap_or_default();
            }
            _ => {}
        }
        Ok(())
    }
}

/// Reads the lists of chapters, or only the first one when the file is not read for a complete copy.
fn read_all_chapters(source: &mut AnySource<'_>, element: Element, detail: Detail) -> Result<Vec<ChapterList>> {
    if detail.is_complete() {
        return read_chapter_lists(source, element);
    }
    let chapters = valid(read_chapters(source, element))?.unwrap_or_default();
    Ok(if chapters.is_empty() {
        Vec::new()
    } else {
        vec![ChapterList::new(Edition::default(), chapters)]
    })
}

/// Reads the IDs of the elements in the segment, and their positions from its start, up to where this is damaged.
pub(crate) fn read_seek_head(source: &mut AnySource<'_>, parent: Element) -> Result<Vec<(u64, u64)>> {
    let mut entries = Vec::new();
    let mut position = parent.start;
    while position < parent.end {
        let Some(element) = valid(source.child(position, parent.end))? else {
            break;
        };
        if element.id == id::SEEK {
            source.charge_metadata(position, SEEK_ENTRY_LEN)?;
            entries.extend(valid(read_seek_entry(source, element))?.flatten());
        }
        position = element.end;
    }
    Ok(entries)
}

fn read_seek_entry(source: &mut AnySource<'_>, parent: Element) -> Result<Option<(u64, u64)>> {
    let mut target_id = None;
    let mut target_position = None;
    let mut position = parent.start;
    while position < parent.end {
        let element = source.child(position, parent.end)?;
        match element.id {
            id::SEEK_ID => target_id = Some(source.uint(element)?),
            id::SEEK_POSITION => target_position = Some(source.uint(element)?),
            _ => {}
        }
        position = element.end;
    }
    Ok(target_id.zip(target_position))
}

/// Reads the cues at `position`, up to where they are damaged. Fails if there are no cues there.
///
/// The number of the main track tells which position to use when a cue point has several.
pub(crate) fn read_cues(
    source: &mut AnySource<'_>,
    position: u64,
    segment_start: u64,
    main_track: Option<u64>,
) -> Result<Cues> {
    let parent = source.child(position, source.len)?;
    if parent.id != id::CUES {
        return Err(ParseError::invalid(position, "the cues are not at their position"));
    }
    let mut cues = Cues::default();
    let mut position = parent.start;
    while position < parent.end {
        let Some(element) = valid(source.child(position, parent.end))? else {
            break;
        };
        if element.id == id::CUE_POINT {
            if let Some((timecode, position)) = valid(read_cue_point(source, element, main_track))?.flatten() {
                cues.are_detailed |= position.block.is_some() || position.has_duration;
                cues.points.push(Cue {
                    timecode,
                    cluster_position: segment_start + position.cluster,
                    block_position: position.block,
                });
            }
        }
        position = element.end;
    }
    Ok(cues)
}

/// Position in a cue point.
#[derive(Debug, Clone, Copy)]
struct CuePosition {
    track: Option<u64>,
    cluster: u64,
    block: Option<u64>,
    has_duration: bool,
}

/// Returns the time of a cue point, and the position that it gives for the main track, or else the first one.
fn read_cue_point(
    source: &mut AnySource<'_>,
    parent: Element,
    main_track: Option<u64>,
) -> Result<Option<(i64, CuePosition)>> {
    let mut timecode = None;
    let mut chosen: Option<CuePosition> = None;
    let mut position = parent.start;
    while position < parent.end {
        let element = source.child(position, parent.end)?;
        match element.id {
            id::CUE_TIME => timecode = i64::try_from(source.uint(element)?).ok(),
            id::CUE_TRACK_POSITIONS => {
                let found = read_cue_position(source, element)?;
                let is_better = |found: &CuePosition| chosen.is_none() || found.track == main_track;
                chosen = found.filter(is_better).or(chosen);
            }
            _ => {}
        }
        position = element.end;
    }
    Ok(timecode.zip(chosen))
}

fn read_cue_position(source: &mut AnySource<'_>, parent: Element) -> Result<Option<CuePosition>> {
    let mut track = None;
    let mut cluster = None;
    let mut block = None;
    let mut has_duration = false;
    let mut position = parent.start;
    while position < parent.end {
        let element = source.child(position, parent.end)?;
        match element.id {
            id::CUE_TRACK => track = valid(source.uint(element))?,
            id::CUE_CLUSTER_POSITION => cluster = Some(source.uint(element)?),
            id::CUE_RELATIVE_POSITION => block = valid(source.uint(element))?,
            id::CUE_DURATION => has_duration = true,
            _ => {}
        }
        position = element.end;
    }
    Ok(cluster.map(|cluster| CuePosition {
        track,
        cluster,
        block,
        has_duration,
    }))
}

struct InputSegment {
    /// Start of the payload.
    start: u64,
    /// End of the payload, when it is known and within the file.
    stop: Option<u64>,
    /// Start of the size field, which ends where the payload starts.
    size_start: u64,
    /// Whether the size was not written.
    is_unfinished: bool,
    /// Whether the document type is the one of Matroska.
    is_matroska: bool,
}

/// Returns where the size of the segment is, and its end. Returns `None` if the size was not written, or is wrong.
pub(crate) fn find_finished_segment(source: &mut AnySource<'_>) -> Result<Option<(Range<u64>, u64)>> {
    let segment = find_segment(source)?;
    Ok(segment.stop.map(|stop| (segment.size_start..segment.start, stop)))
}

/// Returns where the content of the segment starts, and its end if it is known.
pub(crate) fn find_segment_start(source: &mut AnySource<'_>) -> Result<(u64, Option<u64>)> {
    find_segment(source).map(|segment| (segment.start, segment.stop))
}

fn find_segment(source: &mut AnySource<'_>) -> Result<InputSegment> {
    let [first_byte, ..] = id::EBML.to_be_bytes();
    let mut position = 0;
    loop {
        let mut byte = [0];
        source.read_at(position, &mut byte)?;
        if byte == [first_byte] {
            break;
        }
        position += 1;
        if position >= MAX_LEADING_BYTES || position == source.len {
            return Err(ParseError::invalid(0, "the EBML header is missing"));
        }
    }

    let (id, size_offset) = source.read_id(position, None)?;
    let size = source.read_size(size_offset, None)?;
    let ebml = Element {
        id,
        start: size.payload,
        end: size.payload + size.value,
    };
    if ebml.id != id::EBML {
        return Err(ParseError::invalid(position, "the EBML header is missing"));
    }
    if ebml.end > source.len {
        return Err(ParseError::Truncated { offset: position });
    }
    let doc_type = read_doc_type(source, ebml)?;

    position = ebml.end;
    loop {
        let (id, size_offset) = source.read_id(position, None)?;
        let size = source.read_size(size_offset, None)?;
        let end = size.payload + size.value;
        if id == id::SEGMENT {
            // A segment that ends after the file was cut short, hence its size means nothing.
            let stop = Some(end).filter(|end| !size.is_unknown && *end <= source.len);
            return Ok(InputSegment {
                start: size.payload,
                stop,
                size_start: size_offset,
                is_unfinished: size.is_unknown,
                is_matroska: doc_type == b"matroska",
            });
        }
        if size.is_unknown {
            return Err(ParseError::invalid(position, "an element has an unknown size"));
        }
        position = end;
    }
}

/// Checks the EBML header, and returns the document type. It is empty when it is damaged, since it does not matter to read the file.
fn read_doc_type(source: &mut AnySource<'_>, parent: Element) -> Result<Vec<u8>> {
    let mut doc_type = None;
    let mut position = parent.start;
    while position < parent.end {
        let element = source.child(position, parent.end)?;
        let is_supported = match element.id {
            id::EBML_MAX_ID_LENGTH => source.positive_uint(element)? <= 4,
            id::EBML_MAX_SIZE_LENGTH => source.positive_uint(element)? <= 8,
            _ => true,
        };
        if !is_supported {
            return Err(ParseError::invalid(position, "the EBML header is not supported"));
        }
        if element.id == id::DOC_TYPE {
            doc_type = Some(valid(source.text(element))?.unwrap_or_default());
        }
        position = element.end;
    }
    doc_type.ok_or_else(|| ParseError::invalid(parent.start, "the document type is missing"))
}

fn read_info(source: &mut AnySource<'_>, parent: Element, detail: Detail) -> Result<InputInfo> {
    let mut timecode_scale_ns = 1_000_000;
    let mut duration = None;
    let mut title = None;
    let mut date_utc_ns = None;
    let mut ids = FileIds::default();
    let mut other_elements = Vec::new();
    let mut position = parent.start;
    while position < parent.end {
        let element = source.child(position, parent.end)?;
        match element.id {
            id::TIMECODE_SCALE => timecode_scale_ns = source.positive_uint(element)?,
            id::DURATION => {
                let value = source.float(element)?;
                if value < 0.0 {
                    return Err(ParseError::invalid(position, "the duration is negative"));
                }
                duration = Some(value);
            }
            id::TITLE if detail >= Detail::All => title = Some(source.text(element)?).filter(|title| !title.is_empty()),
            id::DATE_UTC if detail >= Detail::All => date_utc_ns = valid(source.int(element))?,
            id::TITLE | id::DATE_UTC | id::MUXING_APP | id::WRITING_APP => {}
            _ if detail.is_complete() => {
                if !ids.read(source, element)? {
                    keep_other(source, element, &mut other_elements)?;
                }
            }
            _ => {}
        }
        position = element.end;
    }

    // libwebm computes the duration in whole nanoseconds.
    #[allow(clippy::cast_precision_loss)]
    let scale = timecode_scale_ns as f64;
    let duration_ns = duration.map(|duration| duration * scale);
    #[allow(clippy::cast_precision_loss)]
    if duration_ns.is_some_and(|duration| duration > i64::MAX as f64) {
        return Err(ParseError::invalid(parent.start, "the duration is too large"));
    }
    Ok(InputInfo {
        timecode_scale_ns,
        duration: duration_ns.map(|duration| duration.trunc() / scale),
        title,
        date_utc_ns,
        ids,
        other_elements,
    })
}

fn read_tracks(source: &mut AnySource<'_>, parent: Element, detail: Detail) -> Result<Vec<InputTrack>> {
    let mut tracks: Vec<InputTrack> = Vec::new();
    let mut position = parent.start;
    while position < parent.end {
        let element = source.child(position, parent.end)?;
        if element.id == id::TRACK_ENTRY && element.len() > 0 {
            let track = read_track(source, element, detail)?;
            if tracks.iter().any(|other| other.number == track.number) {
                return Err(ParseError::invalid(position, "two tracks have the same number"));
            }
            tracks.push(track);
        }
        position = element.end;
    }
    Ok(tracks)
}

fn read_track(source: &mut AnySource<'_>, parent: Element, detail: Detail) -> Result<InputTrack> {
    let mut number = None;
    let mut track_type = None;
    let mut codec_id = None;
    let mut name = None;
    let mut codec_private = None;
    let mut codec_delay_ns = 0;
    let mut seek_pre_roll_ns = 0;
    let mut video = None;
    let mut audio = None;
    let mut storage = TrackStorage::default();
    let mut encodings = None;

    let mut position = parent.start;
    while position < parent.end {
        let element = source.child(position, parent.end)?;
        match element.id {
            id::TRACK_NUMBER => {
                number = Some(source.positive_uint(element)?).filter(|number| *number <= MAX_TRACK_NUMBER);
            }
            id::TRACK_TYPE => track_type = Some(source.positive_uint(element)?),
            id::CODEC_ID => codec_id = Some(source.text(element)?),
            id::NAME => name = Some(source.text(element)?),
            id::CODEC_PRIVATE => codec_private = Some(source.bytes(element)?).filter(|data| !data.is_empty()),
            id::CODEC_DELAY => codec_delay_ns = source.uint(element)?,
            id::SEEK_PRE_ROLL => seek_pre_roll_ns = source.uint(element)?,
            id::VIDEO => video = Some(element),
            id::AUDIO => audio = Some(element),
            id::CONTENT_ENCODINGS => {
                storage = read_storage(source, element)?;
                encodings = Some(element);
            }
            _ => {}
        }
        position = element.end;
    }

    let number = number.ok_or_else(|| ParseError::invalid(parent.start, "a track has no valid number"))?;
    let kind = match track_type {
        Some(TRACK_TYPE_VIDEO) => TrackKind::Video,
        Some(TRACK_TYPE_AUDIO) => TrackKind::Audio,
        Some(TextKind::SUBTITLE_TYPE) => TrackKind::Text,
        _ => TrackKind::Other,
    };
    let original_codec_id = codec_id.clone().unwrap_or_default();
    // A copy can have what cannot be read as it is, with what tells how to read it.
    let kept_encodings = match encodings
        .filter(|_| detail.is_complete() && storage.is_unreadable() && storage.frames.encryption().is_none())
    {
        Some(element) => Some((source.bytes(element)?, codec_private.clone())),
        None => None,
    };
    match storage.codec_private {
        Storage::WithoutPrefix(prefix) => {
            if let Some(data) = codec_private.as_mut() {
                data.splice(..0, prefix);
            }
        }
        Storage::Zlib { .. } => {
            if let Some(data) = codec_private.take() {
                storage.frames.add_compressed_private(data);
            }
        }
        // The frames cannot be decoded without it.
        Storage::Encrypted(_) => {}
        Storage::Unreadable(encoding) if codec_private.is_some() => {
            codec_private = None;
            storage.frames = Storage::Unreadable(encoding);
        }
        Storage::Unreadable(_) => {}
    }
    // Without the key, the frames could not be converted when they are copied.
    let is_encrypted = storage.frames.encryption().is_some();
    // A complete copy has its texts as they are.
    let is_matroska_webvtt = original_codec_id == webvtt::CODEC_ID && !is_encrypted && !detail.is_complete();
    let description = match (track_type, video, audio) {
        (None, _, _) => return Err(ParseError::invalid(parent.start, "a track has no type")),
        (Some(TRACK_TYPE_VIDEO), Some(video), None) => Some(read_video(source, video, codec_id, detail)?),
        (Some(TRACK_TYPE_AUDIO), None, Some(audio)) => Some(read_audio(source, audio, codec_id, detail)?),
        (Some(TRACK_TYPE_VIDEO | TRACK_TYPE_AUDIO), _, _) | (_, Some(_), _) | (_, _, Some(_)) => {
            return Err(ParseError::invalid(
                parent.start,
                "the settings of a track do not match its type",
            ));
        }
        (Some(TextKind::SUBTITLE_TYPE | TextKind::METADATA_TYPE), None, None) if detail >= Detail::All => {
            match codec_id.map(CodecId::from) {
                Some(CodecId::WebVtt(kind)) => Some(Track::text(kind)),
                Some(CodecId::Srt) => Some(Track::srt()),
                Some(_) if is_matroska_webvtt => Some(Track::text(TextKind::Subtitles)),
                Some(codec_id) if detail.is_complete() => Some(match kind {
                    TrackKind::Text => Track::new(codec_id, TrackSettings::Text),
                    _ => Track::new(codec_id, TrackSettings::Other(TextKind::METADATA_TYPE)),
                }),
                _ => None,
            }
        }
        (Some(kind), None, None) if detail.is_complete() => {
            let codec_id = codec_id.map_or(CodecId::Other(Vec::new()), CodecId::from);
            Some(Track::new(codec_id, TrackSettings::Other(kind)))
        }
        (Some(_), None, None) => None,
    };
    let description = description.map(|mut track| {
        track.name = name;
        track.codec_private = codec_private;
        track.encryption = storage.frames.encryption().cloned();
        // libxmf only copies the delays of audio tracks.
        if !track.is_video() || detail >= Detail::All {
            track.codec_delay_ns = codec_delay_ns;
            track.seek_pre_roll_ns = seek_pre_roll_ns;
        }
        track
    });
    let mut description = match description {
        Some(track) if detail >= Detail::All => Some(read_other_track_settings(source, parent, track, detail)?),
        description => description,
    };
    if let Some(track) = description.as_mut().filter(|_| is_matroska_webvtt) {
        // The additional data becomes a part of the text.
        track.max_block_addition_id = 0;
        track.block_addition_mappings.clear();
    }
    if let (Some(track), Some((data, codec_private))) = (&mut description, kept_encodings) {
        track.codec_private = codec_private;
        track.other_elements.push(OtherElement {
            id: id::CONTENT_ENCODINGS,
            data,
        });
    }
    Ok(InputTrack {
        number,
        kind,
        codec_id: original_codec_id,
        description,
        storage: storage.frames,
        is_matroska_webvtt,
    })
}

/// Reads the settings of a track that libxmf does not copy.
fn read_other_track_settings(
    source: &mut AnySource<'_>,
    parent: Element,
    mut track: Track,
    detail: Detail,
) -> Result<Track> {
    let mut is_default = true;
    let mut position = parent.start;
    while position < parent.end {
        let element = source.child(position, parent.end)?;
        match element.id {
            // Unlike other integers, IDs often use all the 64 bits.
            id::TRACK_UID => {
                let uid = valid(source.integer_bytes(element))?.map(u64::from_be_bytes);
                track.uid = uid.filter(|uid| *uid != 0);
            }
            id::LANGUAGE => track.language = Some(source.text(element)?),
            id::LANGUAGE_BCP47 => track.language_bcp47 = Some(source.text(element)?),
            id::FLAG_ENABLED => track.is_enabled = valid(source.uint(element))? != Some(0),
            id::FLAG_LACING => track.may_have_lacing = valid(source.uint(element))? != Some(0),
            id::CODEC_NAME => track.codec_name = Some(source.text(element)?).filter(|name| !name.is_empty()),
            id::MAX_BLOCK_ADDITION_ID => track.max_block_addition_id = valid(source.uint(element))?.unwrap_or(0),
            id::BLOCK_ADDITION_MAPPING => {
                source.charge_metadata(position, MAPPING_LEN)?;
                track
                    .block_addition_mappings
                    .extend(valid(read_mapping(source, element))?);
            }
            id::FLAG_DEFAULT => is_default = valid(source.uint(element))? != Some(0),
            id::FLAG_FORCED => track.is_forced = valid(source.uint(element))?.unwrap_or(0) != 0,
            id::DEFAULT_DURATION => track.default_duration_ns = valid(source.positive_uint(element))?,
            // They are read before.
            id::TRACK_NUMBER | id::TRACK_TYPE | id::CODEC_ID | id::NAME | id::CODEC_PRIVATE | id::CODEC_DELAY => {}
            id::SEEK_PRE_ROLL | id::VIDEO | id::AUDIO | id::CONTENT_ENCODINGS => {}
            id if detail.is_complete() => match track.purpose.field_mut(id) {
                Some(field) => *field = valid(source.uint(element))?.map(|value| value != 0),
                None => keep_other(source, element, &mut track.other_elements)?,
            },
            _ => {}
        }
        position = element.end;
    }
    track.is_default = is_default;
    Ok(track)
}

/// Keeps an element that this crate does not know.
pub(crate) fn keep_other(source: &mut AnySource<'_>, element: Element, elements: &mut Vec<OtherElement>) -> Result<()> {
    if !matches!(element.id, id::VOID | other_id::CRC_32) {
        source.charge_metadata(element.start, OTHER_LEN)?;
        elements.push(OtherElement {
            id: element.id,
            data: source.bytes(element)?,
        });
    }
    Ok(())
}

fn read_mapping(source: &mut AnySource<'_>, parent: Element) -> Result<BlockAdditionMapping> {
    let mut mapping = BlockAdditionMapping::default();
    let mut position = parent.start;
    while position < parent.end {
        let element = source.child(position, parent.end)?;
        match element.id {
            id::BLOCK_ADD_ID_VALUE => mapping.id = Some(source.uint(element)?),
            id::BLOCK_ADD_ID_NAME => mapping.name = Some(source.text(element)?),
            id::BLOCK_ADD_ID_TYPE if element.len() > 0 => mapping.kind = source.uint(element)?,
            id::BLOCK_ADD_ID_EXTRA_DATA => mapping.extra_data = Some(source.bytes(element)?),
            _ => {}
        }
        position = element.end;
    }
    Ok(mapping)
}

fn read_video(source: &mut AnySource<'_>, parent: Element, codec_id: Option<Vec<u8>>, detail: Detail) -> Result<Track> {
    let mut size = Dimensions::new(0, 0);
    let mut frame_rate = None;
    let mut colour = None;
    let mut projection = None;

    let mut position = parent.start;
    while position < parent.end {
        let element = source.child(position, parent.end)?;
        match element.id {
            // A size that is missing is 0, and is written like this in copies.
            id::PIXEL_WIDTH if detail >= Detail::All => size.width = source.u32(element)?,
            id::PIXEL_HEIGHT if detail >= Detail::All => size.height = source.u32(element)?,
            id::PIXEL_WIDTH => size.width = source.positive_u32(element)?,
            id::PIXEL_HEIGHT => size.height = source.positive_u32(element)?,
            id::FRAME_RATE => {
                frame_rate = Some(source.float(element)?);
                if frame_rate <= Some(0.0) {
                    return Err(ParseError::invalid(position, "the frame rate is not positive"));
                }
            }
            id::COLOUR if colour.is_some() => return Err(ParseError::invalid(position, "duplicate colour")),
            id::COLOUR => colour = Some(read_colour(source, element, detail)?),
            id::PROJECTION => projection = Some(read_projection(source, element, detail)?),
            _ => {}
        }
        position = element.end;
    }

    let mut track = Track::video(codec_id.map_or(CodecId::Vp8, CodecId::from), size);
    if let TrackSettings::Video(settings) = &mut track.settings {
        settings.frame_rate = frame_rate.map(to_f32);
        settings.colour = colour;
        settings.projection = projection;
        if detail >= Detail::All {
            read_other_video_settings(source, parent, settings, detail)?;
        }
    }
    Ok(track)
}

/// Reads the settings of a video track that libxmf does not copy.
fn read_other_video_settings(
    source: &mut AnySource<'_>,
    parent: Element,
    settings: &mut VideoSettings,
    detail: Detail,
) -> Result<()> {
    let mut display_width = None;
    let mut display_height = None;
    let mut position = parent.start;
    while position < parent.end {
        let element = source.child(position, parent.end)?;
        let cropping = &mut settings.cropping;
        match element.id {
            id::PIXEL_CROP_TOP => cropping.top = valid(source.u32(element))?.unwrap_or(0),
            id::PIXEL_CROP_BOTTOM => cropping.bottom = valid(source.u32(element))?.unwrap_or(0),
            id::PIXEL_CROP_LEFT => cropping.left = valid(source.u32(element))?.unwrap_or(0),
            id::PIXEL_CROP_RIGHT => cropping.right = valid(source.u32(element))?.unwrap_or(0),
            id::DISPLAY_WIDTH => display_width = valid(source.positive_u32(element))?,
            id::DISPLAY_HEIGHT => display_height = valid(source.positive_u32(element))?,
            id::DISPLAY_UNIT => {
                let unit = valid(source.uint(element))?.and_then(DisplayUnit::from_code);
                settings.display_unit = unit.unwrap_or_default();
            }
            id::ASPECT_RATIO_TYPE => {
                let kind = valid(source.uint(element))?.and_then(AspectRatioType::from_code);
                settings.aspect_ratio_type = kind.unwrap_or_default();
            }
            id::FLAG_INTERLACED => {
                let interlacing = valid(source.uint(element))?.and_then(Interlacing::from_code);
                settings.interlacing = interlacing.unwrap_or_default();
            }
            id::ALPHA_MODE => settings.has_alpha = valid(source.uint(element))? == Some(1),
            id::STEREO_MODE => {
                let code = valid(source.uint(element))?.unwrap_or(0);
                settings.stereo_mode = match StereoMode::from_code(code) {
                    Some(mode) => mode,
                    None if detail.is_complete() => StereoMode::Other(code),
                    None => StereoMode::Mono,
                };
            }
            // They are read before.
            id::PIXEL_WIDTH | id::PIXEL_HEIGHT | id::FRAME_RATE | id::COLOUR | id::PROJECTION => {}
            matroska_id::FIELD_ORDER if detail.is_complete() => {
                settings.field_order = valid(source.uint(element))?;
            }
            _ if detail.is_complete() => keep_other(source, element, &mut settings.other_elements)?,
            _ => {}
        }
        position = element.end;
    }

    // Without one of the two, the other one is the size of the picture.
    let Cropping {
        top,
        bottom,
        left,
        right,
    } = settings.cropping;
    let width = settings.size.width.saturating_sub(left).saturating_sub(right);
    let height = settings.size.height.saturating_sub(top).saturating_sub(bottom);
    settings.display_size = match (display_width, display_height) {
        (None, None) => None,
        (display_width, display_height) => Some(Dimensions {
            width: display_width.unwrap_or(width),
            height: display_height.unwrap_or(height),
        }),
    };
    Ok(())
}

fn read_colour(source: &mut AnySource<'_>, parent: Element, detail: Detail) -> Result<Colour> {
    let mut colour = Colour::default();
    let mut position = parent.start;
    while position < parent.end {
        let element = source.child(position, parent.end)?;
        let field = match element.id {
            id::MATRIX_COEFFICIENTS => &mut colour.matrix_coefficients,
            id::BITS_PER_CHANNEL => &mut colour.bits_per_channel,
            id::CHROMA_SUBSAMPLING_HORZ => &mut colour.chroma_subsampling_horz,
            id::CHROMA_SUBSAMPLING_VERT => &mut colour.chroma_subsampling_vert,
            id::CB_SUBSAMPLING_HORZ => &mut colour.cb_subsampling_horz,
            id::CB_SUBSAMPLING_VERT => &mut colour.cb_subsampling_vert,
            id::CHROMA_SITING_HORZ => &mut colour.chroma_siting_horz,
            id::CHROMA_SITING_VERT => &mut colour.chroma_siting_vert,
            id::RANGE => &mut colour.range,
            id::TRANSFER_CHARACTERISTICS => &mut colour.transfer_characteristics,
            id::PRIMARIES => &mut colour.primaries,
            id::MAX_CLL => &mut colour.max_cll,
            id::MAX_FALL => &mut colour.max_fall,
            id::MASTERING_METADATA if colour.mastering_metadata.is_none() => {
                colour.mastering_metadata = Some(read_mastering_metadata(source, element, detail)?);
                position = element.end;
                continue;
            }
            _ if detail.is_complete() => {
                position = element.end;
                continue;
            }
            _ => return Err(ParseError::invalid(position, "unexpected element in a colour")),
        };
        *field = Some(source.uint(element)?);
        position = element.end;
    }
    Ok(colour)
}

/// Reads what is known of a screen. The values that cannot be right are left out, since the pictures do not need them.
fn read_mastering_metadata(source: &mut AnySource<'_>, parent: Element, detail: Detail) -> Result<MasteringMetadata> {
    #[derive(Clone, Copy)]
    enum Axis {
        X,
        Y,
    }

    let mut metadata = MasteringMetadata::default();
    let mut is_luminance_known = true;
    let mut position = parent.start;
    while position < parent.end {
        let element = source.child(position, parent.end)?;
        let chromaticity = match element.id {
            id::LUMINANCE_MAX => {
                metadata.luminance_max = source.known_float(element, 0.0..=f64::from(MAX_LUMINANCE))?;
                is_luminance_known &= metadata.luminance_max.is_some();
                None
            }
            id::LUMINANCE_MIN => {
                metadata.luminance_min = source.known_float(element, 0.0..=f64::from(MAX_BLACK_LUMINANCE))?;
                is_luminance_known &= metadata.luminance_min.is_some();
                None
            }
            id::PRIMARY_R_CHROMATICITY_X => Some((&mut metadata.red, Axis::X)),
            id::PRIMARY_R_CHROMATICITY_Y => Some((&mut metadata.red, Axis::Y)),
            id::PRIMARY_G_CHROMATICITY_X => Some((&mut metadata.green, Axis::X)),
            id::PRIMARY_G_CHROMATICITY_Y => Some((&mut metadata.green, Axis::Y)),
            id::PRIMARY_B_CHROMATICITY_X => Some((&mut metadata.blue, Axis::X)),
            id::PRIMARY_B_CHROMATICITY_Y => Some((&mut metadata.blue, Axis::Y)),
            id::WHITE_POINT_CHROMATICITY_X => Some((&mut metadata.white_point, Axis::X)),
            id::WHITE_POINT_CHROMATICITY_Y => Some((&mut metadata.white_point, Axis::Y)),
            _ if detail.is_complete() => None,
            _ => {
                return Err(ParseError::invalid(
                    position,
                    "unexpected element in mastering metadata",
                ));
            }
        };
        if let Some((chromaticity, axis)) = chromaticity {
            let value = source.known_float(element, 0.0..=1.0)?.unwrap_or(f32::NAN);
            let chromaticity = chromaticity.get_or_insert_with(Chromaticity::default);
            match axis {
                Axis::X => chromaticity.x = value,
                Axis::Y => chromaticity.y = value,
            }
        }
        position = element.end;
    }
    // One of the two means nothing without the other.
    if !is_luminance_known {
        (metadata.luminance_min, metadata.luminance_max) = (None, None);
    }
    let MasteringMetadata {
        red,
        green,
        blue,
        white_point,
        ..
    } = &mut metadata;
    for chromaticity in [red, green, blue, white_point] {
        *chromaticity = chromaticity.filter(Chromaticity::is_valid);
    }
    Ok(metadata)
}

fn read_projection(source: &mut AnySource<'_>, parent: Element, detail: Detail) -> Result<Projection> {
    let any_float = f64::from(f32::MIN)..=f64::from(f32::MAX);
    let mut projection = Projection::default();
    let mut position = parent.start;
    while position < parent.end {
        let element = source.child(position, parent.end)?;
        match element.id {
            id::PROJECTION_TYPE => projection.kind = source.uint(element)?,
            id::PROJECTION_PRIVATE if element.len() > 0 => projection.private_data = source.bytes(element)?,
            id::PROJECTION_POSE_YAW => projection.pose_yaw = source.float_in(element, any_float.clone())?,
            id::PROJECTION_POSE_PITCH => projection.pose_pitch = source.float_in(element, any_float.clone())?,
            id::PROJECTION_POSE_ROLL => projection.pose_roll = source.float_in(element, any_float.clone())?,
            _ if detail.is_complete() => {}
            _ => return Err(ParseError::invalid(position, "unexpected element in a projection")),
        }
        position = element.end;
    }
    Ok(projection)
}

fn read_audio(source: &mut AnySource<'_>, parent: Element, codec_id: Option<Vec<u8>>, detail: Detail) -> Result<Track> {
    /// A smaller frequency would become 0 in a copy, which no reader accepts.
    const FREQUENCIES: std::ops::RangeInclusive<f64> = 1.0..=i32::MAX as f64;

    let mut sampling_frequency = 8000.0;
    let mut output_sampling_frequency = None;
    let mut channels = 1;
    let mut bit_depth = None;
    let mut other_elements = Vec::new();

    let mut position = parent.start;
    while position < parent.end {
        let element = source.child(position, parent.end)?;
        match element.id {
            id::SAMPLING_FREQUENCY => {
                sampling_frequency = source.float(element)?;
                if !FREQUENCIES.contains(&sampling_frequency) {
                    return Err(ParseError::invalid(position, "the sampling frequency is out of range"));
                }
            }
            id::OUTPUT_SAMPLING_FREQUENCY if detail >= Detail::All => {
                let frequency = valid(source.float(element))?;
                output_sampling_frequency = frequency.filter(|frequency| FREQUENCIES.contains(frequency));
            }
            id::CHANNELS => channels = source.positive_u32(element)?,
            id::BIT_DEPTH => bit_depth = Some(source.positive_u32(element)?),
            _ if detail.is_complete() => keep_other(source, element, &mut other_elements)?,
            _ => {}
        }
        position = element.end;
    }

    if detail == Detail::Libxmf {
        // libxmf copies the sampling frequency as an integer.
        sampling_frequency = sampling_frequency.trunc();
    }
    let mut track = Track::audio(
        codec_id.map_or(CodecId::Vorbis, CodecId::from),
        to_f32(sampling_frequency),
        channels,
    );
    if let TrackSettings::Audio(settings) = &mut track.settings {
        settings.bit_depth = bit_depth;
        settings.output_sampling_frequency = output_sampling_frequency.map(to_f32);
        settings.other_elements = other_elements;
    }
    Ok(track)
}

impl ClusterScanner {
    /// Moves to the next cluster that has blocks, or returns `None` at the end of the segment.
    ///
    /// When the cluster has an unknown size, [`resume_after`](Self::resume_after) must be called once its blocks are
    /// read.
    ///
    /// # Errors
    ///
    /// [`ParseError::Truncated`] means that the file was cut short. The clusters returned until then are valid.
    pub(crate) fn next_cluster(&mut self, source: &mut AnySource<'_>) -> Result<Option<Cluster>> {
        loop {
            let start = self.position;
            if start >= self.segment_stop.unwrap_or(source.len) {
                return Ok(None);
            }
            let (id, size_offset) = source.read_id(start, self.segment_stop)?;
            let size = source.read_size(size_offset, self.segment_stop)?;
            if size.value == 0 {
                self.position = size.payload;
                continue;
            }
            let stop = (!size.is_unknown).then_some(size.payload + size.value);
            if stop > self.segment_stop && self.segment_stop.is_some() {
                return Err(ParseError::invalid(start, "an element overlaps the end of the segment"));
            }
            match (id, stop) {
                (id::CLUSTER, _) => {}
                (_, Some(stop)) => {
                    self.position = stop;
                    continue;
                }
                (_, None) => return Err(ParseError::invalid(start, "an element has an unknown size")),
            }

            // Like libwebm, drops a cluster of known size that is not complete.
            if stop.is_some_and(|stop| stop > source.len) {
                return Ok(None);
            }
            self.position = stop.unwrap_or(size.payload);
            if let Some(cluster) = Cluster::open(source, size.payload, stop)? {
                return Ok(Some(cluster));
            }
        }
    }

    /// Continues after the blocks of `cluster`, which must have been read until the end.
    pub(crate) fn resume_after(&mut self, cluster: &Cluster) {
        if cluster.stop.is_none() {
            self.position = cluster.position;
        }
    }
}

impl Cluster {
    /// Reads until the first block. Returns `None` when there are no blocks.
    fn open(source: &mut AnySource<'_>, payload: u64, stop: Option<u64>) -> Result<Option<Self>> {
        let mut timecode = None;
        let mut has_previous_size = false;
        let mut position = payload;
        while stop.map_or(true, |stop| position < stop) {
            let (id, size_offset) = source.read_id(position, stop)?;
            if matches!(id, id::CLUSTER | id::CUES) {
                break;
            }
            let element = Self::child(source, id, size_offset, stop)?;
            if stop.is_some_and(|stop| element.end > stop) {
                return Err(ParseError::invalid(
                    position,
                    "an element overlaps the end of its cluster",
                ));
            }
            let is_block = matches!(id, id::SIMPLE_BLOCK | id::BLOCK_GROUP) && element.len() > 0;
            if element.end > source.len && !is_block {
                return Err(ParseError::Truncated { offset: position });
            }
            match id {
                id::TIMECODE if element.len() > 0 => timecode = Some(source.uint(element)?),
                id::PREV_SIZE => has_previous_size = true,
                _ if is_block => {
                    let timecode = timecode.ok_or_else(|| ParseError::invalid(payload, "a cluster has no timecode"))?;
                    return Ok(Some(Self {
                        timecode,
                        has_previous_size,
                        position,
                        stop,
                    }));
                }
                _ => {}
            }
            position = element.end;
        }
        Ok(None)
    }

    pub(crate) fn has_unknown_size(&self) -> bool {
        self.stop.is_none()
    }

    /// Reads the next block, or returns `None` at the end of the cluster.
    ///
    /// A block that is cut by the end of the file is ignored. After an error, the cluster cannot be read further.
    pub(crate) fn next_block(&mut self, source: &mut AnySource<'_>) -> Result<Option<Block>> {
        while self.position < self.stop.unwrap_or(source.len) {
            let start = self.position;
            let (id, size_offset) = source.read_id(start, self.stop)?;
            if matches!(id, id::CLUSTER | id::CUES) {
                return Ok(None);
            }
            let element = Self::child(source, id, size_offset, self.stop)?;
            let is_block = matches!(id, id::SIMPLE_BLOCK | id::BLOCK_GROUP) && element.len() > 0;
            if let Some(stop) = self.stop.filter(|stop| element.end > *stop) {
                if is_block {
                    return Err(ParseError::invalid(start, "a block overlaps the end of its cluster"));
                }
                self.position = stop;
                return Ok(None);
            }
            if element.end > source.len {
                self.position = source.len;
                return Ok(None);
            }
            if is_block {
                let block = if id == id::SIMPLE_BLOCK {
                    read_block(source, element, self.timecode)?
                } else {
                    read_block_group(source, element, self.timecode)?
                };
                self.position = element.end;
                return Ok(Some(block));
            }
            self.position = element.end;
        }
        Ok(None)
    }

    /// Reads the size of a child, which may end after the cluster or after the file.
    fn child(source: &mut AnySource<'_>, id: u32, size_offset: u64, stop: Option<u64>) -> Result<Element> {
        let size = source.read_size(size_offset, stop)?;
        if size.is_unknown {
            return Err(ParseError::invalid(size_offset, "an element has an unknown size"));
        }
        Ok(Element {
            id,
            start: size.payload,
            end: size.payload + size.value,
        })
    }
}

pub(crate) fn read_block_group(source: &mut AnySource<'_>, parent: Element, cluster_timecode: u64) -> Result<Block> {
    let mut block: Option<Block> = None;
    let mut has_reference = false;
    let mut duration = None;
    let mut discard_padding_ns = None;
    let mut additions = Vec::new();

    let mut position = parent.start;
    while position < parent.end {
        let element = source.child(position, parent.end)?;
        match element.id {
            id::BLOCK if block.is_none() => block = Some(read_block(source, element, cluster_timecode)?),
            id::BLOCK_DURATION => duration = Some(source.uint(element)?),
            id::REFERENCE_BLOCK => {
                source.int(element)?;
                has_reference = true;
            }
            id::DISCARD_PADDING if element.len() > 0 => discard_padding_ns = Some(source.int(element)?),
            id::BLOCK_ADDITIONS if additions.is_empty() => {
                additions = valid(read_addition_ranges(source, element))?.unwrap_or_default();
            }
            _ => {}
        }
        position = element.end;
    }

    let block = block.ok_or_else(|| ParseError::invalid(parent.start, "a block group has no block"))?;
    Ok(Block {
        is_keyframe: !has_reference,
        duration,
        discard_padding_ns,
        additions,
        ..block
    })
}

fn read_addition_ranges(source: &mut AnySource<'_>, parent: Element) -> Result<Vec<AdditionRange>> {
    let mut additions = Vec::new();
    let mut position = parent.start;
    while position < parent.end && additions.len() < MAX_ADDITIONS {
        let element = source.child(position, parent.end)?;
        if element.id == id::BLOCK_MORE {
            additions.extend(valid(read_addition_range(source, element))?.flatten());
        }
        position = element.end;
    }
    Ok(additions)
}

fn read_addition_range(source: &mut AnySource<'_>, parent: Element) -> Result<Option<AdditionRange>> {
    let mut id = 1;
    let mut range = None;
    let mut position = parent.start;
    while position < parent.end {
        let element = source.child(position, parent.end)?;
        match element.id {
            id::BLOCK_ADD_ID => id = source.positive_uint(element)?,
            id::BLOCK_ADDITIONAL if element.len() <= MAX_FRAME_LEN => {
                let len = usize::try_from(element.len()).ok();
                range = len.map(|len| FrameRange {
                    offset: element.start,
                    len,
                });
            }
            _ => {}
        }
        position = element.end;
    }
    Ok(range.map(|range| AdditionRange { id, range }))
}

pub(crate) fn read_block(source: &mut AnySource<'_>, element: Element, cluster_timecode: u64) -> Result<Block> {
    const LACING_MASK: u8 = 0x06;
    const KEYFRAME_FLAG: u8 = 0x80;
    const INVISIBLE_FLAG: u8 = 0x08;

    let track = source.read_size(element.start, Some(element.end))?;
    if track.value == 0 {
        return Err(ParseError::invalid(element.start, "a block has no track number"));
    }

    let mut header = [0; 3];
    let start = track.payload + header.len() as u64;
    if start >= element.end {
        return Err(ParseError::invalid(element.start, "a block is empty"));
    }
    source.read_at(track.payload, &mut header)?;
    let [timecode_high, timecode_low, flags] = header;
    let relative_timecode = i16::from_be_bytes([timecode_high, timecode_low]);
    let timecode = i64::try_from(cluster_timecode)
        .ok()
        .and_then(|timecode| timecode.checked_add(relative_timecode.into()))
        .ok_or_else(|| ParseError::invalid(element.start, "a timecode is too large"))?;

    let payload = FramesPayload {
        start,
        end: element.end,
    };
    let frames = match (flags & LACING_MASK) >> 1 {
        0 => payload.split(&[])?,
        1 => payload.read_xiph_lacing(source)?,
        2 => payload.read_fixed_lacing(source)?,
        _ => payload.read_ebml_lacing(source)?,
    };
    Ok(Block {
        track: track.value,
        timecode,
        is_keyframe: flags & KEYFRAME_FLAG != 0,
        is_invisible: flags & INVISIBLE_FLAG != 0,
        duration: None,
        discard_padding_ns: None,
        additions: Vec::new(),
        frames,
    })
}

/// Frames of a block. With lacing, they are preceded by their count and by the sizes of all of them but the last.
#[derive(Debug, Clone, Copy)]
struct FramesPayload {
    start: u64,
    end: u64,
}

impl FramesPayload {
    fn invalid(&self) -> ParseError {
        ParseError::invalid(self.start, "the frame sizes of a block are invalid")
    }

    /// Splits the payload in frames of the given sizes, then a last one with everything that is left.
    fn split(self, sizes: &[u64]) -> Result<Vec<FrameRange>> {
        let mut frames = Vec::with_capacity(sizes.len() + 1);
        let mut offset = self.start;
        for size in sizes.iter().copied().map(Some).chain([None]) {
            let left = self.end.checked_sub(offset).ok_or_else(|| self.invalid())?;
            let size = size.unwrap_or(left);
            if size == 0 || size > left || size > MAX_FRAME_LEN {
                return Err(self.invalid());
            }
            let len = usize::try_from(size).map_err(|_| self.invalid())?;
            frames.push(FrameRange { offset, len });
            offset += size;
        }
        Ok(frames)
    }

    /// Reads the byte at the start of the payload, and removes it from the payload.
    fn take_byte(&mut self, source: &mut AnySource<'_>) -> Result<u8> {
        if self.start >= self.end {
            return Err(self.invalid());
        }
        let mut byte = [0];
        source.read_at(self.start, &mut byte)?;
        self.start += 1;
        Ok(byte[0])
    }

    /// Reads a variable-length integer. Returns its value and the number of bits it can hold.
    fn take_vint(&mut self, source: &mut AnySource<'_>) -> Result<(u64, u64)> {
        if self.start >= self.end {
            return Err(self.invalid());
        }
        let size = source.read_size(self.start, Some(self.end))?;
        let bits = 7 * (size.payload - self.start);
        self.start = size.payload;
        Ok((size.value, bits))
    }

    fn read_xiph_lacing(mut self, source: &mut AnySource<'_>) -> Result<Vec<FrameRange>> {
        let sized_count = self.take_byte(source)?;
        let mut sizes = Vec::with_capacity(sized_count.into());
        for _ in 0..sized_count {
            let mut size = 0;
            loop {
                let byte = self.take_byte(source)?;
                size += u64::from(byte);
                if byte < u8::MAX {
                    break;
                }
            }
            sizes.push(size);
        }
        self.split(&sizes)
    }

    fn read_fixed_lacing(mut self, source: &mut AnySource<'_>) -> Result<Vec<FrameRange>> {
        let sized_count = self.take_byte(source)?;
        let count = u64::from(sized_count) + 1;
        let total = self.end - self.start;
        if total % count != 0 {
            return Err(self.invalid());
        }
        self.split(&vec![total / count; sized_count.into()])
    }

    fn read_ebml_lacing(mut self, source: &mut AnySource<'_>) -> Result<Vec<FrameRange>> {
        let sized_count = self.take_byte(source)?;
        if sized_count == 0 {
            // libwebm expects the size of the frame even when it is alone.
            let (size, _) = self.take_vint(source)?;
            return if size == self.end - self.start {
                self.split(&[])
            } else {
                Err(self.invalid())
            };
        }

        let (mut size, _) = self.take_vint(source)?;
        let mut sizes = vec![size];
        for _ in 1..sized_count {
            // The next sizes are differences, stored with a bias so that they are never negative.
            let (difference, bits) = self.take_vint(source)?;
            let zero = (1 << (bits - 1)) - 1;
            size = (size + difference)
                .checked_sub(zero)
                .filter(|size| *size <= MAX_FRAME_LEN)
                .ok_or_else(|| self.invalid())?;
            sizes.push(size);
        }
        self.split(&sizes)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::cast_possible_truncation)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    /// File that can grow, whose reads are short, interrupted or fail.
    struct Unreliable<'a> {
        content: &'a RefCell<Vec<u8>>,
        position: usize,
        count: usize,
    }

    impl Read for Unreliable<'_> {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            self.count += 1;
            if self.count % 5 == 0 {
                return Err(io::ErrorKind::Interrupted.into());
            }
            if self.count % 7 == 0 {
                // Some of it was read.
                self.position += 3;
                return Err(io::ErrorKind::TimedOut.into());
            }
            let content = self.content.borrow();
            let bytes = content.get(self.position..).unwrap_or_default();
            let len = bytes.len().min(buffer.len()).min(1 + self.count * 7919 % 50_000);
            buffer[..len].copy_from_slice(&bytes[..len]);
            self.position += len;
            Ok(len)
        }
    }

    impl Seek for Unreliable<'_> {
        fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
            self.position = match to {
                SeekFrom::Start(position) => position as usize,
                SeekFrom::End(0) => self.content.borrow().len(),
                _ => panic!("{to:?} is not used"),
            };
            Ok(self.position as u64)
        }
    }

    #[test]
    fn the_buffer_gives_the_bytes_of_the_file() {
        let bytes = |len: usize| -> Vec<u8> { (0..len).map(|index| (index * 31 + index / 251) as u8).collect() };
        let content = RefCell::new(bytes(300_000));
        let input = Unreliable {
            content: &content,
            position: 0,
            count: 0,
        };
        let mut source = Source::new(input).unwrap();
        let source = source.as_dyn();
        let mut random = 1u32;
        let mut next = |max: usize| {
            random = random.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (random >> 8) as usize % max
        };
        let mut failures = 0;
        let mut offset = 0;
        for turn in 0..20_000 {
            if turn == 10_000 {
                *content.borrow_mut() = bytes(400_000);
                let mut byte = [0];
                let end = source.read_at(300_000, &mut byte);
                assert!(matches!(end, Err(ParseError::Truncated { offset: 300_000 })), "{end:?}");
                source.refresh().unwrap();
            }
            let file_len = source.len() as usize;
            if next(4) == 0 {
                offset = next(file_len);
            }
            let max = [9, 9, 9, 2_000, 200_000][next(5)];
            let len = next(max).min(file_len - offset);
            let mut out = vec![0; len];
            // A failed read is tried again.
            while let Err(error) = source.read_at(offset as u64, &mut out) {
                assert!(
                    matches!(&error, ParseError::Io(error) if error.kind() == io::ErrorKind::TimedOut),
                    "{error:?}"
                );
                failures += 1;
            }
            assert!(out == content.borrow()[offset..offset + len], "{len} bytes at {offset}");
            offset = (offset + len) % file_len;
        }
        assert!(failures > 100, "{failures} failures");
    }

    #[test]
    fn integers_are_the_same_with_and_without_the_buffer() {
        let mut bytes = vec![
            0x81, 0x40, 0x02, 0x21, 0x02, 0x03, 0x01, 1, 2, 3, 4, 5, 6, 7, 0x00, 0xFF, 0x40,
        ];
        // The last ones are too near the end for the fast way.
        let len = bytes.len();
        bytes.extend_from_within(..);
        let read = |offset: usize, stop: Option<u64>| {
            let mut source = Source::new(io::Cursor::new(&bytes)).unwrap();
            let source = source.as_dyn();
            let direct = source.read_vint(offset as u64, stop).map_err(|error| error.to_string());
            let mut byte = [0];
            source.read_at(0, &mut byte).unwrap();
            let buffered = source.read_vint(offset as u64, stop).map_err(|error| error.to_string());
            assert_eq!(direct, buffered, "at {offset}");
            buffered
        };
        assert_eq!(read(0, None), Ok((0x81, 1)));
        assert_eq!(read(1, None), Ok((0x4002, 2)));
        assert_eq!(read(3, None), Ok((0x21_0203, 3)));
        assert_eq!(read(6, None), Ok((0x0101_0203_0405_0607, 8)));
        assert_eq!(read(6, Some(14)), Ok((0x0101_0203_0405_0607, 8)));
        assert!(read(6, Some(13)).is_err());
        assert!(read(14, None).is_err());
        for offset in 0..12 {
            assert_eq!(read(offset, None).ok(), read(len + offset, None).ok(), "at {offset}");
        }
        assert!(read(2 * len - 1, None).is_err());
    }
}
