//! Reads the keys of encrypted and signed recordings.
//!
//! A key is never an argument, since other users of the computer can see the arguments, and the shell keeps them. No message
//! has a key either.

use std::ffi::OsString;
use std::fmt::Write;
use std::fs::File;
use std::io::{self, IsTerminal, Read};
use std::path::{Path, PathBuf};

use xmf_aes::Aes128;
use xmf_sign::VerifyingKey;
use xmf_webm::{ParseError, Reader, SegmentHeader, Track};

use crate::args::{Args, Opt};
use crate::failure::Failure;
use crate::text::quoted;

pub(crate) const KEY: Opt = Opt::value("--key");
pub(crate) const PUBLIC_KEY: Opt = Opt::value("--public-key");

/// Name that stands for the standard input.
pub(crate) const STDIN: &str = "-";

/// More bytes than this are not a key.
const MAX_FILE_LEN: u64 = 1024;

/// Key of a recording.
#[derive(Debug)]
pub(crate) struct Key {
    cipher: Aes128,
    /// `None` for the standard input.
    path: Option<PathBuf>,
}

impl Key {
    /// Reads the key whose file is the value of an option.
    pub(crate) fn take(args: &mut Args, option: &Opt) -> Result<Option<Self>, Failure> {
        args.take(option.name)
            .map(|value| Self::read(value, option))
            .transpose()
    }

    /// Does the same as [`take`](Self::take) with [`KEY`], for commands that cannot do anything without a key.
    pub(crate) fn take_needed(args: &mut Args) -> Result<Self, Failure> {
        Self::take(args, &KEY)?.ok_or_else(|| args.usage("the key is needed, with \"--key\""))
    }

    fn read(value: OsString, option: &Opt) -> Result<Self, Failure> {
        let (key, path) = read_bytes(value, option)?;
        Ok(Self {
            cipher: Aes128::new(&key),
            path,
        })
    }

    pub(crate) fn cipher(&self) -> Aes128 {
        self.cipher.clone()
    }

    /// Returns the file of the key, which no output can replace.
    pub(crate) fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Gives the key to a reader that was just opened, and fails if it is wrong. Recordings that are not encrypted do not need
    /// it.
    pub(crate) fn unlock(&self, path: &Path, reader: &mut Reader<File>) -> Result<(), Failure> {
        let Some(id) = key_id(path, reader.header())? else {
            return Ok(());
        };
        reader.add_cipher(&id, self.cipher());

        // Only the key frames of a video tell if a key is right.
        let header = reader.header();
        let tracks =
            (0..header.tracks.len()).filter_map(|index| Some((header.track_number(index)?, &header.tracks[index])));
        let is_checked = |track: &Track| track.is_video() && track.encryption.is_some();
        let tracks: Vec<_> = tracks.map(|(number, track)| (number, is_checked(track))).collect();
        if !tracks.iter().any(|(_, is_checked)| *is_checked) {
            return Ok(());
        }
        for (track, is_checked) in &tracks {
            reader.set_track_enabled(*track, *is_checked);
        }
        let mut wrong_key = None;
        loop {
            match reader.next_frame() {
                Ok(Some(packet)) if packet.frame.is_keyframe => break,
                Ok(Some(_)) => {}
                Ok(None) => match wrong_key {
                    Some(error) => return Err(Failure::read(path, &error)),
                    None => break,
                },
                Err(error @ ParseError::Io(_)) => return Err(Failure::read(path, &error)),
                // The first key frame can also be damaged, so the next ones are tried too.
                Err(error @ ParseError::WrongKey { .. }) => wrong_key = Some(error),
                // The commands find the damage themselves.
                Err(_) => {}
            }
        }
        for (track, _) in tracks {
            reader.set_track_enabled(track, true);
        }
        reader.rewind();
        Ok(())
    }
}

/// Reads the public key of signatures. It is not a secret, but comes from a file like the others.
pub(crate) fn take_public_key(args: &mut Args) -> Result<VerifyingKey, Failure> {
    let value = args.take(PUBLIC_KEY.name);
    let value = value.ok_or_else(|| args.usage("the public key is needed, with \"--public-key\""))?;
    let (key, _) = read_bytes(value, &PUBLIC_KEY)?;
    Ok(VerifyingKey::new(&key))
}

