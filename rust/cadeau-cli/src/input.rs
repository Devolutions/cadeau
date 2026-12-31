//! Opens recordings.

use std::fs::File;
use std::path::Path;

use xmf_media::{Container, Error, Preview};
use xmf_webm::Reader;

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

/// Fails if the file is Matroska. Without this, its tracks that WebM cannot have would be lost without telling it.
pub(crate) fn check_not_matroska(path: &Path, action: &str) -> Result<(), Failure> {
    let (file, container) = open(path)?;
    if container != Container::WebM {
        return Ok(());
    }
    let reader = Reader::new(file).map_err(|error| Failure::read(path, &error))?;
    if reader.is_matroska() {
        return Err(Failure::Work(format!(
            "{} cannot be {action}: it is a Matroska file, so use \"cadeau remux\" before to make a .webm file",
            quoted(path)
        )));
    }
    Ok(())
}

fn not_webm(path: &Path, action: &str) -> Failure {
    Failure::Work(format!("{} cannot be {action}: it is not a WebM file", quoted(path)))
}
