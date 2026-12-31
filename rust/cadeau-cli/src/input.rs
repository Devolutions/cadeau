//! Opens recordings.

use std::fs::File;
use std::path::Path;

use xmf_media::{Container, Error};

use crate::failure::Failure;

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
