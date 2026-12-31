//! Lets a player join a live stream after its start.

use std::io::Cursor;
use std::{fmt, mem};

use crate::ebml::{id, put_id, put_uint, UNKNOWN_SIZE};
use crate::parse::{read_header, Detail, InputHeader, ParseError, Source};

/// Elements of the segment and of its clusters that this crate does not read otherwise.
mod other_id {
    pub(super) const CRC_32: u32 = 0xBF;
    pub(super) const SILENT_TRACKS: u32 = 0x5854;
    pub(super) const POSITION: u32 = 0xA7;
    pub(super) const ENCRYPTED_BLOCK: u32 = 0xAF;
}

/// What a new player of a live stream needs first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiveStart<'stream> {
    /// The header, and everything since the last keyframe. It can end in the middle of an element.
    pub data: &'stream [u8],
    /// Time of the keyframe.
    pub time_ns: u64,
}

/// Receives a live stream while it is made, and gives a valid start to the players that come later.
///
/// It keeps the header, and what comes since the last keyframe of the first video track, or of the first audio track if there is
/// no video. The memory is thus the size of this, or up to twice as much while it grows.
///
/// The frames are not read. They can be encrypted.
///
/// # Examples
///
/// ```
/// use xmf_webm::{CodecId, Dimensions, Frame, LiveStream, Muxer, SegmentHeader, Track};
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let mut header = SegmentHeader::new("xmf");
/// let video = header.add_track(Track::video(CodecId::Vp8, Dimensions::new(1920, 1080)))?;
/// let mut muxer = Muxer::new_live(Vec::new(), header)?;
/// let mut stream = LiveStream::new();
/// for index in 0..10 {
///     muxer.write_frame(Frame {
///         track: video,
///         timestamp_ns: index * 1_000_000_000,
///         is_keyframe: index % 4 == 0,
///         discard_padding_ns: None,
///         data: b"encoded frame",
///     })?;
///     let bytes = std::mem::take(muxer.get_mut());
///     stream.write(&bytes)?;
///     // Then, send the same bytes to the players that are there.
/// }
///
/// // Send this to a new player, and then what comes next, like to the other ones.
/// let start = stream.start()?.ok_or("no keyframe yet")?;
/// assert_eq!(start.time_ns, 8_000_000_000);
/// # Ok(())
/// # }
/// ```
pub struct LiveStream {
    max_size: usize,
    /// Everything before the first cluster that is right for any start.
    header: Vec<u8>,
    layout: Option<Layout>,
    /// A complete start if there is one, or else only what is not read yet.
    bytes: Vec<u8>,
    /// Position in `bytes` of the next element.
    position: usize,
    /// Position in the stream of the next element.
    offset: u64,
    /// How much is left of an element that is too large to be kept.
    skipped: u64,
    cluster_timecode: Option<u64>,
    /// Time of the start, if there is one.
    start_ns: Option<u64>,
    /// Position and reason.
    error: Option<(u64, &'static str)>,
}

/// What the header tells about the clusters.
#[derive(Debug, Clone, Copy)]
struct Layout {
    main_track: u64,
    timecode_scale_ns: u64,
}

/// Keyframe that becomes the start.
#[derive(Debug, Clone, Copy)]
struct Restart {
    position: usize,
    cluster_timecode: u64,
    time_ns: u64,
}

/// Start of an element, up to its payload.
#[derive(Debug, Clone, Copy)]
struct ElementStart {
    id: u32,
    len: usize,
    /// Absent when it is unknown.
    payload_len: Option<u64>,
}

type Result<T, E = &'static str> = std::result::Result<T, E>;

impl LiveStream {
    /// Limit of [`new`](Self::new): 64 MiB.
    pub const DEFAULT_MAX_SIZE: usize = 64 * 1024 * 1024;

    /// Waits for a stream. It must be given from its first byte.
    #[must_use]
    pub fn new() -> Self {
        Self::with_max_size(Self::DEFAULT_MAX_SIZE)
    }

