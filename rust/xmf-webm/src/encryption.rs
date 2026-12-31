//! Encryption of the frames, as <https://www.webmproject.org/docs/webm-encryption/> describes it.
//!
//! The cipher comes from the caller, so that this crate needs no other one.

use std::fmt;

use crate::ebml::{id, put_bytes, put_master, put_uint};
use crate::header::{CodecId, Track, TrackNumber};
use crate::parse::{ParseError, Result};
use crate::{av1, opus, MuxError, Vp9Config};

/// Longest key ID that players accept.
const MAX_KEY_ID_LEN: usize = 512;

/// Flags of the first byte of a frame.
const IS_ENCRYPTED: u8 = 1;
const HAS_PARTITIONS: u8 = 2;

pub(crate) const IV_LEN: usize = 8;

/// What is before each encrypted frame.
const FRAME_HEADER_LEN: usize = 1 + IV_LEN;

/// How many partitions the muxer makes of a text. See [`put_text_partitions`].
const TEXT_PARTITIONS: u8 = b'\n';

/// Most bytes that encryption adds to a frame.
pub(crate) const MAX_OVERHEAD: usize = FRAME_HEADER_LEN + 1 + 4 * TEXT_PARTITIONS as usize;

/// How the frames of a track are encrypted: with AES-128 in counter mode.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct Encryption {
    /// Tells which key it is, from 1 to 512 bytes. It is in the file, where anyone can read it.
    pub key_id: Vec<u8>,
}

impl Encryption {
    /// Describes frames that are encrypted with the key that has this ID.
    #[must_use]
    pub fn new(key_id: impl Into<Vec<u8>>) -> Self {
        Self { key_id: key_id.into() }
    }

    pub(crate) fn validate(&self) -> Result<(), MuxError> {
        if (1..=MAX_KEY_ID_LEN).contains(&self.key_id.len()) {
            Ok(())
        } else {
            Err(MuxError::InvalidHeader("the ID of a key is empty or too long"))
        }
    }

    pub(crate) fn write(&self, out: &mut Vec<u8>) {
        put_master(out, id::CONTENT_ENCODINGS, |out| {
            put_master(out, id::CONTENT_ENCODING, |out| {
                put_uint(out, id::CONTENT_ENCODING_ORDER, 0);
                put_uint(out, id::CONTENT_ENCODING_SCOPE, SCOPE_FRAMES);
                put_uint(out, id::CONTENT_ENCODING_TYPE, TYPE_ENCRYPTION);
                put_master(out, id::CONTENT_ENCRYPTION, |out| {
                    put_uint(out, id::CONTENT_ENC_ALGO, ALGORITHM_AES);
                    put_bytes(out, id::CONTENT_ENC_KEY_ID, &self.key_id);
                    put_master(out, id::CONTENT_ENC_AES_SETTINGS, |out| {
                        put_uint(out, id::AES_SETTINGS_CIPHER_MODE, MODE_COUNTER);
                    });
                });
            });
        });
    }
}

pub(crate) const SCOPE_FRAMES: u64 = 1;
pub(crate) const TYPE_ENCRYPTION: u64 = 1;
pub(crate) const ALGORITHM_AES: u64 = 5;
pub(crate) const MODE_COUNTER: u64 = 1;

/// AES-128 in counter mode, with a key that the implementation holds.
///
/// Encrypting and decrypting are the same operation.
pub trait FrameCipher {
    /// Encrypts or decrypts `data`. The first counter block is `iv`, followed by 8 zero bytes.
    fn apply(&mut self, iv: [u8; 8], data: &mut [u8]);
}

/// Cipher whose key is never shown.
pub(crate) struct Cipher(Box<dyn FrameCipher + Send + Sync>);

impl Cipher {
    pub(crate) fn new(cipher: impl FrameCipher + Send + Sync + 'static) -> Self {
        Self(Box::new(cipher))
    }
}

impl fmt::Debug for Cipher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Cipher")
    }
}

/// What a muxer does with the frames of the encrypted tracks.
#[derive(Debug)]
pub(crate) enum Protection {
    /// Refuses them: writing them as they are would show what must be hidden.
    Missing,
    Encrypt {
        cipher: Cipher,
        next_iv: u64,
    },
    /// Writes them as they are, because they come from an encrypted file.
    Copy,
}

