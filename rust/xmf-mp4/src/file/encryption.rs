//! Keeps, removes or adds the encryption of the tracks of a movie when it is written.

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::io::{Read, Seek};

use super::movie::{Contents, Inputs, Movie, MovieTrack, WriteError};
use super::protection::{BlockCipher, DecryptError, Encryption, EntryStructure, KeyId, Keys, NewProtection, TrackKeys};
use super::{chapters, CodecName, SampleEntry, Track};
use crate::boxes::kind;
use crate::index::{Sample, SampleCursor};
use crate::parse::{Auxiliary, GroupDescriptions, GroupRuns, Grouping, SEIG};

impl From<DecryptError> for WriteError {
    fn from(error: DecryptError) -> Self {
        match error {
            DecryptError::MissingKey(id) => Self::MissingKey(id),
            DecryptError::Unsupported => Self::Encrypted,
        }
    }
}

impl<R: Read + Seek> Movie<R> {
    /// Returns the keys that the encrypted tracks of the input need.
    #[must_use]
    pub fn key_ids(&self) -> Vec<KeyId> {
        let tracks = self.contents.tracks.iter();
        let ids: BTreeSet<_> = tracks
            .flat_map(|track| track.keys().ids().collect::<Vec<_>>())
            .collect();
        ids.into_iter().collect()
    }

    /// Gives a key, which [`decrypt`](Self::decrypt) needs. Copies that stay encrypted do not need it.
    ///
    /// Nothing tells whether the key is the right one: with another one, the packets have no meaning.
    pub fn add_key(&mut self, id: KeyId, cipher: impl BlockCipher + Send + Sync + 'static) {
        self.contents.keys.add(id, cipher);
    }

    /// Writes the packets without encryption. Otherwise, those that are encrypted stay so, also when the movie is cut, joined or split.
    ///
    /// The [keys](Self::add_key) can be added before or after. Without them, writing fails.
    pub fn decrypt(&mut self) {
        self.contents.new_protection = None;
        for track in &mut self.contents.tracks {
            track.new_auxiliary = None;
            if !track.track.entries.iter().any(SampleEntry::is_encrypted) {
                continue;
            }
            for entry in &mut track.track.entries {
                *entry = entry.without_protection();
            }
            track.group();
        }
    }

    /// Encrypts the packets with a key. Those that are encrypted already are decrypted first, which needs their [keys](Self::add_key).
    ///
    /// Anyone can still read the times and the sizes of the packets, the tags, the covers and the chapters.
    pub fn encrypt(&mut self, encryption: Encryption, cipher: impl BlockCipher + Send + Sync + 'static) {
        self.decrypt();
        self.contents.new_protection = Some(NewProtection::new(encryption, cipher));
    }
}

/// What is done with the packets of a track when they are copied.
#[derive(Debug)]
pub(super) struct Change<'a> {
    /// How they are encrypted in the input, and the keys.
    old: TrackKeys,
    keys: &'a Keys,
    auxiliary: &'a Auxiliary,
    /// How they are encrypted in the copy.
    new: Option<(&'a NewProtection, Vec<EntryStructure>, &'a Auxiliary)>,
}

impl Change<'_> {
    /// Reads a packet, and decrypts it.
    pub(super) fn read<R: Read + Seek>(
        &self,
        sample: &Sample,
        number: u32,
        inputs: &mut Inputs<R>,
        data: &mut Vec<u8>,
    ) -> Result<(), WriteError> {
        inputs.read_to(sample.offset, sample.len.into(), data)?;
        let auxiliary = self.auxiliary.get(number);
        self.old
            .decrypt(self.keys, (number, sample.description), auxiliary, data)?;
        Ok(())
    }

    /// Encrypts a packet, if the copy is encrypted.
    pub(super) fn encrypt(&self, sample: &Sample, number: u32, data: &mut [u8]) -> Result<(), WriteError> {
        let Some((protection, structures, auxiliary)) = &self.new else {
            return Ok(());
        };
        let structure = structure_of(structures, sample).ok_or(WriteError::Encrypted)?;
        let result = protection.encrypt(structure, auxiliary.get(number), data);
        result.ok_or(WriteError::Encrypted)
    }
}

fn structure_of(structures: &[EntryStructure], sample: &Sample) -> Option<EntryStructure> {
    structures.get(usize::try_from(sample.description).ok()?).copied()
}

