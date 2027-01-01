//! What a change in place overwrites, saved at the end of the file until the change is done.
//!
//! The mark in the EBML header tells that a change has started. While it is there, the saved bytes count, and not what is in
//! their place. Setting and removing the mark writes a single byte, so a file always has either all of a change or nothing of it.
//!
//! The saved bytes are in a `Void` element, which ends with their places, and then with a footer that has a fixed size. Only the
//! [list of the events](crate::EventList) can be after it.

use std::ops::Range;

use crate::ebml::{fixed_size, id, put_id};

/// Where the mark is: the first byte of the size of the EBML header, which is never zero in a valid file.
pub(crate) const MARK_OFFSET: u64 = 4;

/// Start of a file with the mark.
pub(crate) const MARKED: [u8; 5] = [0x1A, 0x45, 0xDF, 0xA3, 0];

const MAGIC: &[u8; 16] = b"xmf-webm change\0";
pub(crate) const FOOTER_LEN: usize = 48;
/// Length of the header of the element.
pub(crate) const HEAD_LEN: u64 = 9;
const ENTRY_LEN: u64 = 16;
/// Largest number of places. A change needs a few ones, and each can take a read of its own.
pub(crate) const MAX_ENTRIES: usize = 1000;

/// Saved bytes: their place in the file as it was, and where they are now.
#[derive(Debug, Clone)]
pub(crate) struct Saved {
    pub(crate) place: Range<u64>,
    pub(crate) from: u64,
}

/// End of a journal.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Footer {
    count: u64,
    /// Length of the file before the change.
    pub(crate) old_len: u64,
    /// Length of the file after the change.
    pub(crate) new_len: u64,
    /// Where the element starts.
    pub(crate) start: u64,
}

/// Whole journal, whose numbers agree with each other.
#[derive(Debug, Clone)]
pub(crate) struct Journal {
    pub(crate) footer: Footer,
    pub(crate) end: u64,
    /// The first one is the mark.
    pub(crate) saved: Vec<Saved>,
}

impl Footer {
    pub(crate) fn parse(bytes: &[u8; FOOTER_LEN]) -> Option<Self> {
        let (magic, numbers) = bytes.split_at(MAGIC.len());
        let mut numbers = numbers
            .chunks_exact(8)
            .filter_map(|bytes| bytes.try_into().ok().map(u64::from_be_bytes));
        let footer = Self {
            count: numbers.next()?,
            old_len: numbers.next()?,
            new_len: numbers.next()?,
            start: numbers.next()?,
        };
        (magic == MAGIC && footer.count <= MAX_ENTRIES as u64).then_some(footer)
    }

    /// Returns where the places are in a journal that ends at `end`.
    pub(crate) fn table(&self, end: u64) -> Option<Range<u64>> {
        let end = end.checked_sub(FOOTER_LEN as u64)?;
        Some(end.checked_sub(self.count * ENTRY_LEN)?..end)
    }

    /// Returns the header that the element has when it ends at `end`.
    pub(crate) fn head(&self, end: u64) -> Option<Vec<u8>> {
        end.checked_sub(self.start)?.checked_sub(HEAD_LEN).map(encode_head)
    }

    /// Returns what is saved, from the bytes of the table that starts at `table_start`, or `None` if they are wrong.
    ///
    /// The first place is the one of the mark, and no place touches the journal, so the saved bytes stay the same while they are put
    /// back.
    pub(crate) fn saved(&self, table: &[u8], table_start: u64) -> Option<Vec<Saved>> {
        let mut all = Vec::with_capacity(table.len() / 16);
        let mut numbers = table
            .chunks_exact(8)
            .filter_map(|bytes| bytes.try_into().ok().map(u64::from_be_bytes));
        let mut last_end = 0;
        let mut from = 0u64;
        while let (Some(start), Some(len)) = (numbers.next(), numbers.next()) {
            let end = start.checked_add(len)?;
            if start < last_end || len == 0 || end > self.old_len {
                return None;
            }
            all.push(Saved {
                place: start..end,
                from,
            });
            last_end = end;
            from = from.checked_add(len)?;
        }
        let end = table_start + table.len() as u64 + FOOTER_LEN as u64;
        let is_outside = |saved: &Saved| saved.place.end <= self.start || saved.place.start >= end;
        let mark = &all.first()?.place;
        if mark.start != MARK_OFFSET || mark.end != MARK_OFFSET + 1 || !all.iter().all(is_outside) {
            return None;
        }
        let first = table_start.checked_sub(from)?;
        if first < self.start.checked_add(HEAD_LEN)? {
            return None;
        }
        for saved in &mut all {
            saved.from += first;
        }
        Some(all)
    }
}

/// Number of bytes of a journal for places of `saved_len` bytes in all.
pub(crate) fn encoded_len(count: usize, saved_len: u64) -> u64 {
    HEAD_LEN + saved_len + count as u64 * ENTRY_LEN + FOOTER_LEN as u64
}

/// Encodes the start of an element with `size` bytes after it.
pub(crate) fn encode_head(size: u64) -> Vec<u8> {
    let mut out = Vec::new();
    put_id(&mut out, id::VOID);
    out.extend(fixed_size(size));
    out
}

/// Encodes what follows the [head](encode_head) of an element that starts at `start`. Other bytes can be between them. The places are
/// sorted, and never touch a byte twice.
pub(crate) fn encode(saved: &[(u64, Vec<u8>)], old_len: u64, new_len: u64, start: u64) -> Vec<u8> {
    let mut out = Vec::new();
    for (_, bytes) in saved {
        out.extend_from_slice(bytes);
    }
    for (start, bytes) in saved {
        out.extend(start.to_be_bytes());
        out.extend((bytes.len() as u64).to_be_bytes());
    }
    out.extend_from_slice(MAGIC);
    for number in [saved.len() as u64, old_len, new_len, start] {
        out.extend(number.to_be_bytes());
    }
    out
}
