//! What a file tells about the encryption of each sample: a number that makes it different from the others, and which parts are encrypted.

use std::io::{Read, Seek};

use super::groups::{GroupRun, SampleGroups};
use super::source::{Element, Source};
use super::{ParseError, Result};
use crate::boxes::{kind, FourCc};
use crate::index::SampleIndex;

/// Types of groups and of data that are about encryption.
pub(crate) const SEIG: FourCc = *b"seig";
const SCHEMES: [FourCc; 4] = [*b"cenc", *b"cens", *b"cbc1", *b"cbcs"];

/// Flag of the boxes that tell the type of what they have.
const HAS_TYPE: u32 = 0x1;

/// Flag of an `senc` whose samples tell which parts of them are encrypted.
pub(crate) const HAS_SUBSAMPLES: u32 = 0x2;

/// Size of a pair of a number of clear bytes and a number of encrypted bytes.
pub(crate) const SUBSAMPLE_LEN: usize = 6;

/// An entry for each sample: its initialization vector, then the number of its parts and their sizes when only some parts are encrypted.
///
/// This is as in the file. The size of the vector is in the sample entry, or in the group of the sample.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Auxiliary {
    bytes: Vec<u8>,
    /// Where the entry of each sample ends. The samples after the last one have an empty entry.
    ends: Vec<u32>,
}

impl Auxiliary {
    /// Returns whether no sample has an entry.
    pub(crate) fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// Returns the entry of a sample, whose number starts at 0.
    pub(crate) fn get(&self, sample: u32) -> &[u8] {
        let position = |number: Option<u32>| {
            let end = number.and_then(|number| self.ends.get(usize::try_from(number).ok()?));
            end.and_then(|end| usize::try_from(*end).ok())
        };
        let Some(end) = position(Some(sample)) else {
            return &[];
        };
        let start = position(sample.checked_sub(1)).unwrap_or(0);
        self.bytes.get(start..end).unwrap_or_default()
    }

    /// Sets the entry of a sample, which comes after all those that have one. Returns `false` when there is too much data.
    #[must_use]
    pub(crate) fn push(&mut self, sample: u32, entry: &[u8]) -> bool {
        if entry.is_empty() {
            return true;
        }
        let end = u32::try_from(self.bytes.len() + entry.len()).ok();
        let (Some(end), Ok(sample)) = (end, usize::try_from(sample)) else {
            return false;
        };
        self.ends.resize(sample, self.ends.last().copied().unwrap_or(0));
        self.bytes.extend_from_slice(entry);
        self.ends.push(end);
        true
    }

    /// Adds some entries of another track after the first `sample_count` samples of this one.
    pub(crate) fn append(&mut self, other: &Self, start: u32, count: u32, sample_count: u32) {
        if other.is_empty() {
            return;
        }
        for number in 0..count {
            if !self.push(
                sample_count.saturating_add(number),
                other.get(start.saturating_add(number)),
            ) {
                return;
            }
        }
    }
}

/// Where the encryption data of some samples is, and what it is relative to.
#[derive(Debug, Clone, Copy)]
pub(super) struct Place {
    pub(super) parent: Element,
    /// What the positions are relative to.
    pub(super) base: u64,
    /// Number of samples before those.
    pub(super) first: u32,
}

