//! How a command ends.

use std::path::Path;
use std::{error, fmt, io};

use xmf_webm::RemuxError;

use crate::text::{clean, quoted};

/// How a command that did its work ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    Done,
    /// It is done, but a part of the input is damaged.
    Damaged,
}

/// Why a command did not do its work. The message has one line.
#[derive(Debug)]
pub(crate) enum Failure {
    /// The command line is wrong.
    Usage(String),
    /// Something failed.
    Work(String),
    /// The results cannot be printed.
    Stdout(io::Error),
}

impl Failure {
    /// `command` is the one whose help tells more.
    pub(crate) fn usage(command: Option<&str>, message: &str) -> Self {
        let command = command.map(|command| format!("{command} ")).unwrap_or_default();
        Self::Usage(format!("{message} (see \"cadeau {command}--help\")"))
    }

    pub(crate) fn read(path: &Path, error: &(dyn error::Error + 'static)) -> Self {
        Self::Work(format!("cannot read {}: {}", quoted(path), causes(error)))
    }

    pub(crate) fn write(path: &Path, error: &(dyn error::Error + 'static)) -> Self {
        Self::Work(format!("cannot write {}: {}", quoted(path), causes(error)))
    }

    /// Error of a function of `xmf-webm` that copies `input` to `output`, which was just created.
    pub(crate) fn copy(input: &Path, output: &Path, error: &RemuxError) -> Self {
        match error {
            RemuxError::Open(error) => Self::read(input, error),
            RemuxError::Parse(error) => Self::read(input, error),
            RemuxError::Mux(error) => Self::write(output, error),
            error => Self::Work(format!("cannot copy {}: {}", quoted(input), causes(error))),
        }
    }

    pub(crate) fn exit_code(&self) -> u8 {
        match self {
            Self::Usage(_) => 2,
            Self::Work(_) | Self::Stdout(_) => 1,
        }
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usage(message) | Self::Work(message) => f.write_str(message),
            Self::Stdout(error) => write!(f, "cannot print the results: {}", causes(error)),
        }
    }
}

/// Returns the message of an error and of its causes.
fn causes(error: &(dyn error::Error + 'static)) -> String {
    let messages = std::iter::successors(Some(error), |error| error.source());
    // The messages of the system can have several lines.
    let messages = messages.map(|error| clean(error.to_string().trim_end()));
    messages.collect::<Vec<_>>().join(": ")
}
