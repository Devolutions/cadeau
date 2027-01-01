//! Encrypts the packets of a new file.

use std::fmt;
use std::sync::Arc;

use super::keys::{parse_auxiliary, SharedCipher};
use super::modes::{apply, BlockCipher, Direction, Pattern, Subsample, BLOCK_LEN};
use super::parts::Structure;
use super::{KeyId, KeyUse, Scheme};
use crate::boxes::{kind, put_box, put_full_box, put_u16, put_u32, to_u32, FourCc};
use crate::file::{MediaKind, SampleEntry};

/// How to encrypt a new file. The key is not in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Encryption {
    scheme: Scheme,
    key_id: KeyId,
    iv: [u8; BLOCK_LEN],
}

impl Encryption {
    /// Chooses [`Scheme::Cenc`], and the key with this ID.
    ///
    /// Each packet has the next number after the one of the packet before, and the first one has `first_iv`. Two packets that have the
    /// same key must never have the same number, also in different files: a random number is a good choice.
    #[must_use]
    pub fn cenc(key_id: KeyId, first_iv: u64) -> Self {
        let mut iv = [0; BLOCK_LEN];
        iv[..8].copy_from_slice(&first_iv.to_be_bytes());
        Self {
            scheme: Scheme::Cenc,
            key_id,
            iv,
        }
    }

    /// Chooses [`Scheme::Cbcs`], and the key with this ID. All the packets have the same `iv`, which should be random.
    #[must_use]
    pub const fn cbcs(key_id: KeyId, iv: [u8; 16]) -> Self {
        Self {
            scheme: Scheme::Cbcs,
            key_id,
            iv,
        }
    }

    /// Returns the scheme.
    #[must_use]
    pub const fn scheme(&self) -> Scheme {
        self.scheme
    }

    /// Returns the ID of the key.
    #[must_use]
    pub const fn key_id(&self) -> KeyId {
        self.key_id
    }

    /// Returns what the samples of an entry have in their `tenc`.
    ///
    /// Only pictures whose headers stay clear have a pattern: programs do not agree about what it means for whole samples.
    fn key_use(&self, structure: EntryStructure) -> KeyUse {
        let (iv_len, constant_iv, pattern) = match (self.scheme, structure.0) {
            (Scheme::Cbcs, Structure::Unknown) => (0, self.iv, Pattern::default()),
            (Scheme::Cbcs, _) => (0, self.iv, Pattern { encrypted: 1, clear: 9 }),
            _ => (8, [0; BLOCK_LEN], Pattern::default()),
        };
        KeyUse {
            is_encrypted: true,
            key_id: self.key_id,
            iv_len,
            constant_iv,
            pattern,
        }
    }
}

/// The encryption of a file that is being written, with its key.
#[derive(Clone)]
pub(in crate::file) struct NewProtection {
    encryption: Encryption,
    cipher: SharedCipher,
    /// The number of the next packet.
    next_iv: u64,
}

impl fmt::Debug for NewProtection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("NewProtection").field(&self.encryption).finish()
    }
}

/// What encrypts the samples of an entry.
#[derive(Debug, Clone, Copy)]
pub(in crate::file) struct EntryStructure(Structure);

impl NewProtection {
    pub(in crate::file) fn new(encryption: Encryption, cipher: impl BlockCipher + Send + Sync + 'static) -> Self {
        let [a, b, c, d, e, f, g, h, ..] = encryption.iv;
        Self {
            encryption,
            cipher: Arc::new(cipher),
            next_iv: u64::from_be_bytes([a, b, c, d, e, f, g, h]),
        }
    }

    /// Returns how the samples of an entry are split.
    pub(in crate::file) fn structure(entry: &SampleEntry) -> EntryStructure {
        EntryStructure(Structure::of(entry))
    }

    /// Returns whether the content of the samples must be known before they are encrypted.
    pub(in crate::file) fn needs_content(structure: EntryStructure) -> bool {
        structure.0 != Structure::Unknown
    }