    /// Same as [`new`](Self::new), with the largest size of a start, in bytes.
    ///
    /// Above it, there is no start until the next keyframe.
    #[must_use]
    pub fn with_max_size(max_size: usize) -> Self {
        Self {
            max_size,
            header: Vec::new(),
            layout: None,
            bytes: Vec::new(),
            position: 0,
            offset: 0,
            skipped: 0,
            cluster_timecode: None,
            start_ns: None,
            error: None,
        }
    }

    /// Adds the next bytes of the stream. They can end anywhere.
    ///
    /// # Errors
    ///
    /// Fails when the bytes are not those of a WebM stream, for instance because some are missing, when another recording
    /// starts, or when the header is larger than the limit. This cannot be repaired: all the next calls fail too, and a new stream
    /// needs a new `LiveStream`.
    pub fn write(&mut self, data: &[u8]) -> Result<(), ParseError> {
        self.check()?;
        let skipped = usize::try_from(self.skipped).unwrap_or(usize::MAX).min(data.len());
        self.skipped -= skipped as u64;
        self.bytes.extend_from_slice(&data[skipped..]);

        if let Err(reason) = self.read_elements() {
            self.error = Some((self.offset, reason));
            self.start_ns = None;
            self.bytes = Vec::new();
        }
        self.check()
    }

    /// Returns what a new player needs first, or `None` if there is no keyframe yet.
    ///
    /// The player must then get exactly the bytes that are written after this call.
    ///
    /// # Errors
    ///
    /// Fails after an error of [`write`](Self::write).
    pub fn start(&self) -> Result<Option<LiveStart<'_>>, ParseError> {
        self.check()?;
        Ok(self.start_ns.map(|time_ns| LiveStart {
            data: &self.bytes,
            time_ns,
        }))
    }

    fn check(&self) -> Result<(), ParseError> {
        match self.error {
            Some((offset, reason)) => Err(ParseError::invalid(offset, reason)),
            None => Ok(()),
        }
    }

    /// Reads the elements that are complete, then removes what is no longer needed.
    fn read_elements(&mut self) -> Result<()> {
        let mut restart = None;
        while let Some(element) = ElementStart::read(&self.bytes[self.position..])? {
            self.check_id(element.id)?;
            let payload_len = match (element.id, element.payload_len) {
                // Their children are read one by one.
                (id::SEGMENT | id::CLUSTER, _) => 0,
                (_, Some(len)) => len,
                (_, None) => return Err("an element has an unknown size"),
            };
            let len = payload_len.saturating_add(element.len as u64);
            let available = self.bytes.len() - self.position;
            let Some(len) = usize::try_from(len).ok().filter(|len| *len <= self.max_size) else {
                if self.layout.is_none() {
                    return Err("the header is too large");
                }
                restart = None;
                self.start_ns = None;
                let present = usize::try_from(len).unwrap_or(usize::MAX).min(available);
                self.skipped = len - present as u64;
                self.advance(present);
                self.offset += self.skipped;
                continue;
            };
            if len > available {
                break;
            }

            if self.layout.is_none() {
                self.read_header_element(element, len)?;
            }
            if self.layout.is_some() {
                restart = self.read_cluster_element(element, len)?.or(restart);
            }
            self.advance(len);
        }

        if let Some(restart) = restart {
            self.restart(restart);
        }
        let is_too_large = self.bytes.len() > self.max_size;
        if self.start_ns.is_none() || is_too_large {
            self.start_ns = None;
            self.bytes.drain(..mem::take(&mut self.position));
        }
        Ok(())
    }