impl Protection {
    /// Returns what to store for a frame, or `None` for the frame itself.
    ///
    /// FFmpeg, and Chromium with it, look into the frames before they are decrypted, and drop what does not look right. The
    /// sound and the texts are written so that it does.
    pub(crate) fn encrypt(&mut self, track: &Track, frame: &[u8]) -> Option<Vec<u8>> {
        let Self::Encrypt { cipher, next_iv } = self else {
            return None;
        };
        // The flags are taken for the start of an Opus packet with two frames of the same size.
        let needs_even_size = track.codec_id == CodecId::Opus && opus::has_one_stream(track.codec_private.as_deref());
        let even = Some(frame)
            .filter(|frame| needs_even_size && frame.len() % 2 == 1)
            .and_then(opus::lengthen);
        let frame = even.as_deref().unwrap_or(frame);
        let is_text = matches!(track.codec_id, CodecId::WebVtt(_));
        if is_text {
            *next_iv = iv_for_text(*next_iv);
        }
        let iv = next_iv.to_be_bytes();
        // No two frames of the file have the same value.
        *next_iv = next_iv.wrapping_add(1);
        let mut data = Vec::with_capacity(MAX_OVERHEAD + frame.len());
        data.push(if is_text {
            IS_ENCRYPTED | HAS_PARTITIONS
        } else {
            IS_ENCRYPTED
        });
        data.extend_from_slice(&iv);
        if is_text {
            put_text_partitions(&mut data, frame.len());
        }
        let start = data.len();
        data.extend_from_slice(frame);
        cipher.0.apply(iv, &mut data[start..]);
        Some(data)
    }
}

/// Returns the first IV from `iv` on that ends with a line feed, and has no carriage return.
///
/// FFmpeg looks for the first two lines of a WebVTT cue, and drops the rest of the cluster if there is a carriage return alone
/// in them. The IV has the end of the first line, and [`put_text_partitions`] that of the second one.
fn iv_for_text(iv: u64) -> u64 {
    let last = u64::from(b'\n');
    let mut iv = if iv & 0xFF > last {
        (iv | 0xFF).wrapping_add(1)
    } else {
        iv
    };
    iv = iv & !0xFF | last;
    for shift in (8..64).step_by(8) {
        if iv >> shift & 0xFF == u64::from(b'\r') {
            // The other bytes stay as they are, so that files with the same key do not get the same IV.
            iv += 1 << shift;
        }
    }
    iv
}

/// Writes the partitions of a text that is encrypted as a whole.
///
/// Their number is the end of a line. All of them are empty but one, which is the text.
fn put_text_partitions(out: &mut Vec<u8>, len: usize) {
    out.push(TEXT_PARTITIONS);
    // The parts are clear and encrypted in turn, and the first one is clear.
    out.resize(out.len() + 4 * (usize::from(TEXT_PARTITIONS) - 1), 0);
    // The muxer refuses frames whose size needs more bytes.
    let [.., a, b, c, d] = (len as u64).to_be_bytes();
    out.extend([a, b, c, d]);
}

/// Returns the IV and the encrypted text of what the muxer stores for a text, or `None` if something else in it is not as usual.
pub(crate) fn split_stored_text(data: &[u8]) -> Option<(&[u8], &[u8])> {
    let rest = data.strip_prefix(&[IS_ENCRYPTED | HAS_PARTITIONS])?;
    let iv = rest.get(..IV_LEN)?;
    let text = data.get(MAX_OVERHEAD..)?;
    let mut partitions = Vec::with_capacity(MAX_OVERHEAD - FRAME_HEADER_LEN);
    put_text_partitions(&mut partitions, text.len());
    (data[FRAME_HEADER_LEN..MAX_OVERHEAD] == partitions).then_some((iv, text))
}

/// Writes what the muxer stores for a text, from its IV followed by the encrypted text.
pub(crate) fn put_stored_text(out: &mut Vec<u8>, iv_and_text: &[u8]) {
    let (iv, text) = iv_and_text.split_at(IV_LEN.min(iv_and_text.len()));
    out.push(IS_ENCRYPTED | HAS_PARTITIONS);
    out.extend_from_slice(iv);
    put_text_partitions(out, text.len());
    out.extend_from_slice(text);
}

/// Whether a frame can be one of an encrypted track, which starts with flags, then with an IV if it is encrypted.
///
/// No frame of VP8, VP9 or AV1 that is not encrypted starts like this.
pub(crate) fn has_frame_header(data: &[u8]) -> bool {
    const KNOWN_FLAGS: u8 = 3;

    let is_long_enough = |flags: u8| flags & IS_ENCRYPTED == 0 || data.len() >= FRAME_HEADER_LEN;
    data.first()
        .is_some_and(|flags| flags & !KNOWN_FLAGS == 0 && is_long_enough(*flags))
}

/// Keys to read a file with.
#[derive(Debug, Default)]
pub(crate) struct Keys(Vec<Key>);

#[derive(Debug)]
struct Key {
    id: Vec<u8>,
    cipher: Cipher,
    state: KeyState,
}

