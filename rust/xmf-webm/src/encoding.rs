//! Tracks whose frames are compressed or encrypted in the file.

use std::io::{Read, Seek};

use crate::ebml::id;
use crate::encryption::{Encryption, ALGORITHM_AES, MODE_COUNTER, SCOPE_FRAMES, TYPE_ENCRYPTION};
use crate::parse::{valid, Element, ParseError, Result, Source};

/// Why the frames of a track cannot be read.
///
/// WebM only allows encryption. Compression is for other Matroska files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum TrackEncoding {
    /// They are compressed, or stored in a way that this crate does not know.
    Compressed,
    /// They are encrypted.
    Encrypted,
}

/// How data is stored in the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Storage {
    /// As it is, without these first bytes, which are always the same. Usually there are none.
    WithoutPrefix(Vec<u8>),
    /// Encrypted as WebM allows it, which can be read with the key.
    Encrypted(Encryption),
    Unreadable(TrackEncoding),
}

impl Default for Storage {
    fn default() -> Self {
        Self::WithoutPrefix(Vec::new())
    }
}

impl Storage {
    /// Returns the bytes to put before the data, if it can be read.
    pub(crate) fn prefix(&self) -> Result<&[u8], TrackEncoding> {
        match self {
            Self::WithoutPrefix(prefix) => Ok(prefix),
            Self::Encrypted(_) => Err(TrackEncoding::Encrypted),
            Self::Unreadable(encoding) => Err(*encoding),
        }
    }

    /// Returns which key is needed, if the frames can be read with it.
    pub(crate) fn encryption(&self) -> Option<&Encryption> {
        match self {
            Self::Encrypted(encryption) => Some(encryption),
            Self::WithoutPrefix(_) | Self::Unreadable(_) => None,
        }
    }

    /// Undoes one more step. The steps come in the order in which the file was made, reversed.
    fn undo(&mut self, step: &Storage) {
        let result = match (&mut *self, step) {
            (Self::Unreadable(_) | Self::Encrypted(_), _) => return,
            (_, Self::Unreadable(encoding)) => Self::Unreadable(*encoding),
            // Only a file that is not WebM has other steps.
            (_, Self::Encrypted(_)) => Self::Unreadable(TrackEncoding::Encrypted),
            (Self::WithoutPrefix(done), Self::WithoutPrefix(prefix)) => {
                Self::WithoutPrefix([prefix.as_slice(), done].concat())
            }
        };
        *self = result;
    }
}

/// How the frames of a track and its codec private data are stored.
#[derive(Debug, Default)]
pub(crate) struct TrackStorage {
    pub(crate) frames: Storage,
    pub(crate) codec_private: Storage,
}

/// Longest prefix that is accepted. Real ones have a few bytes, and each frame gets it.
const MAX_PREFIX_LEN: u64 = 256;

/// Longest list of steps that is accepted. Real files have one, or two.
const MAX_STEPS: usize = 8;

const SCOPE_CODEC_PRIVATE: u64 = 2;

struct Step {
    order: u64,
    scope: u64,
    storage: Storage,
}

/// Reads a `ContentEncodings` element. If it is damaged, nothing tells how the frames are stored: they are not readable.
pub(crate) fn read_storage<R: Read + Seek>(source: &mut Source<R>, parent: Element) -> Result<TrackStorage> {
    let unknown = || Storage::Unreadable(TrackEncoding::Compressed);
    let Some(mut steps) = valid(read_steps(source, parent))? else {
        return Ok(TrackStorage {
            frames: unknown(),
            codec_private: unknown(),
        });
    };
    if let [Step {
        scope: SCOPE_FRAMES,
        storage: storage @ Storage::Encrypted(_),
        ..
    }] = steps.as_slice()
    {
        return Ok(TrackStorage {
            frames: storage.clone(),
            ..TrackStorage::default()
        });
    }
    // The last step of the writer is the first one to undo.
    steps.sort_by_key(|step| std::cmp::Reverse(step.order));
    let mut storage = TrackStorage::default();
    for step in &steps {
        if step.scope & SCOPE_FRAMES != 0 {
            storage.frames.undo(&step.storage);
        }
        if step.scope & SCOPE_CODEC_PRIVATE != 0 {
            storage.codec_private.undo(&step.storage);
        }
    }
    Ok(storage)
}

