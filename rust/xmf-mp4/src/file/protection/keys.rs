//! Finds the key of each sample, and decrypts it.

use std::fmt;
use std::sync::Arc;

use super::modes::{apply, BlockCipher, Direction, Subsample, BLOCK_LEN};
use super::{EntryKey, KeyId, KeyUse};
use crate::file::SampleEntry;
use crate::parse::{SampleGroups, SEIG, SUBSAMPLE_LEN};

pub(super) type SharedCipher = Arc<dyn BlockCipher + Send + Sync>;

/// The keys that an application gave. They are never shown.
#[derive(Clone, Default)]
pub(in crate::file) struct Keys(Vec<(KeyId, SharedCipher)>);

impl fmt::Debug for Keys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Keys")
    }
}

impl Keys {
    pub(in crate::file) fn add(&mut self, id: KeyId, cipher: impl BlockCipher + Send + Sync + 'static) {
        self.0.retain(|(other, _)| *other != id);
        self.0.push((id, Arc::new(cipher)));
    }

    /// Adds the keys of another file, except those that are there already.
    pub(in crate::file) fn append(&mut self, others: Self) {
        for (id, cipher) in others.0 {
            if self.get(&id).is_none() {
                self.0.push((id, cipher));
            }
        }
    }

    pub(in crate::file) fn has(&self, id: &KeyId) -> bool {
        self.get(id).is_some()
    }

    fn get(&self, id: &KeyId) -> Option<&SharedCipher> {
        self.0.iter().find(|(other, _)| other == id).map(|(_, cipher)| cipher)
    }
}

/// Why a sample cannot be decrypted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::file) enum DecryptError {
    MissingKey(KeyId),
    /// The scheme is not known, or the data about the encryption of the sample is not valid.
    Unsupported,
}

/// How the samples of an entry are encrypted in the file that has them.
#[derive(Debug, Clone)]
enum Entry {
    Clear,
    Encrypted(EntryKey),
    Unknown,
}

/// The key of each sample of a track.
#[derive(Debug, Clone, Default)]
pub(in crate::file) struct TrackKeys {
    entries: Vec<Entry>,
    /// Those of the groups, or nothing for one that is not valid.
    groups: Vec<Option<KeyUse>>,
    /// The number of the sample after each run, and the number of its group, which starts at 1.
    runs: Vec<(u32, u32)>,
}

impl TrackKeys {
    pub(in crate::file) fn new(entries: &[SampleEntry], groups: &SampleGroups) -> Self {
        let entries = entries.iter().map(|entry| match entry.stored_protection() {
            None => Entry::Clear,
            Some(protection) => EntryKey::parse(protection).map_or(Entry::Unknown, Entry::Encrypted),
        });
        let mut keys = Self {
            entries: entries.collect(),
            ..Self::default()
        };
        if keys.is_clear() {
            return keys;
        }
        if let Some(descriptions) = groups.descriptions.iter().find(|group| group.kind == SEIG) {
            keys.groups = descriptions.entries.iter().map(|entry| KeyUse::parse(entry)).collect();
        }
        if let Some(assignment) = groups.assignments.iter().find(|group| group.kind == SEIG) {
            let mut end = 0u32;
            let runs = assignment.runs.iter().map(|run| {
                end = end.saturating_add(run.count);
                (end, run.description)
            });
            keys.runs = runs.collect();
        }
        keys
    }

    /// Returns whether no sample can be encrypted.
    pub(in crate::file) fn is_clear(&self) -> bool {
        self.entries.iter().all(|entry| matches!(entry, Entry::Clear))
    }

    /// Returns whether the encryption of some samples is not known.
    pub(in crate::file) fn is_unknown(&self) -> bool {
        self.entries.iter().any(|entry| matches!(entry, Entry::Unknown))
    }

    /// Returns whether some samples need data of their own to be decrypted.
    pub(in crate::file) fn needs_data(&self) -> bool {
        self.uses().any(|other| other.iv_len > 0)
    }