/// Reads the entries of the samples from `place.first` on. `iv_sizes` has the size of the vectors for each sample entry whose samples are
/// encrypted.
///
/// Without valid data, the samples have no entries, and cannot be decrypted.
pub(super) fn read_auxiliary<R: Read + Seek>(
    source: &mut Source<R>,
    place: Place,
    index: &SampleIndex,
    groups: &SampleGroups,
    iv_sizes: &[Option<u8>],
    auxiliary: &mut Auxiliary,
) -> Result<()> {
    let count = index.len().saturating_sub(place.first);
    let [data, sizes, offsets] = find_boxes(source, place.parent)?;
    if count == 0 {
        return Ok(());
    }
    if let Some(data) = data {
        let mut entries = Vec::new();
        source.read_to(data.start, data.len(), &mut entries)?;
        let mut iv_sizes = SampleIvSizes::new(index, groups, iv_sizes, place.first);
        let lens = split_entries(&entries, count, || iv_sizes.next().unwrap_or(0));
        if let Some(lens) = lens {
            push_entries(source, auxiliary, place.first, &entries[8..], &lens);
            return Ok(());
        }
    }
    let (Some(sizes), Some(offsets)) = (sizes, offsets) else {
        return Ok(());
    };
    read_from_table(source, place, index, (sizes, offsets), auxiliary)
}

/// Returns the first `senc`, and the first `saiz` and `saio` that are about encryption.
fn find_boxes<R: Read + Seek>(source: &mut Source<R>, parent: Element) -> Result<[Option<Element>; 3]> {
    let mut found = [None; 3];
    source.for_each_child(parent.start, parent.end, |source, element| {
        let position = match element.kind {
            kind::SENC => 0,
            kind::SAIZ => 1,
            kind::SAIO => 2,
            _ => return Ok(()),
        };
        element.check_len(8)?;
        let (_, flags) = source.read_version(element)?;
        let is_about_encryption =
            position == 0 || flags & HAS_TYPE == 0 || SCHEMES.contains(&source.read_array(element.start + 4)?);
        if is_about_encryption {
            found[position].get_or_insert(element);
        }
        Ok(())
    })?;
    Ok(found)
}

/// Returns the size of the entry of each sample in the content of an `senc`, or `None` if this is not what it has.
///
/// The box can have more samples than the file, when it is cut short.
fn split_entries(content: &[u8], count: u32, mut iv_size: impl FnMut() -> u8) -> Option<Vec<usize>> {
    let (header, mut entries) = (content.get(..8)?, content.get(8..)?);
    let has_subsamples = u32::from(header[3]) & HAS_SUBSAMPLES != 0;
    let stored = u32::from_be_bytes(header[4..8].try_into().ok()?);
    if stored < count {
        return None;
    }
    let mut lens = Vec::new();
    for _ in 0..count {
        let mut len = usize::from(iv_size());
        if has_subsamples {
            let subsamples = entries.get(len..len + 2)?;
            len += 2 + usize::from(u16::from_be_bytes([subsamples[0], subsamples[1]])) * SUBSAMPLE_LEN;
        }
        entries = entries.get(len..)?;
        lens.push(len);
    }
    // What is left would mean that the size of the vectors is wrong.
    (stored > count || entries.is_empty()).then_some(lens)
}

fn push_entries<R>(source: &mut Source<R>, auxiliary: &mut Auxiliary, first: u32, mut bytes: &[u8], lens: &[usize]) {
    for (number, len) in (first..).zip(lens) {
        let (entry, rest) = bytes.split_at((*len).min(bytes.len()));
        bytes = rest;
        // No parts: nothing is encrypted, or everything is. Both are the same without this number.
        let entry = if entry == [0, 0] { &[] } else { entry };
        if !source.count_auxiliary(entry.len()) || !auxiliary.push(number, entry) {
            return;
        }
    }
}