/// Counter mode always gives a result, but the start of a key frame of a video tells whether it is the right one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeyState {
    Unknown,
    Right,
    Wrong,
}

/// Frame that was just read.
#[derive(Debug, Clone, Copy)]
pub(crate) struct EncryptedFrame<'a> {
    pub(crate) track: TrackNumber,
    pub(crate) codec: &'a CodecId,
    pub(crate) is_keyframe: bool,
    /// Where it is in the file.
    pub(crate) offset: u64,
}

impl Keys {
    /// Adds a key, or replaces the one that has the same ID.
    pub(crate) fn add(&mut self, id: &[u8], cipher: Cipher) {
        self.0.retain(|key| key.id != id);
        self.0.push(Key {
            id: id.to_vec(),
            cipher,
            state: KeyState::Unknown,
        });
    }

    pub(crate) fn has(&self, encryption: &Encryption) -> bool {
        self.0.iter().any(|key| key.id == encryption.key_id)
    }

    /// Whether a key frame showed that this key is the right one.
    pub(crate) fn is_checked(&self, encryption: &Encryption) -> bool {
        let mut keys = self.0.iter();
        keys.any(|key| key.id == encryption.key_id && key.state == KeyState::Right)
    }

    /// Replaces what the file has for a frame with the frame itself. Does nothing without the key.
    pub(crate) fn decrypt(
        &mut self,
        encryption: &Encryption,
        frame: EncryptedFrame<'_>,
        data: &mut Vec<u8>,
    ) -> Result<()> {
        let Some(key) = self.0.iter_mut().find(|key| key.id == encryption.key_id) else {
            return Ok(());
        };
        let is_encrypted = decrypt(&mut key.cipher, data)
            .ok_or_else(|| ParseError::invalid(frame.offset, "the header of an encrypted frame is damaged"))?;
        if !is_encrypted {
            return Ok(());
        }
        if key.state != KeyState::Right && frame.is_keyframe {
            match is_keyframe_of(frame.codec, data) {
                Some(true) => key.state = KeyState::Right,
                Some(false) => key.state = KeyState::Wrong,
                None => {}
            }
        }
        if key.state == KeyState::Wrong {
            return Err(ParseError::WrongKey { track: frame.track });
        }
        Ok(())
    }
}

/// Returns whether the frame was encrypted, or `None` if its header is damaged.
fn decrypt(cipher: &mut Cipher, data: &mut Vec<u8>) -> Option<bool> {
    let flags = *data.first()?;
    if flags & IS_ENCRYPTED == 0 {
        data.drain(..1);
        return Some(false);
    }
    let iv = data.get(1..FRAME_HEADER_LEN)?.try_into().ok()?;
    if flags & HAS_PARTITIONS == 0 {
        data.drain(..FRAME_HEADER_LEN);
        cipher.0.apply(iv, data);
        return Some(true);
    }

    let count = usize::from(*data.get(FRAME_HEADER_LEN)?);
    let table = FRAME_HEADER_LEN + 1;
    let end = table + 4 * count;
    let offsets = data.get(table..end)?.chunks_exact(4);
    let offsets = offsets.map(|offset| offset.iter().fold(0, |value, byte| value << 8 | usize::from(*byte)));
    let mut offsets: Vec<usize> = offsets.collect();
    data.drain(..end);
    offsets.push(data.len());
    if offsets.windows(2).any(|pair| pair[0] > pair[1]) {
        return None;
    }
    // The first part is clear, the second one is encrypted, and so on. The encrypted parts are one stream.
    let parts = || offsets.windows(2).step_by(2).map(|pair| pair[0]..pair[1]);
    let mut stream = Vec::with_capacity(data.len());
    for part in parts() {
        stream.extend_from_slice(&data[part]);
    }
    cipher.0.apply(iv, &mut stream);
    let mut rest = stream.as_slice();
    for part in parts() {
        let (start, end) = rest.split_at(part.len());
        data[part].copy_from_slice(start);
        rest = end;
    }
    Some(true)
}

/// Returns whether `data` is a key frame, or `None` for a codec whose frames do not tell it.
fn is_keyframe_of(codec: &CodecId, data: &[u8]) -> Option<bool> {
    const VP8_START_CODE: [u8; 3] = [0x9D, 0x01, 0x2A];

    match codec {
        CodecId::Vp8 => Some(data.first().is_some_and(|byte| byte & 1 == 0) && data.get(3..6) == Some(&VP8_START_CODE)),
        CodecId::Vp9 => Some(Vp9Config::from_packet(data).is_some()),
        CodecId::Av1 => Some(av1::block_data(data).is_some_and(|block| block.is_keyframe)),
        _ => None,
    }
}
