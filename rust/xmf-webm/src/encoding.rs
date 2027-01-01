//! Tracks whose frames are compressed or encrypted in the file.

use std::fmt;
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
    /// They are compressed, or stored in a way that this crate does not know. A [`ZlibDecoder`] allows to read the most usual one.
    Compressed,
    /// They are encrypted.
    Encrypted,
}

/// Decompresses data in the zlib format.
pub trait ZlibDecoder {
    /// Returns the content of `data`, or `None` if it is damaged or if there are more than `max_len` bytes.
    ///
    /// The content can be 1000 times larger than the data, so this must stop at the limit.
    fn decompress(&self, data: &[u8], max_len: usize) -> Option<Vec<u8>>;
}

/// Largest content of a compressed frame. A picture without compression has this size in 8K with 16 bits per color.
const MAX_CONTENT_LEN: usize = 256 * 1024 * 1024;

/// Same for codec private data, which usually has a few hundred bytes. It is kept for each track.
const MAX_PRIVATE_LEN: usize = 1024 * 1024;

/// Decoder that the caller gave.
pub(crate) struct Zlib(Box<dyn ZlibDecoder + Send + Sync>);

impl Zlib {
    pub(crate) fn new(decoder: impl ZlibDecoder + Send + Sync + 'static) -> Self {
        Self(Box::new(decoder))
    }

    pub(crate) fn decompress_frame(&self, data: &[u8]) -> Option<Vec<u8>> {
        self.0.decompress(data, MAX_CONTENT_LEN)
    }

    pub(crate) fn decompress_private(&self, data: &[u8]) -> Option<Vec<u8>> {
        self.0.decompress(data, MAX_PRIVATE_LEN)
    }
}

impl fmt::Debug for Zlib {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Zlib")
    }
}

/// How data is stored in the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Storage {
    /// As it is, without these first bytes, which are always the same. Usually there are none.
    WithoutPrefix(Vec<u8>),
    /// Encrypted as WebM allows it, which can be read with the key.
    Encrypted(Encryption),
    /// Compressed with zlib, which can be read with a [`ZlibDecoder`].
    Zlib {
        /// Whether the frames are compressed.
        are_frames: bool,
        /// The codec private data, if it is compressed too.
        codec_private: Option<Vec<u8>>,
    },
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
            Self::Zlib { .. } => Err(TrackEncoding::Compressed),
            Self::Unreadable(encoding) => Err(*encoding),
        }
    }

    /// Returns which key is needed, if the frames can be read with it.
    pub(crate) fn encryption(&self) -> Option<&Encryption> {
        match self {
            Self::Encrypted(encryption) => Some(encryption),
            Self::WithoutPrefix(_) | Self::Zlib { .. } | Self::Unreadable(_) => None,
        }
    }

    /// Moves codec private data that is compressed here, since the frames cannot be decoded without it.
    pub(crate) fn add_compressed_private(&mut self, data: Vec<u8>) {
        let are_frames = matches!(self, Self::Zlib { are_frames: true, .. });
        *self = if are_frames || *self == Self::default() {
            Self::Zlib {
                are_frames,
                codec_private: Some(data),
            }
        } else {
            Self::Unreadable(self.prefix().err().unwrap_or(TrackEncoding::Compressed))
        };
    }

    /// Undoes one more step. The steps come in the order in which the file was made, reversed.
    fn undo(&mut self, step: &Storage) {
        let result = match (&mut *self, step) {
            (Self::Unreadable(_) | Self::Encrypted(_), _) => return,
            (_, Self::Unreadable(encoding)) => Self::Unreadable(*encoding),
            // Only a file that is not WebM has other steps.
            (_, Self::Encrypted(_)) => Self::Unreadable(TrackEncoding::Encrypted),
            (Self::WithoutPrefix(done), Self::Zlib { .. }) if done.is_empty() => step.clone(),
            // No known program compresses twice.
            (Self::Zlib { .. }, _) | (_, Self::Zlib { .. }) => Self::Unreadable(TrackEncoding::Compressed),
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

impl TrackStorage {
    /// Returns whether something is compressed, or stored in a way that is not known. This is not the case of the encryption of WebM.
    pub(crate) fn is_unreadable(&self) -> bool {
        [&self.frames, &self.codec_private]
            .iter()
            .any(|storage| matches!(storage, Storage::Zlib { .. } | Storage::Unreadable(_)))
    }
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
    let mut compression = Storage::Unreadable(TrackEncoding::Compressed);
    let mut encryption = None;
    let mut position = parent.start;
    while position < parent.end {
        let element = source.child(position, parent.end)?;
        match element.id {
            id::CONTENT_ENCODING_ORDER => order = source.uint(element)?,
            id::CONTENT_ENCODING_SCOPE => scope = source.uint(element)?,
            id::CONTENT_ENCODING_TYPE => kind = source.uint(element)?,
            id::CONTENT_COMPRESSION => compression = read_compression(source, element)?,
            id::CONTENT_ENCRYPTION => encryption = read_encryption(source, element)?,
            _ => {}
        }
        position = element.end;
    }
    let storage = match kind {
        TYPE_COMPRESSION => compression,
        TYPE_ENCRYPTION => encryption.map_or(Storage::Unreadable(TrackEncoding::Encrypted), Storage::Encrypted),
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

fn read_compression<R: Read + Seek>(source: &mut Source<R>, parent: Element) -> Result<Storage> {
    const ZLIB: u64 = 0;
    const HEADER_STRIPPING: u64 = 3;

    let mut algorithm = ZLIB;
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
    Ok(match algorithm {
        ZLIB => Storage::Zlib {
            are_frames: true,
            codec_private: None,
        },
        HEADER_STRIPPING => Storage::WithoutPrefix(prefix),
        _ => Storage::Unreadable(TrackEncoding::Compressed),
    })
}