/// Reads the entries of samples whose sizes and positions are in tables.
fn read_from_table<R: Read + Seek>(
    source: &mut Source<R>,
    place: Place,
    index: &SampleIndex,
    (sizes, offsets): (Element, Element),
    auxiliary: &mut Auxiliary,
) -> Result<()> {
    let invalid = |element: Element| ParseError::invalid(element.offset, "the encryption of the samples is invalid");
    let type_len = |flags: u32| if flags & HAS_TYPE == 0 { 0 } else { 8 };

    let (_, flags) = source.read_version(sizes)?;
    let position = 4 + type_len(flags);
    sizes.check_len(position + 5)?;
    let [same] = source.read_array(sizes.start + position)?;
    let stored = source.read_u32(sizes.start + position + 1)?;
    let count = index.len().saturating_sub(place.first).min(stored);
    let count_len = u64::from(count);
    let mut lens = Vec::new();
    if same == 0 {
        sizes.check_len(position + 5 + count_len)?;
        source.read_to(sizes.start + position + 5, count_len, &mut lens)?;
    }

    let (version, flags) = source.read_version(offsets)?;
    let position = 4 + type_len(flags);
    let starts: Vec<u64> = if version == 0 {
        let entries = source.read_table::<1>(offsets, position)?;
        entries.into_iter().map(|[offset]| offset.into()).collect()
    } else {
        let entries = source.read_table::<2>(offsets, position)?;
        let entries = entries.into_iter();
        entries
            .map(|[high, low]| u64::from(high) << 32 | u64::from(low))
            .collect()
    };
    // There is one position for all the samples, or one for each chunk.
    let mut chunks = index.chunks_from(place.first);
    let mut bytes = Vec::new();
    let mut number = 0u32;
    for start in &starts {
        let chunk_len = match starts.len() {
            1 => count,
            _ => chunks.next().map_or(0, |chunk| chunk.sample_count),
        };
        let end = number.saturating_add(chunk_len).min(count);
        let mut position = place.base.checked_add(*start).ok_or_else(|| invalid(offsets))?;
        while number < end {
            let at = usize::try_from(number).unwrap_or(usize::MAX);
            let len = lens.get(at).copied().unwrap_or(same);
            source.read_to(position, len.into(), &mut bytes)?;
            if !source.count_auxiliary(bytes.len()) || !auxiliary.push(place.first + number, &bytes) {
                return Err(invalid(sizes));
            }
            position += u64::from(len);
            number += 1;
        }
    }
    Ok(())
}

/// The size of the vector of each sample.
struct SampleIvSizes<'a> {
    /// For each group, if it tells the size.
    groups: Vec<u8>,
    group_runs: std::vec::IntoIter<GroupRun>,
    group_run: GroupRun,
    chunks: Box<dyn Iterator<Item = (u32, u32)> + 'a>,
    chunk: (u32, u32),
    entries: &'a [Option<u8>],
}

impl<'a> SampleIvSizes<'a> {
    fn new(index: &'a SampleIndex, groups: &SampleGroups, entries: &'a [Option<u8>], first: u32) -> Self {
        let descriptions = groups.descriptions.iter().find(|group| group.kind == SEIG);
        let descriptions = descriptions.map(|group| group.entries.iter());
        Self {
            groups: descriptions
                .into_iter()
                .flatten()
                .map(|entry| entry.get(3).copied().unwrap_or(0))
                .collect(),
            group_runs: groups.last_runs(SEIG, first).into_iter(),
            group_run: GroupRun {
                count: 0,
                description: 0,
            },
            chunks: Box::new(
                index
                    .chunks_from(first)
                    .map(|chunk| (chunk.sample_count, chunk.description)),
            ),
            chunk: (0, 0),
            entries,
        }
    }
}

impl Iterator for SampleIvSizes<'_> {
    type Item = u8;

    fn next(&mut self) -> Option<u8> {
        while self.chunk.0 == 0 {
            self.chunk = self.chunks.next()?;
        }
        self.chunk.0 -= 1;
        while self.group_run.count == 0 {
            match self.group_runs.next() {
                Some(run) => self.group_run = run,
                None => break,
            }
        }
        self.group_run.count = self.group_run.count.saturating_sub(1);
        let position = |number: u32| usize::try_from(number).unwrap_or(usize::MAX);
        let group = self.group_run.description.checked_sub(1);
        let group = group.and_then(|group| self.groups.get(position(group)));
        let entry = self.entries.get(position(self.chunk.1)).copied().flatten();
        // Samples that are in no group have the settings of their entry.
        Some(entry.map_or(0, |entry| group.copied().unwrap_or(entry)))
    }
}
