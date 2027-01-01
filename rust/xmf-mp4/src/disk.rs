//! Opens the files of the functions that take paths, so that no output is one of the inputs.

use std::fs::File;
use std::io::{self, BufWriter};
use std::path::Path;

pub(crate) struct InputFile {
    pub(crate) file: File,
    pub(crate) id: FileId,
}

/// What tells whether another path leads to the same file. On Windows, creating that file fails anyway while it is open.
pub(crate) struct FileId {
    #[cfg(unix)]
    metadata: std::fs::Metadata,
}

impl InputFile {
    pub(crate) fn open(path: &Path) -> io::Result<Self> {
        let file = open_input(path)?;
        let id = FileId {
            #[cfg(unix)]
            metadata: file.metadata()?,
        };
        Ok(Self { file, id })
    }
}

impl FileId {
    #[cfg_attr(not(unix), allow(clippy::unused_self, clippy::unnecessary_wraps))]
    pub(crate) fn check_is_other(&self, path: &Path) -> io::Result<()> {
        #[cfg(unix)]
        check_is_another_file(&self.metadata, path)?;
        let _ = path;
        Ok(())
    }

    pub(crate) fn create_other(&self, path: &Path) -> io::Result<BufWriter<File>> {
        self.check_is_other(path)?;
        create(path)
    }
}

pub(crate) fn create(path: &Path) -> io::Result<BufWriter<File>> {
    File::create(path).map(BufWriter::new)
}

/// Opens a file so that it cannot be opened for writing until it is closed, whatever path is used.
#[cfg(windows)]
fn open_input(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;

    const FILE_SHARE_READ: u32 = 1;

    File::options().read(true).share_mode(FILE_SHARE_READ).open(path)
}

#[cfg(not(windows))]
fn open_input(path: &Path) -> io::Result<File> {
    File::open(path)
}

/// Fails when `path` leads to the file that has the given metadata, since creating it again would erase it.
#[cfg(unix)]
fn check_is_another_file(metadata: &std::fs::Metadata, path: &Path) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;

    match std::fs::metadata(path) {
        Ok(other) if (other.dev(), other.ino()) == (metadata.dev(), metadata.ino()) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the input and the output are the same file",
        )),
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}