/// What a copy has about the encryption of a packet.
#[derive(Debug, Clone, Copy)]
pub(super) struct SampleProtection<'a> {
    /// Its vector, and its parts if it is not encrypted as a whole.
    pub(super) entry: &'a [u8],
    /// Size of the vector.
    pub(super) iv_len: usize,
    /// How much is encrypted when this is all of it, or zero.
    pub(super) whole_len: u32,
}

/// What a copy has about the encryption of the packets of a track.
#[derive(Debug)]
pub(super) enum OutputAuxiliary<'a> {
    /// They are not encrypted.
    None,
    /// As in the input.
    Same(TrackKeys, &'a Auxiliary),
    New(&'a NewProtection, Vec<EntryStructure>, &'a Auxiliary),
}

impl<'a> OutputAuxiliary<'a> {
    /// Returns whether no packet has data about its encryption.
    pub(super) fn is_empty(&self) -> bool {
        match self {
            Self::None => true,
            Self::Same(_, auxiliary) | Self::New(_, _, auxiliary) => auxiliary.is_empty(),
        }
    }

    /// Returns what the copy has for a packet, or `None` if the track has nothing for its packets.
    pub(super) fn get(&self, number: u32, sample: &Sample) -> Option<SampleProtection<'a>> {
        if self.is_empty() {
            return None;
        }
        let (auxiliary, iv_len) = match self {
            Self::None => return None,
            Self::Same(keys, auxiliary) => (*auxiliary, keys.iv_len(number, sample.description)),
            Self::New(protection, structures, auxiliary) => {
                let structure = structure_of(structures, sample)?;
                (*auxiliary, Some(protection.iv_len(structure)))
            }
        };
        Some(SampleProtection {
            entry: auxiliary.get(number),
            iv_len: iv_len.unwrap_or(0),
            whole_len: iv_len.map_or(0, |_| sample.len),
        })
    }
}

impl MovieTrack {
    /// Returns how the packets are encrypted in the input.
    fn keys(&self) -> TrackKeys {
        TrackKeys::new(&self.track.entries, &self.groups)
    }

    /// Returns how the packets of each entry are split when they are encrypted.
    fn structures(&self) -> Vec<EntryStructure> {
        self.track.entries.iter().map(NewProtection::structure).collect()
    }

    /// Returns whether the packets are decrypted when they are copied.
    fn is_decrypted(&self) -> bool {
        let mut entries = self.track.entries.iter();
        entries.any(|entry| entry.stored_protection().is_some() && !entry.is_encrypted())
    }

    /// Returns whether the encryption of a new file is useful for this track. Chapters are also elsewhere in the file.
    fn has_content(&self, chapters: &[u32]) -> bool {
        let is_time_code = |track: &Track| {
            let mut entries = track.entries.iter();
            entries.any(|entry| entry.codec() == CodecName::TimeCode)
        };
        !chapters.contains(&self.track.id) && !is_time_code(&self.track)
    }
}

impl Contents {
    /// Returns the encryption of a track in the copy, when it is not the one of the input.
    fn new_protection(&self, track: &MovieTrack) -> Option<&NewProtection> {
        let protection = self.new_protection.as_ref()?;
        let chapters = chapters::track_ids(self.tracks.iter().map(|track| &track.track));
        track.has_content(&chapters).then_some(protection)
    }

    /// Returns why the tracks cannot be written, when this is about their encryption.
    pub(super) fn check_protection(&self) -> Result<(), WriteError> {
        for track in &self.tracks {
            let keys = track.keys();
            let has_data = track.index.is_empty() || !track.auxiliary.is_empty() || !keys.needs_data();
            if keys.is_unknown() || !has_data {
                return Err(WriteError::Encrypted);
            }
            let missing = keys.ids().find(|id| !self.keys.has(id));
            if let Some(id) = missing.filter(|_| track.is_decrypted()) {
                return Err(WriteError::MissingKey(id));
            }
        }
        Ok(())
    }

