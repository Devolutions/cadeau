//! Files that are written.

use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};

use wasm_bindgen::JsError;

use super::storage::{FileAccess, FileHandle};

/// File that is written.
#[derive(Debug)]
pub(super) enum Output {
    Memory(Cursor<Vec<u8>>),
    File(FileHandle),
}

impl Output {
    /// Without a file, the bytes stay in memory.
    pub(super) fn new(file: Option<FileAccess>) -> Result<Self, JsError> {
        let Some(file) = file else {
            return Ok(Self::Memory(Cursor::default()));
        };
        let mut handle = FileHandle::from(file);
        // The end of an old file would stay after the new one.
        match handle.seek(SeekFrom::End(0)) {
            Ok(0) => Ok(Self::File(handle)),
            Ok(_) => Err(JsError::new("the output must be empty: call truncate(0) before")),
            Err(error) => Err(JsError::new(&format!("the output cannot be used: {error}"))),
        }
    }

    /// Returns the bytes, or `None` if they are in a file.
    pub(super) fn into_bytes(self) -> Option<Vec<u8>> {
        match self {
            Self::Memory(file) => Some(file.into_inner()),
            Self::File(_) => None,
        }
    }
}

impl Read for Output {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Memory(file) => file.read(buffer),
            Self::File(file) => file.read(buffer),
        }
    }
}

impl Write for Output {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        match self {
            Self::Memory(file) => file.write(data),
            Self::File(file) => file.write(data),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Memory(_) => Ok(()),
            Self::File(file) => file.flush(),
        }
    }
}

impl Seek for Output {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        match self {
            Self::Memory(file) => file.seek(position),
            Self::File(file) => file.seek(position),
        }
    }
}
