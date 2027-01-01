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
pub(crate) const FOOTER_LEN: usize = 40;
const ENTRY_LEN: u64 = 16;
/// Largest number of places, which limits the memory that a damaged file takes.
pub(crate) const MAX_ENTRIES: usize = 20_000;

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
        };
        (magic == MAGIC && footer.count <= MAX_ENTRIES as u64).then_some(footer)
    }

    /// Returns where the places are in a journal that ends at `end`.
    pub(crate) fn table(&self, end: u64) -> Option<Range<u64>> {
        let end = end.checked_sub(FOOTER_LEN as u64)?;
        Some(end.checked_sub(self.count * ENTRY_LEN)?..end)
    }

    /// Returns what is saved, from the bytes of the table that starts at `table_start`, or `None` if they are wrong.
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
        let first = table_start.checked_sub(from)?;
        for saved in &mut all {
            saved.from += first;
        }
        Some(all)
    }
}

/// Number of bytes that [`encode`] gives for places of `saved_len` bytes in all.
pub(crate) fn encoded_len(count: usize, saved_len: u64) -> u64 {
    9 + saved_len + count as u64 * ENTRY_LEN + FOOTER_LEN as u64
}

/// Encodes a journal. The places are sorted, and never touch a byte twice.
pub(crate) fn encode(saved: &[(u64, Vec<u8>)], old_len: u64, new_len: u64) -> Vec<u8> {
    let saved_len = saved.iter().map(|(_, bytes)| bytes.len() as u64).sum();
    let mut out = Vec::new();
    put_id(&mut out, id::VOID);
    out.extend(fixed_size(encoded_len(saved.len(), saved_len) - 9));
    for (_, bytes) in saved {
        out.extend_from_slice(bytes);
    }
    for (start, bytes) in saved {
        out.extend(start.to_be_bytes());
        out.extend((bytes.len() as u64).to_be_bytes());
    }
    out.extend_from_slice(MAGIC);
    for number in [saved.len() as u64, old_len, new_len] {
        out.extend(number.to_be_bytes());
    }
    out
}