    /// Chooses what is encrypted in each packet, if the copy has another encryption. This reads the packets whose headers stay clear.
    ///
    /// A track keeps what was chosen for it, also when a later one fails. No two packets ever have the same number, however often this is called.
    pub(super) fn prepare<R: Read + Seek>(&mut self, inputs: &mut Inputs<R>) -> Result<(), WriteError> {
        self.check(inputs.len())?;
        let Some(mut protection) = self.new_protection.clone() else {
            return Ok(());
        };
        let (mut data, mut entry) = (Vec::new(), Vec::new());
        for position in 0..self.tracks.len() {
            let track = &self.tracks[position];
            if track.new_auxiliary.is_some() || self.new_protection(track).is_none() {
                continue;
            }
            let structures = track.structures();
            let reader = Change {
                old: track.keys(),
                keys: &self.keys,
                auxiliary: &track.auxiliary,
                new: None,
            };
            let mut auxiliary = Auxiliary::default();
            let mut cursor = SampleCursor::default();
            for number in 0..track.index.len() {
                let Some(sample) = cursor.next(&track.index) else {
                    break;
                };
                let structure = structure_of(&structures, &sample).ok_or(WriteError::Encrypted)?;
                data.clear();
                if NewProtection::needs_content(structure) {
                    reader.read(&sample, number, inputs, &mut data)?;
                }
                protection.describe(structure, &data, &mut entry);
                if !auxiliary.push(number, &entry) {
                    return Err(WriteError::TooLarge);
                }
            }
            // Both at once: the numbers of this track must never be given again, whatever happens to the next one.
            self.new_protection = Some(protection.clone());
            self.tracks[position].new_auxiliary = Some(auxiliary);
        }
        Ok(())
    }

    /// Returns what to do with the packets of each track, or `None` for those that are copied as they are.
    pub(super) fn changes(&self) -> Vec<Option<Change<'_>>> {
        let tracks = self.tracks.iter().map(|track| {
            let new = self.new_protection(track).zip(track.new_auxiliary.as_ref());
            let new = new.map(|(protection, auxiliary)| (protection, track.structures(), auxiliary));
            (new.is_some() || track.is_decrypted()).then(|| Change {
                old: track.keys(),
                keys: &self.keys,
                auxiliary: &track.auxiliary,
                new,
            })
        });
        tracks.collect()
    }

    pub(super) fn output_entries<'a>(&self, track: &'a MovieTrack) -> Cow<'a, [SampleEntry]> {
        let entries = &track.track.entries;
        match self.new_protection(track) {
            Some(protection) => {
                let entries = entries.iter();
                let entries = entries.map(|entry| entry.with_protection(protection, track.track.handler));
                Cow::Owned(entries.collect())
            }
            None => Cow::Borrowed(entries),
        }
    }

    pub(super) fn output_auxiliary<'a>(&'a self, track: &'a MovieTrack) -> OutputAuxiliary<'a> {
        if let Some((protection, auxiliary)) = self.new_protection(track).zip(track.new_auxiliary.as_ref()) {
            return OutputAuxiliary::New(protection, track.structures(), auxiliary);
        }
        let keys = track.keys();
        if keys.is_clear() || track.is_decrypted() {
            return OutputAuxiliary::None;
        }
        OutputAuxiliary::Same(keys, &track.auxiliary)
    }

    /// Returns how the sound is grouped. What is encrypted has its own number for each packet, so packets cannot be grouped.
    pub(super) fn output_grouping(&self, track: &MovieTrack) -> Option<Grouping> {
        track.grouping.filter(|_| self.new_protection(track).is_none())
    }

    /// Returns whether the groups tell which key the packets of the copy need.
    fn keeps_key_groups(&self, track: &MovieTrack) -> bool {
        self.new_protection(track).is_none() && !track.is_decrypted()
    }

    pub(super) fn output_group_descriptions<'a>(&self, track: &'a MovieTrack) -> Vec<&'a GroupDescriptions> {
        let keeps_keys = self.keeps_key_groups(track);
        let groups = track.groups.descriptions.iter();
        groups.filter(|group| keeps_keys || group.kind != SEIG).collect()
    }

    pub(super) fn output_groups(&self, track: &MovieTrack, start: u32, count: u32) -> Vec<GroupRuns> {
        let keeps_keys = self.keeps_key_groups(track);
        let mut groups = track.groups.slice(start, count);
        groups.retain(|group| keeps_keys || group.kind != SEIG);
        groups
    }

    /// Returns the other boxes of the `moov`. Those that tell how to get a key are only useful for the encryption of the input.
    pub(super) fn output_extras(&self) -> Cow<'_, [Vec<u8>]> {
        let is_about_keys = |extra: &Vec<u8>| extra.get(4..8) == Some(&kind::PSSH);
        let is_encrypted = |track: &MovieTrack| track.track.entries.iter().any(SampleEntry::is_encrypted);
        let keeps_keys = self.new_protection.is_none() && self.tracks.iter().any(is_encrypted);
        if self.new_protection.is_none() && (keeps_keys || !self.extras.iter().any(is_about_keys)) {
            return Cow::Borrowed(&self.extras);
        }
        let others = self.extras.iter().filter(|extra| !is_about_keys(extra)).cloned();
        let new = self.new_protection.iter().map(NewProtection::key_box);
        Cow::Owned(others.chain(new).collect())
    }
}
