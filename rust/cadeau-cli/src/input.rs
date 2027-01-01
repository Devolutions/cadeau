//! Opens recordings.

use std::fs::File;
use std::io::{self, Write};
use std::path::Path;

use xmf_media::{Container, Error, Preview};
use xmf_webm::{CodecId, Reader, Track, TrackSettings};

use crate::failure::Failure;
use crate::key::Key;
use crate::text::quoted;

/// Opens a file and tells its format, from its content.
pub(crate) fn open(path: &Path) -> Result<(File, Container), Failure> {
    let mut file = File::open(path).map_err(|error| Failure::read(path, &error))?;
    let container = Container::detect(&mut file).map_err(|error| match error {
        // Its own message adds nothing.
        Error::Read(error) => Failure::read(path, &error),
        error => Failure::read(path, &error),
    })?;
    Ok((file, container))
}

/// Opens a recording to make pictures. A wrong key gives an error with the first one.
pub(crate) fn open_preview(path: &Path, key: Option<&Key>) -> Result<Preview, Failure> {
    let preview = match key {
        Some(key) => Preview::open_with_cipher(path, key.cipher()),
        None => Preview::open(path),
    };
    preview.map_err(|error| Failure::read_with_key(path, &error))
}

/// Fails if the file is MP4. Others can be WebM with a damaged start.
pub(crate) fn check_not_mp4(path: &Path, action: &str) -> Result<(), Failure> {
    let mut file = File::open(path).map_err(|error| Failure::read(path, &error))?;
    match Container::detect(&mut file) {
        Ok(Container::Mp4) => Err(not_webm(path, action)),
        _ => Ok(()),
    }
}

/// Fails if the file is not WebM. `action` is what cannot be done with other files.
pub(crate) fn check_webm(path: &Path, action: &str) -> Result<(), Failure> {
    // On Windows, copies need a file that nothing else has open for writing, so this one is closed.
    match open(path)?.1 {
        Container::WebM => Ok(()),
        _ => Err(not_webm(path, action)),
    }
}

/// Fails if the file is Matroska with sound that WebM files cannot have. The library keeps this sound, so the copy would still be Matroska.
pub(crate) fn check_sound_for_webm(path: &Path) -> Result<(), Failure> {
    let (file, container) = open(path)?;
    if container != Container::WebM {
        return Ok(());
    }
    let reader = Reader::new(file).map_err(|error| Failure::read(path, &error))?;
    let other = reader.header().tracks.iter().find(|track| {
        let is_usual = matches!(track.codec_id, CodecId::Opus | CodecId::Vorbis);
        matches!(track.settings, TrackSettings::Audio(_)) && !is_usual
    });
    let Some(other) = other.filter(|_| reader.is_matroska()) else {
        return Ok(());
    };
    Err(Failure::Work(format!(
        "{} cannot be converted to WebM: it has sound that WebM files cannot have, in {}, so use a name that ends with .mkv",
        quoted(path),
        String::from_utf8_lossy(other.codec_id.as_bytes()).escape_debug()
    )))
}

/// Tells whether a file has a track of signatures. If it cannot be read, the command itself says it.
pub(crate) fn has_signatures(path: &Path) -> bool {
    let reader = File::open(path).ok().and_then(|file| Reader::new(file).ok());
    let last = reader.as_ref().and_then(|reader| reader.header().tracks.last());
    last.is_some_and(Track::is_signatures)
}

/// Says that a copy of a file will not have its signatures. This is for commands that are about to start.
///
/// It is not one of their results, which programs can read, so it goes to the standard error.
pub(crate) fn tell_lost_signatures(path: &Path) {
    if has_signatures(path) {
        // If this fails, there is nobody to tell it to.
        let _ = writeln!(
            io::stderr(),
            "cadeau: note: the copy will not have the signatures of {}, so keep this file to prove what it shows",
            quoted(path)
        );
    }
}

fn not_webm(path: &Path, action: &str) -> Failure {
    Failure::Work(format!("{} cannot be {action}: it is not a WebM file", quoted(path)))
}