/// Reads the bytes of a key, and returns its file. This is `None` for the standard input.
fn read_bytes<const LEN: usize>(value: OsString, option: &Opt) -> Result<([u8; LEN], Option<PathBuf>), Failure> {
    let mut data = Vec::new();
    let (name, path) = if value == STDIN {
        let stdin = io::stdin();
        if stdin.is_terminal() {
            return Err(Failure::Work(
                "the key must come from a file or another program, not from the terminal".to_owned(),
            ));
        }
        let result = stdin.lock().take(MAX_FILE_LEN).read_to_end(&mut data);
        result.map_err(|error| Failure::read(Path::new("the standard input"), &error))?;
        ("the standard input".to_owned(), None)
    } else {
        let path = PathBuf::from(value);
        let result = File::open(&path).and_then(|file| file.take(MAX_FILE_LEN).read_to_end(&mut data));
        result.map_err(|error| {
            // The message must not show it once more.
            if path
                .to_str()
                .is_some_and(|path| parse_hex(path).is_some_and(|key| key.len() == LEN))
            {
                let name = option.name;
                return Failure::Work(format!(
                    "\"{name}\" needs the name of a file that has the key, not the key"
                ));
            }
            Failure::read(&path, &error)
        })?;
        (quoted(&path), Some(path))
    };
    let key = parse(&data).ok_or_else(|| {
        Failure::Work(format!(
            "{name} does not have a key, which is {} hexadecimal digits or {LEN} bytes",
            2 * LEN
        ))
    })?;
    Ok((key, path))
}

/// Returns the ID of the key of a recording, or `None` if it is not encrypted. Recordings with several keys are not supported.
pub(crate) fn key_id(path: &Path, header: &SegmentHeader) -> Result<Option<Vec<u8>>, Failure> {
    let encryptions = header.tracks.iter().filter_map(|track| track.encryption.as_ref());
    let mut ids = encryptions.map(|encryption| &encryption.key_id);
    let first = ids.next();
    if ids.any(|id| Some(id) != first) {
        return Err(several_keys(path));
    }
    Ok(first.cloned())
}

pub(crate) fn several_keys(path: &Path) -> Failure {
    Failure::Work(format!("{} needs several keys, which is not supported", quoted(path)))
}

/// Reads a key that is bytes, or two hexadecimal digits for each of them, with spaces or an end of line around them.
fn parse<const LEN: usize>(data: &[u8]) -> Option<[u8; LEN]> {
    if let Ok(key) = data.try_into() {
        return Some(key);
    }
    let text = std::str::from_utf8(data).ok()?;
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    parse_hex(text.trim())?.try_into().ok()
}

pub(crate) fn parse_hex(text: &str) -> Option<Vec<u8>> {
    let digits = text.chars().map(|digit| digit.to_digit(16));
    let digits = digits
        .map(|digit| digit.and_then(|digit| u8::try_from(digit).ok()))
        .collect::<Option<Vec<_>>>()?;
    let pairs = digits.chunks_exact(2);
    let is_complete = pairs.remainder().is_empty();
    is_complete.then(|| pairs.map(|pair| pair[0] << 4 | pair[1]).collect())
}

pub(crate) fn to_hex(data: &[u8]) -> String {
    data.iter().fold(String::new(), |mut text, byte| {
        // Writing to a string does not fail.
        let _ = write!(text, "{byte:02x}");
        text
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_text_or_bytes() {
        let bytes = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 0xA, 0xB, 0xC, 0xD, 0xE, 0xFF];
        let expected = Some(bytes);
        for text in [
            "000102030405060708090a0b0c0d0eff",
            "000102030405060708090A0B0C0D0EFF\r\n",
            "\u{FEFF} 000102030405060708090a0b0c0d0eff\n\n",
        ] {
            assert_eq!(parse(text.as_bytes()), expected, "{text:?}");
        }
        assert_eq!(parse(&bytes), expected);
        for text in [
            "",
            "000102030405060708090a0b0c0d0e",
            "000102030405060708090a0b0c0d0eff0",
            "000102030405060708090a0b0c0d0effff",
            "000102030405060708090a0b0c0d0efg",
            "00010203 0405060708090a0b0c0d0eff",
            "+0102030405060708090a0b0c0d0e0f00",
        ] {
            assert_eq!(parse::<16>(text.as_bytes()), None, "{text:?}");
        }
        assert_eq!(parse::<16>(&[0xFF; 32]), None);
        assert_eq!(parse(&[0xFF; 32]), Some([0xFF; 32]));
        assert_eq!(parse("0f".repeat(32).as_bytes()), Some([0x0F; 32]));
    }

    #[test]
    fn hexadecimal_digits_are_read_back() {
        assert_eq!(to_hex(&[0, 0x1F, 0xA0]), "001fa0");
        assert_eq!(parse_hex("001fA0"), Some(vec![0, 0x1F, 0xA0]));
        assert_eq!(parse_hex("é"), None);
    }
}
