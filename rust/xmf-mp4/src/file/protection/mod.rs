//! Encrypted tracks, as ISO/IEC 23001-7 describes them. The keys come from the application.

mod encrypt;
mod keys;
mod modes;
mod parts;

pub use encrypt::Encryption;
pub(super) use encrypt::{EntryStructure, NewProtection};
pub(super) use keys::{DecryptError, Keys, TrackKeys};
pub use modes::BlockCipher;
use modes::{Pattern, BLOCK_LEN};

use super::entry::is_encrypted_format;
use crate::boxes::{boxes, kind, FourCc, BOX_HEADER_LEN};

/// Number that tells which key an encrypted packet needs. It is in the file, where anyone can read it.
pub type KeyId = [u8; 16];

/// How the packets of a track are encrypted. All the schemes use AES-128.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Scheme {
    /// Counter mode, for everything except what a reader needs to find the frames. Most players have it.
    Cenc,
    /// Counter mode, for some blocks only.
    Cens,
    /// Chained blocks.
    Cbc1,
    /// Chained blocks, for one block out of ten of a video. This is the scheme of Apple, and most players have it too.
    Cbcs,
}

impl Scheme {
    const ALL: [Self; 4] = [Self::Cenc, Self::Cens, Self::Cbc1, Self::Cbcs];

    /// Returns the name that a file has for it, such as `cenc`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cenc => "cenc",
            Self::Cens => "cens",
            Self::Cbc1 => "cbc1",
            Self::Cbcs => "cbcs",
        }
    }

    fn from_type(kind: &[u8]) -> Option<Self> {
        Self::ALL.into_iter().find(|scheme| scheme.as_str().as_bytes() == kind)
    }
}

/// How the packets that have a [`SampleEntry`](super::SampleEntry) are encrypted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Protection {
    /// Scheme, which decides how blocks are encrypted.
    pub scheme: Scheme,
    /// The key of the packets. Some can have others: see [`Reader::key_ids`](super::Reader::key_ids).
    pub key_id: KeyId,
}

/// What decrypts some samples: the content of a `tenc`, or of the description of a group.
#[derive(Debug, Clone, PartialEq, Eq)]
struct KeyUse {
    is_encrypted: bool,
    key_id: KeyId,
    /// Size of the vector that each sample has: 0, 8 or 16.
    iv_len: u8,
    /// Vector of the samples that do not have one.
    constant_iv: [u8; BLOCK_LEN],
    pattern: Pattern,
}

impl KeyUse {
    /// Reads what comes after the version, or `None` if it is not valid.
    fn parse(content: &[u8]) -> Option<Self> {
        let &[_, pattern, is_encrypted, iv_len] = content.get(..4)? else {
            return None;
        };
        let key_id = content.get(4..20)?.try_into().ok()?;
        let mut constant_iv = [0; BLOCK_LEN];
        match (is_encrypted, iv_len) {
            (1, 0) => {
                let len = usize::from(*content.get(20)?);
                let iv = content.get(21..)?.get(..len).filter(|_| matches!(len, 8 | 16))?;
                constant_iv[..len].copy_from_slice(iv);
            }
            (1, 8 | 16) | (0, _) => {}
            _ => return None,
        }
        Some(Self {
            is_encrypted: is_encrypted == 1,
            key_id,
            iv_len,
            constant_iv,
            pattern: Pattern {
                encrypted: pattern >> 4,
                clear: pattern & 0xF,
            },
        })
    }
}

/// How the samples of an entry are encrypted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct EntryKey {
    scheme: Scheme,
    /// The key of the samples that are in no group.
    usual: KeyUse,
}

impl EntryKey {
    /// Reads the content of an `sinf`. Returns `None` if this crate does not know how the samples are encrypted.
    pub(super) fn parse(protection: &[u8]) -> Option<Self> {
        // Without a real type of samples, the entry of the decrypted ones cannot be written.
        let format = find(protection, kind::FRMA)?.get(..4)?.try_into().ok()?;
        if is_encrypted_format(format) || format == [0; 4] {
            return None;
        }
        let scheme = find(protection, kind::SCHM)?.get(4..8)?;
        let scheme = Scheme::from_type(scheme)?;
        let settings = find(find(protection, kind::SCHI)?, kind::TENC)?;
        let (version, content) = (settings.first()?, settings.get(4..)?);
        let mut usual = KeyUse::parse(content)?;
        if *version == 0 {
            usual.pattern = Pattern::default();
        }
        Some(Self { scheme, usual })
    }

    /// Returns the size of the vector of each sample.
    pub(super) fn iv_len(&self) -> u8 {
        self.usual.iv_len
    }

    pub(super) fn protection(&self) -> Protection {
        Protection {
            scheme: self.scheme,
            key_id: self.usual.key_id,
        }
    }
}

/// Returns the content of the first box of a type.
fn find(content: &[u8], kind: FourCc) -> Option<&[u8]> {
    let mut children = boxes(content).filter(|(other, _)| *other == kind);
    children.next().map(|(_, content)| &content[BOX_HEADER_LEN..])
}
