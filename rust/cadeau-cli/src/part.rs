//! What the commands that copy a part of a recording have in common.

use std::path::Path;

use xmf_media::Container;
use xmf_mp4::file::{FileError, WriteError};

use crate::failure::Failure;
use crate::input;
use crate::text::quoted;

/// What a new file has of a recording, in nanoseconds.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Part {
    pub(crate) start_ns: u64,
    pub(crate) end_ns: u64,
}

impl From<xmf_webm::Part> for Part {
    fn from(part: xmf_webm::Part) -> Self {
        Self {
            start_ns: part.start_ns,
            end_ns: part.end_ns,
        }
    }
}

impl From<xmf_mp4::file::Part> for Part {
    fn from(part: xmf_mp4::file::Part) -> Self {
        Self {
            start_ns: part.start_ns,
            end_ns: part.end_ns,
        }
    }
}

/// Returns the format of a file. On Windows, copies need a file that nothing else has open for writing, so this closes it.
pub(crate) fn container(path: &Path) -> Result<Container, Failure> {
    input::open(path).map(|(_, container)| container)
}

/// Error of a function of `xmf-mp4` that copies `input` to `output`, which was just created.
pub(crate) fn mp4_failure(input: &Path, output: &Path, error: &FileError) -> Failure {
    match error {
        FileError::Open(error) => Failure::read(input, error),
        FileError::Parse(error) => Failure::read(input, error),
        FileError::Write(WriteError::Write(error)) => Failure::write(output, error),
        FileError::Write(error) => Failure::Work(format!("cannot copy {}: {error}", quoted(input))),
        error => Failure::Work(format!("cannot copy {}: {error}", quoted(input))),
    }
}
