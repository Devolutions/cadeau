//! Files and buffers that the recorder and the writer fill.

use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use xmf_stream::{BipBuffer, BufferWriter};

/// Size of the writes to the file, the same as with the C runtime. Other programs can read the file meanwhile.
const FILE_BLOCK: usize = 4096;

/// Where to write a recording.
#[derive(Debug, Clone)]
pub(crate) enum Destination {
    File(PathBuf),
    Buffer(BipBuffer),
}

/// What the recorder writes to.
pub(crate) type Output = xmf_record::Destination<BufWriter<File>, BufferWriter>;

impl Destination {
    /// Creates the file, if any.
    pub(crate) fn open(&self) -> io::Result<Output> {
        Ok(match self {
            Self::File(path) => Output::File(BufWriter::with_capacity(FILE_BLOCK, create(path)?)),
            Self::Buffer(buffer) => Output::Stream(BufferWriter::new(buffer.clone())),
        })
    }
}

/// Creates a file that other programs can read, but not change, while it is open.
pub(crate) fn create(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(windows)]
    {
        const FILE_SHARE_READ: u32 = 1;
        std::os::windows::fs::OpenOptionsExt::share_mode(&mut options, FILE_SHARE_READ);
    }
    options.open(path)
}

/// Returns the date, in nanoseconds since the start of 2001.
pub(crate) fn date_utc_ns() -> Option<i64> {
    const START_OF_2001: i64 = 978_307_200;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
    let seconds = i64::try_from(now.as_secs()).ok()?;
    (seconds - START_OF_2001).checked_mul(1_000_000_000)
}