    /// Writes what a file has about the encryption of the next sample.
    pub(in crate::file) fn describe(&mut self, structure: EntryStructure, data: &[u8], entry: &mut Vec<u8>) {
        entry.clear();
        if self.encryption.scheme == Scheme::Cenc {
            entry.extend_from_slice(&self.next_iv.to_be_bytes());
            self.next_iv = self.next_iv.wrapping_add(1);
        }
        if structure.0 == Structure::Unknown {
            return;
        }
        let mut parts = structure.0.split(data);
        if parts.is_empty() || u16::try_from(parts.len()).is_err() {
            let encrypted = to_u32(data.len());
            parts = vec![Subsample { clear: 0, encrypted }];
        }
        put_u16(entry, u16::try_from(parts.len()).unwrap_or(0));
        for part in parts {
            put_u16(entry, part.clear);
            put_u32(entry, part.encrypted);
        }
    }

    /// Returns the size of the vector of each sample.
    pub(in crate::file) fn iv_len(&self, structure: EntryStructure) -> usize {
        self.encryption.key_use(structure).iv_len.into()
    }

    /// Encrypts a sample, whose description comes from [`describe`](Self::describe).
    pub(in crate::file) fn encrypt(&self, structure: EntryStructure, auxiliary: &[u8], data: &mut [u8]) -> Option<()> {
        let key = self.encryption.key_use(structure);
        let (iv, subsamples) = parse_auxiliary(&key, auxiliary)?;
        apply(
            self.cipher.as_ref(),
            Direction::Encrypt,
            self.encryption.scheme,
            key.pattern,
            iv,
            &subsamples,
            data,
        )
    }

    /// Returns the type of an encrypted entry, and the `sinf` at its end.
    pub(in crate::file) fn entry_parts(&self, entry: &SampleEntry, handler: FourCc) -> (FourCc, Vec<u8>) {
        let encrypted = match entry.kind() {
            MediaKind::Video => *b"encv",
            MediaKind::Audio => *b"enca",
            MediaKind::Text if &handler == b"subt" => *b"encs",
            MediaKind::Text => *b"enct",
            _ => *b"encm",
        };
        let key = self.encryption.key_use(Self::structure(entry));
        let has_pattern = self.encryption.scheme == Scheme::Cbcs;
        let mut bytes = Vec::new();
        put_box(&mut bytes, kind::SINF, |out| {
            put_box(out, kind::FRMA, |out| out.extend_from_slice(&entry.format()));
            put_full_box(out, kind::SCHM, 0, 0, |out| {
                out.extend_from_slice(self.encryption.scheme.as_str().as_bytes());
                put_u32(out, 1 << 16); // Version.
            });
            put_box(out, kind::SCHI, |out| {
                put_full_box(out, kind::TENC, u8::from(has_pattern), 0, |out| {
                    out.push(0);
                    out.push(key.pattern.encrypted << 4 | key.pattern.clear);
                    out.push(1);
                    out.push(key.iv_len);
                    out.extend_from_slice(&key.key_id);
                    if key.iv_len == 0 {
                        out.push(16);
                        out.extend_from_slice(&key.constant_iv);
                    }
                });
            });
        });
        (encrypted, bytes)
    }

    /// Returns the box that tells browsers which key the file needs.
    pub(in crate::file) fn key_box(&self) -> Vec<u8> {
        /// The system of the boxes that only have the IDs of the keys.
        const COMMON_SYSTEM: [u8; 16] = [
            0x10, 0x77, 0xEF, 0xEC, 0xC0, 0xB2, 0x4D, 0x02, 0xAC, 0xE3, 0x3C, 0x1E, 0x52, 0xE2, 0xFB, 0x4B,
        ];
        let mut bytes = Vec::new();
        put_full_box(&mut bytes, kind::PSSH, 1, 0, |out| {
            out.extend_from_slice(&COMMON_SYSTEM);
            let ids = [self.encryption.key_id];
            put_u32(out, to_u32(ids.len()));
            ids.iter().for_each(|id| out.extend_from_slice(id));
            put_u32(out, 0);
        });
        bytes
    }
}