    fn uses(&self) -> impl Iterator<Item = &KeyUse> {
        let entries = self.entries.iter().filter_map(|entry| match entry {
            Entry::Encrypted(key) => Some(&key.usual),
            _ => None,
        });
        let groups = self.groups.iter().flatten();
        entries.chain(groups).filter(|key| key.is_encrypted)
    }

    /// Returns the keys that the samples need.
    pub(in crate::file) fn ids(&self) -> impl Iterator<Item = KeyId> + '_ {
        self.uses().map(|key| key.key_id)
    }

    /// Returns what a sample needs, or `None` if it is not encrypted. Numbers start at 0.
    fn find(&self, sample: u32, entry: u32) -> Result<Option<(&EntryKey, &KeyUse)>, DecryptError> {
        let entry = usize::try_from(entry).ok().and_then(|entry| self.entries.get(entry));
        let entry = match entry {
            Some(Entry::Encrypted(entry)) => entry,
            Some(Entry::Unknown) => return Err(DecryptError::Unsupported),
            Some(Entry::Clear) | None => return Ok(None),
        };
        let run = self.runs.partition_point(|(end, _)| *end <= sample);
        let group = self.runs.get(run).and_then(|(_, group)| group.checked_sub(1));
        let key = match group {
            Some(group) => {
                let group = usize::try_from(group).ok().and_then(|group| self.groups.get(group));
                group.and_then(Option::as_ref).ok_or(DecryptError::Unsupported)?
            }
            None => &entry.usual,
        };
        Ok(Some((entry, key)).filter(|_| key.is_encrypted))
    }

    /// Returns the size of the vector of a sample, or `None` if it is not encrypted.
    pub(in crate::file) fn iv_len(&self, sample: u32, entry: u32) -> Option<usize> {
        let found = self.find(sample, entry).ok()??;
        Some(found.1.iv_len.into())
    }

    /// Decrypts a sample in its place. `auxiliary` is the entry that the file has for it.
    ///
    /// The data does not change after an error.
    pub(in crate::file) fn decrypt(
        &self,
        keys: &Keys,
        (sample, entry): (u32, u32),
        auxiliary: &[u8],
        data: &mut [u8],
    ) -> Result<(), DecryptError> {
        let Some((entry, key)) = self.find(sample, entry)? else {
            return Ok(());
        };
        if data.is_empty() {
            return Ok(());
        }
        let cipher = keys.get(&key.key_id).ok_or(DecryptError::MissingKey(key.key_id))?;
        let (iv, subsamples) = parse_auxiliary(key, auxiliary).ok_or(DecryptError::Unsupported)?;
        apply(
            cipher.as_ref(),
            Direction::Decrypt,
            entry.scheme,
            key.pattern,
            iv,
            &subsamples,
            data,
        )
        .ok_or(DecryptError::Unsupported)
    }
}

/// Returns the vector of a sample, and its parts if it is not encrypted as a whole.
pub(super) fn parse_auxiliary(key: &KeyUse, auxiliary: &[u8]) -> Option<([u8; BLOCK_LEN], Vec<Subsample>)> {
    let len = usize::from(key.iv_len);
    let mut iv = key.constant_iv;
    if len > 0 {
        iv = [0; BLOCK_LEN];
        iv.get_mut(..len)?.copy_from_slice(auxiliary.get(..len)?);
    }
    let parts = auxiliary.get(len..)?;
    if parts.is_empty() {
        return Some((iv, Vec::new()));
    }
    let count = usize::from(u16::from_be_bytes(parts.get(..2)?.try_into().ok()?));
    let parts = parts.get(2..).filter(|parts| parts.len() == count * SUBSAMPLE_LEN)?;
    let parts = parts.chunks_exact(SUBSAMPLE_LEN).map(|part| Subsample {
        clear: u16::from_be_bytes([part[0], part[1]]),
        encrypted: u32::from_be_bytes([part[2], part[3], part[4], part[5]]),
    });
    Some((iv, parts.collect()))
}