fn read_steps<R: Read + Seek>(source: &mut Source<R>, parent: Element) -> Result<Vec<Step>> {
    let mut steps = Vec::new();
    let mut position = parent.start;
    while position < parent.end {
        let element = source.child(position, parent.end)?;
        if element.id == id::CONTENT_ENCODING {
            if steps.len() == MAX_STEPS {
                return Err(ParseError::invalid(position, "a track has too many encodings"));
            }
            steps.push(read_step(source, element)?);
        }
        position = element.end;
    }
    Ok(steps)
}

fn read_step<R: Read + Seek>(source: &mut Source<R>, parent: Element) -> Result<Step> {
    const TYPE_COMPRESSION: u64 = 0;

    let mut order = 0;
    let mut scope = SCOPE_FRAMES;
    let mut kind = TYPE_COMPRESSION;
    let mut prefix = None;
    let mut encryption = None;
    let mut position = parent.start;
    while position < parent.end {
        let element = source.child(position, parent.end)?;
        match element.id {
            id::CONTENT_ENCODING_ORDER => order = source.uint(element)?,
            id::CONTENT_ENCODING_SCOPE => scope = source.uint(element)?,
            id::CONTENT_ENCODING_TYPE => kind = source.uint(element)?,
            id::CONTENT_COMPRESSION => prefix = read_stripped_prefix(source, element)?,
            id::CONTENT_ENCRYPTION => encryption = read_encryption(source, element)?,
            _ => {}
        }
        position = element.end;
    }
    let storage = match (kind, prefix) {
        (TYPE_COMPRESSION, Some(prefix)) => Storage::WithoutPrefix(prefix),
        (TYPE_ENCRYPTION, _) => encryption.map_or(Storage::Unreadable(TrackEncoding::Encrypted), Storage::Encrypted),
        _ => Storage::Unreadable(TrackEncoding::Compressed),
    };
    Ok(Step { order, scope, storage })
}

/// Returns the ID of the key, or `None` if this is not the encryption of WebM.
fn read_encryption<R: Read + Seek>(source: &mut Source<R>, parent: Element) -> Result<Option<Encryption>> {
    let mut algorithm = 0;
    let mut mode = MODE_COUNTER;
    let mut encryption = Encryption::new([]);
    let mut position = parent.start;
    while position < parent.end {
        let element = source.child(position, parent.end)?;
        match element.id {
            id::CONTENT_ENC_ALGO => algorithm = source.uint(element)?,
            id::CONTENT_ENC_KEY_ID => encryption.key_id = source.bytes(element)?,
            id::CONTENT_ENC_AES_SETTINGS => mode = read_cipher_mode(source, element)?,
            _ => {}
        }
        position = element.end;
    }
    let is_known = algorithm == ALGORITHM_AES && mode == MODE_COUNTER && encryption.validate().is_ok();
    Ok(is_known.then_some(encryption))
}

fn read_cipher_mode<R: Read + Seek>(source: &mut Source<R>, parent: Element) -> Result<u64> {
    let mut mode = MODE_COUNTER;
    let mut position = parent.start;
    while position < parent.end {
        let element = source.child(position, parent.end)?;
        if element.id == id::AES_SETTINGS_CIPHER_MODE {
            mode = source.uint(element)?;
        }
        position = element.end;
    }
    Ok(mode)
}

/// Returns the bytes that were removed from the start of the frames, or `None` if they are really compressed.
fn read_stripped_prefix<R: Read + Seek>(source: &mut Source<R>, parent: Element) -> Result<Option<Vec<u8>>> {
    const HEADER_STRIPPING: u64 = 3;

    let mut algorithm = 0;
    let mut prefix = Vec::new();
    let mut position = parent.start;
    while position < parent.end {
        let element = source.child(position, parent.end)?;
        match element.id {
            id::CONTENT_COMP_ALGO => algorithm = source.uint(element)?,
            id::CONTENT_COMP_SETTINGS if element.len() > MAX_PREFIX_LEN => {
                return Err(ParseError::invalid(
                    position,
                    "the settings of a compression are too long",
                ));
            }
            id::CONTENT_COMP_SETTINGS => prefix = source.bytes(element)?,
            _ => {}
        }
        position = element.end;
    }
    Ok((algorithm == HEADER_STRIPPING).then_some(prefix))
}