    /// Refuses what cannot be there: some bytes are then missing, or damaged.
    fn check_id(&self, id: u32) -> Result<()> {
        match id {
            id::EBML if self.header.is_empty() => Ok(()),
            _ if self.header.is_empty() => Err("the EBML header is missing"),
            id::EBML => Err("another recording starts"),
            // The parser of the header ignores what it does not know.
            _ if self.layout.is_none() => Ok(()),
            id::CLUSTER
            | id::TIMECODE
            | id::SIMPLE_BLOCK
            | id::BLOCK_GROUP
            | id::PREV_SIZE
            | other_id::POSITION
            | other_id::SILENT_TRACKS
            | other_id::ENCRYPTED_BLOCK
            | id::CUES
            | id::TAGS
            | id::CHAPTERS
            | id::ATTACHMENTS
            | id::SEEK_HEAD
            | id::INFO
            | id::TRACKS
            | id::VOID
            | other_id::CRC_32 => Ok(()),
            _ => Err("an element is unknown, or some bytes are missing"),
        }
    }

    fn advance(&mut self, len: usize) {
        self.position += len;
        self.offset += len as u64;
    }

    /// Reads an element that comes before the first cluster, or the start of this one.
    fn read_header_element(&mut self, element: ElementStart, len: usize) -> Result<()> {
        let bytes = &self.bytes[self.position..self.position + len];
        match element.id {
            // The positions and the checksum are not right any more.
            id::SEEK_HEAD | id::CUES | id::VOID | other_id::CRC_32 => {}
            id::SEGMENT => {
                put_id(&mut self.header, id::SEGMENT);
                self.header.extend_from_slice(&UNKNOWN_SIZE);
            }
            id::CLUSTER => self.layout = Some(Layout::read(&self.header)?),
            _ => self.header.extend_from_slice(bytes),
        }
        if self.header.len() > self.max_size {
            return Err("the header is too large");
        }
        Ok(())
    }

    /// Reads an element that comes after the start of the first cluster. Returns the keyframe that it contains.
    fn read_cluster_element(&mut self, element: ElementStart, len: usize) -> Result<Option<Restart>> {
        let Some(layout) = self.layout else { return Ok(None) };
        let payload = &self.bytes[self.position + element.len..self.position + len];
        let relative_timecode = match element.id {
            id::CLUSTER => {
                self.cluster_timecode = None;
                return Ok(None);
            }
            id::TIMECODE => {
                self.cluster_timecode = Some(read_uint(payload)?);
                return Ok(None);
            }
            id::SIMPLE_BLOCK => {
                let block = BlockStart::read(payload)?;
                Some(block).filter(|block| block.track == layout.main_track && block.has_keyframe_flag)
            }
            id::BLOCK_GROUP => read_group(payload)?.filter(|block| block.track == layout.main_track),
            _ => None,
        }
        .map(|block| block.relative_timecode);
        let Some(relative_timecode) = relative_timecode else {
            return Ok(None);
        };

        let cluster_timecode = self.cluster_timecode.ok_or("a cluster has no timecode")?;
        let timecode = cluster_timecode.saturating_add_signed(relative_timecode.into());
        Ok(Some(Restart {
            position: self.position,
            cluster_timecode,
            time_ns: timecode.saturating_mul(layout.timecode_scale_ns),
        }))
    }

    /// Makes a start from the header and what follows the keyframe.
    fn restart(&mut self, restart: Restart) {
        let mut cluster = Vec::new();
        put_id(&mut cluster, id::CLUSTER);
        cluster.extend_from_slice(&UNKNOWN_SIZE);
        // The times of the blocks are relative to it.
        put_uint(&mut cluster, id::TIMECODE, restart.cluster_timecode);

        let kept = &self.bytes[restart.position..];
        let position = self.header.len() + cluster.len() + self.position - restart.position;
        self.bytes = [&self.header, &cluster, kept].concat();
        self.position = position;
        self.start_ns = Some(restart.time_ns);
    }
}

