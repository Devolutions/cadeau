//! Bounded access to the bytes and the boxes of a file.

use std::io::{self, BufReader, Read, Seek, SeekFrom};

use super::{ParseError, Result};
use crate::boxes::{FourCc, BOX_HEADER_LEN, LARGE_BOX_HEADER_LEN};

/// Random access to the bytes of a file.
#[derive(Debug)]
pub(crate) struct Source<R> {
    reader: BufReader<R>,
    /// Absent after an error of the input: nothing tells how much of it was read.
    position: Option<u64>,
    len: u64,
    /// How many samples can still be read. Without a limit, a small file could tell that all its tracks have the same data.
    sample_budget: u64,
    /// How much data about the encryption of the samples can still be read, for the same reason.
    auxiliary_budget: u64,
}

/// Box whose payload is known to be within its parent, or within the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Element {
    pub(crate) kind: FourCc,
    /// Offset of the box.
    pub(crate) offset: u64,
    /// Offset of the payload.
    pub(crate) start: u64,
    pub(crate) end: u64,
}

impl Element {
    pub(crate) fn len(&self) -> u64 {
        self.end - self.start
    }

    /// Checks that the payload has at least `len` bytes.
    pub(crate) fn check_len(&self, len: u64) -> Result<()> {
        if self.len() < len {
            return Err(ParseError::invalid(self.offset, "a box is too short"));
        }
        Ok(())
    }
}

impl<R> Source<R> {
    /// Length of the file.
    pub(crate) fn len(&self) -> u64 {
        self.len
    }

    /// Starts to count the samples again.
    pub(crate) fn reset_sample_budget(&mut self) {
        // Most samples have more than one byte. A file can have two copies of its index.
        self.sample_budget = self.len.saturating_mul(2);
        self.auxiliary_budget = self.len;
    }

    /// Counts data about encryption. Returns `false` if there is more of it than what the file can have.
    #[must_use]
    pub(crate) fn count_auxiliary(&mut self, len: usize) -> bool {
        let left = self.auxiliary_budget.checked_sub(len as u64);
        self.auxiliary_budget = left.unwrap_or(0);
        left.is_some()
    }

    /// Counts a sample. Returns `false` if there are more of them than what a file of this length can have.
    #[must_use]
    pub(crate) fn count_sample(&mut self) -> bool {
        let left = self.sample_budget.checked_sub(1);
        self.sample_budget = left.unwrap_or(0);
        left.is_some()
    }
}

impl<R: Read + Seek> Source<R> {
    pub(crate) fn new(mut reader: R) -> Result<Self> {
        let len = reader.seek(SeekFrom::End(0))?;
        reader.seek(SeekFrom::Start(0))?;
        // Leaves room for sums of an offset and a few sizes of 32 bits.
        if len > i64::MAX as u64 / 2 {
            return Err(ParseError::invalid(0, "the file is too large"));
        }
        Ok(Self {
            reader: BufReader::with_capacity(64 * 1024, reader),
            position: Some(0),
            len,
            sample_budget: 0,
            auxiliary_budget: 0,
        })
    }

    /// Fills `buffer` with the bytes at `offset`. After an error, this can be called again.
    pub(crate) fn read_at(&mut self, offset: u64, buffer: &mut [u8]) -> Result<()> {
        if offset > self.len || buffer.len() as u64 > self.len - offset {
            return Err(ParseError::Truncated { offset });
        }
        let distance = self.position.take().and_then(|position| {
            let target = i64::try_from(offset).ok()?;
            Some(target - i64::try_from(position).ok()?)
        });
        match distance {
            // Keeps the content of the buffer when the target is in it, unlike an absolute seek.
            Some(distance) => self.reader.seek_relative(distance)?,
            None => {
                self.reader.seek(SeekFrom::Start(offset))?;
            }
        }
        self.reader.read_exact(buffer)?;
        self.position = Some(offset + buffer.len() as u64);
        Ok(())
    }

    /// Must be called when something else has moved the reader.
    pub(crate) fn forget_position(&mut self) {
        self.position = None;
    }

    pub(crate) fn read_array<const N: usize>(&mut self, offset: u64) -> Result<[u8; N]> {
        let mut bytes = [0; N];
        self.read_at(offset, &mut bytes)?;
        Ok(bytes)
    }

    pub(crate) fn read_u32(&mut self, offset: u64) -> Result<u32> {
        self.read_array(offset).map(u32::from_be_bytes)
    }

    pub(crate) fn read_u64(&mut self, offset: u64) -> Result<u64> {
        self.read_array(offset).map(u64::from_be_bytes)
    }

    /// Replaces the content of `buffer` with `len` bytes, which must be in the file before memory is reserved for them.
    pub(crate) fn read_to(&mut self, offset: u64, len: u64, buffer: &mut Vec<u8>) -> Result<()> {
        if offset > self.len || len > self.len - offset {
            return Err(ParseError::Truncated { offset });
        }
        let len = usize::try_from(len).map_err(|_| io::Error::from(io::ErrorKind::OutOfMemory))?;
        buffer
            .try_reserve(len.saturating_sub(buffer.len()))
            .map_err(|_| io::Error::from(io::ErrorKind::OutOfMemory))?;
        buffer.resize(len, 0);
        self.read_at(offset, buffer)
    }

    /// Reads the header of a box that must be entirely in its parent, which ends at `stop`.
    pub(crate) fn child(&mut self, offset: u64, stop: u64) -> Result<Element> {
        self.element(offset, stop)?
            .filter(|element| element.end <= stop)
            .ok_or_else(|| ParseError::invalid(offset, "a box overlaps the end of its parent"))
    }

    /// Reads the header of a box, which may end after `stop`. Returns `None` if the header itself does.
    pub(crate) fn element(&mut self, offset: u64, stop: u64) -> Result<Option<Element>> {
        let has_room = |len: usize| stop.checked_sub(offset).is_some_and(|room| room >= len as u64);
        if !has_room(BOX_HEADER_LEN) {
            return Ok(None);
        }
        let [s0, s1, s2, s3, kind @ ..]: [u8; BOX_HEADER_LEN] = self.read_array(offset)?;
        let (size, header_len) = match u32::from_be_bytes([s0, s1, s2, s3]) {
            0 => (stop - offset, BOX_HEADER_LEN),
            1 if !has_room(LARGE_BOX_HEADER_LEN) => return Ok(None),
            1 => (self.read_u64(offset + BOX_HEADER_LEN as u64)?, LARGE_BOX_HEADER_LEN),
            size => (size.into(), BOX_HEADER_LEN),
        };
        // Zeros at the end of a file are not a box.
        if size < header_len as u64 || kind == [0; 4] {
            return Err(ParseError::invalid(offset, "a box has an invalid size"));
        }
        let end = offset
            .checked_add(size)
            .ok_or_else(|| ParseError::invalid(offset, "a box is too large"))?;
        Ok(Some(Element {
            kind,
            offset,
            start: offset + header_len as u64,
            end,
        }))
    }

    /// Calls `visit` with each child of the box that spans from `start` to `end`.
    pub(crate) fn for_each_child(
        &mut self,
        start: u64,
        end: u64,
        mut visit: impl FnMut(&mut Self, Element) -> Result<()>,
    ) -> Result<()> {
        let mut position = start;
        while position < end {
            let element = self.child(position, end)?;
            visit(self, element)?;
            position = element.end;
        }
        Ok(())
    }

    /// Returns the first child of each given type.
    pub(crate) fn find_children<const N: usize>(
        &mut self,
        parent: Element,
        kinds: [FourCc; N],
    ) -> Result<[Option<Element>; N]> {
        let mut found = [None; N];
        self.for_each_child(parent.start, parent.end, |_, element| {
            if let Some(position) = kinds.iter().position(|kind| *kind == element.kind) {
                found[position].get_or_insert(element);
            }
            Ok(())
        })?;
        Ok(found)
    }

    /// Reads the version and the flags of a box.
    pub(crate) fn read_version(&mut self, element: Element) -> Result<(u8, u32)> {
        element.check_len(4)?;
        let [version, flags @ ..]: [u8; 4] = self.read_array(element.start)?;
        Ok((version, u32::from_be_bytes([0, flags[0], flags[1], flags[2]])))
    }

    /// Reads a table that starts at `offset` in the payload of a box, with its number of entries of `N` integers each.
    pub(crate) fn read_table<const N: usize>(&mut self, element: Element, offset: u64) -> Result<Vec<[u32; N]>> {
        element.check_len(offset + 4)?;
        let count = self.read_u32(element.start + offset)?;
        self.read_entries(element, offset + 4, count)
    }

    /// Reads `count` entries of `N` integers each.
    pub(crate) fn read_entries<const N: usize>(
        &mut self,
        element: Element,
        offset: u64,
        count: u32,
    ) -> Result<Vec<[u32; N]>> {
        let len = u64::from(count) * N as u64 * 4;
        element.check_len(offset + len)?;
        let mut bytes = Vec::new();
        self.read_to(element.start + offset, len, &mut bytes)?;
        Ok(bytes
            .chunks_exact(4 * N)
            .map(|entry| {
                let mut values = [0; N];
                for (value, bytes) in values.iter_mut().zip(entry.chunks_exact(4)) {
                    *value = bytes.try_into().map_or(0, u32::from_be_bytes);
                }
                values
            })
            .collect())
    }
}