impl Default for LiveStream {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for LiveStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LiveStream")
            .field("max_size", &self.max_size)
            .field("size", &self.bytes.len())
            .field("start_ns", &self.start_ns)
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

impl Layout {
    fn read(header: &[u8]) -> Result<Self> {
        let InputHeader { info, tracks, .. } = Source::new(Cursor::new(header))
            .and_then(|mut source| read_header(&mut source, Detail::All))
            .map_err(|error| match error {
                ParseError::Invalid { reason, .. } => reason,
                _ => "the header is incomplete",
            })?;
        let find = |is_wanted: fn(&crate::Track) -> bool| {
            let mut tracks = tracks.iter();
            tracks.find(|track| track.description.as_ref().is_some_and(is_wanted))
        };
        let main_track = find(crate::Track::is_video)
            .or_else(|| find(|track| !track.is_text()))
            .or_else(|| tracks.first())
            .ok_or("there are no tracks")?;
        Ok(Self {
            main_track: main_track.number,
            timecode_scale_ns: info.timecode_scale_ns,
        })
    }
}

impl ElementStart {
    /// Returns `None` when it is not complete.
    fn read(bytes: &[u8]) -> Result<Option<Self>> {
        let Some((id, id_len)) = read_vint(bytes)? else {
            return Ok(None);
        };
        let id = u32::try_from(id).map_err(|_| "an element ID is longer than 4 bytes")?;
        let Some((size, size_len)) = read_vint(&bytes[id_len..])? else {
            return Ok(None);
        };
        let mask = value_mask(size_len);
        Ok(Some(Self {
            id,
            len: id_len + size_len,
            payload_len: Some(size & mask).filter(|size| *size != mask),
        }))
    }
}

/// What precedes the frames of a block.
#[derive(Debug, Clone, Copy)]
struct BlockStart {
    track: u64,
    relative_timecode: i16,
    /// Only in a `SimpleBlock`.
    has_keyframe_flag: bool,
}

impl BlockStart {
    fn read(payload: &[u8]) -> Result<Self> {
        const KEYFRAME_FLAG: u8 = 0x80;

        let (track, len) = read_vint(payload)?.ok_or("a block is empty")?;
        let &[timecode_high, timecode_low, flags, ..] = &payload[len..] else {
            return Err("a block is empty");
        };
        Ok(Self {
            track: track & value_mask(len),
            relative_timecode: i16::from_be_bytes([timecode_high, timecode_low]),
            has_keyframe_flag: flags & KEYFRAME_FLAG != 0,
        })
    }
}

/// Returns the block of a group if it is a keyframe.
fn read_group(payload: &[u8]) -> Result<Option<BlockStart>> {
    const OVERLAP: &str = "an element overlaps the end of its parent";

    let mut block = None;
    let mut is_keyframe = true;
    let mut rest = payload;
    while !rest.is_empty() {
        let element = ElementStart::read(rest)?.ok_or(OVERLAP)?;
        let payload_len = element.payload_len.and_then(|len| usize::try_from(len).ok());
        let children = &rest[element.len..];
        let payload_len = payload_len.filter(|len| *len <= children.len()).ok_or(OVERLAP)?;
        let (payload, next) = children.split_at(payload_len);
        match element.id {
            id::BLOCK => block = Some(BlockStart::read(payload)?),
            id::REFERENCE_BLOCK => is_keyframe = false,
            _ => {}
        }
        rest = next;
    }
    Ok(block.filter(|_| is_keyframe))
}

/// Reads a variable-length integer, with its length. It keeps the length marker. Returns `None` when it is not complete.
fn read_vint(bytes: &[u8]) -> Result<Option<(u64, usize)>> {
    let Some(first) = bytes.first() else { return Ok(None) };
    if *first == 0 {
        return Err("an integer is longer than 8 bytes");
    }
    let len = first.leading_zeros() as usize + 1;
    let Some(bytes) = bytes.get(..len) else { return Ok(None) };
    Ok(Some((read_uint(bytes)?, len)))
}

/// Returns the bits of a variable-length integer that are not its length marker.
fn value_mask(len: usize) -> u64 {
    (1 << (7 * len)) - 1
}

fn read_uint(bytes: &[u8]) -> Result<u64> {
    if bytes.len() > 8 {
        return Err("an integer is longer than 8 bytes");
    }
    Ok(bytes.iter().fold(0, |value, byte| value << 8 | u64::from(*byte)))
}
