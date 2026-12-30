//! Outputs that record what is written to them.

use std::collections::BTreeMap;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::{fs, process};

/// Random access to a file.
pub(crate) trait Bytes {
    fn len(&self) -> u64;

    fn read(&self, offset: u64, len: u64) -> Vec<u8>;
}

fn to_usize(value: u64) -> usize {
    usize::try_from(value).expect("an offset in memory")
}

impl Bytes for Vec<u8> {
    fn len(&self) -> u64 {
        self.as_slice().len() as u64
    }

    fn read(&self, offset: u64, len: u64) -> Vec<u8> {
        self[to_usize(offset)..to_usize(offset + len)].to_vec()
    }
}

/// Output that can only be written forward, like a socket.
#[derive(Debug, Default)]
pub(crate) struct Pipe {
    pub(crate) bytes: Vec<u8>,
    /// Lengths at which it was flushed.
    pub(crate) flushes: Vec<usize>,
}

impl Write for Pipe {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.bytes.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flushes.push(self.bytes.as_slice().len());
        Ok(())
    }
}

/// Output that remembers each write, to know all the states that the file goes through.
#[derive(Debug, Default)]
pub(crate) struct Journal {
    position: u64,
    len: u64,
    pub(crate) writes: Vec<Step>,
}

/// Bytes written at an offset.
pub(crate) type Step = (u64, Vec<u8>);

impl Journal {
    /// Returns the file after the given writes, in order.
    #[allow(single_use_lifetimes)] // It cannot be elided here in Rust 1.74.
    pub(crate) fn replay<'data>(writes: impl IntoIterator<Item = &'data Step>) -> Vec<u8> {
        let mut file = Vec::new();
        for (offset, bytes) in writes {
            let start = to_usize(*offset);
            let end = start + bytes.as_slice().len();
            if file.as_slice().len() < end {
                file.resize(end, 0);
            }
            file[start..end].copy_from_slice(bytes);
        }
        file
    }
}

impl Write for Journal {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.writes.push((self.position, bytes.to_vec()));
        self.position += bytes.len() as u64;
        self.len = self.len.max(self.position);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Seek for Journal {
    fn seek(&mut self, target: SeekFrom) -> io::Result<u64> {
        self.position = seek(self.position, self.len, target)?;
        Ok(self.position)
    }
}

fn seek(position: u64, len: u64, target: SeekFrom) -> io::Result<u64> {
    let position = match target {
        SeekFrom::Start(offset) => Some(offset),
        SeekFrom::Current(offset) => position.checked_add_signed(offset),
        SeekFrom::End(offset) => len.checked_add_signed(offset),
    };
    position.ok_or_else(|| io::ErrorKind::InvalidInput.into())
}

/// File whose long runs of [`FILLER`](Self::FILLER) take no memory. Only the bytes at its start can be overwritten.
#[derive(Debug, Default, Clone)]
pub(crate) struct Sparse {
    position: u64,
    len: u64,
    /// The bytes that are not filler, by offset.
    extents: BTreeMap<u64, Vec<u8>>,
}

impl Sparse {
    pub(crate) const FILLER: u8 = 0xAB;
    /// Granularity of what is considered as filler.
    const PAGE: [u8; 4096] = [Self::FILLER; 4096];

    pub(crate) fn truncate(&mut self, len: u64) {
        self.len = len;
    }

    /// Adds filler at the end.
    pub(crate) fn skip(&mut self, len: u64) {
        self.len += len;
        self.position = self.len;
    }

    /// Bytes in memory.
    pub(crate) fn stored_len(&self) -> usize {
        self.extents.values().map(|bytes| bytes.as_slice().len()).sum()
    }

    fn copy(&self, offset: u64, buffer: &mut [u8]) {
        buffer.fill(Self::FILLER);
        let end = offset + buffer.len() as u64;
        // Extents have at most the length of a page.
        let first = offset.saturating_sub(Self::PAGE.len() as u64);
        for (start, bytes) in self.extents.range(first..end) {
            for (position, byte) in (*start..).zip(bytes) {
                if (offset..end).contains(&position) {
                    buffer[to_usize(position - offset)] = *byte;
                }
            }
        }
    }
}

impl Bytes for Sparse {
    fn len(&self) -> u64 {
        self.len
    }

    fn read(&self, offset: u64, len: u64) -> Vec<u8> {
        assert!(offset + len <= self.len);
        let mut bytes = vec![0; to_usize(len)];
        self.copy(offset, &mut bytes);
        bytes
    }
}

impl Write for Sparse {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.position < self.len {
            for (position, byte) in (self.position..).zip(bytes) {
                let (start, extent) = self.extents.range_mut(..=position).next_back().expect("an extent");
                extent[to_usize(position - start)] = *byte;
            }
        } else {
            for (number, page) in (0u64..).zip(bytes.chunks(Self::PAGE.len())) {
                if page != &Self::PAGE[..page.len()] {
                    let offset = self.position + number * Self::PAGE.len() as u64;
                    self.extents.insert(offset, page.to_vec());
                }
            }
        }
        self.position += bytes.len() as u64;
        self.len = self.len.max(self.position);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Read for Sparse {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let len = (buffer.len() as u64).min(self.len.saturating_sub(self.position));
        let buffer = &mut buffer[..to_usize(len)];
        self.copy(self.position, buffer);
        self.position += len;
        Ok(buffer.len())
    }
}

impl Seek for Sparse {
    fn seek(&mut self, target: SeekFrom) -> io::Result<u64> {
        self.position = seek(self.position, self.len, target)?;
        Ok(self.position)
    }
}

/// Output that fails once it has received some bytes.
#[derive(Debug)]
pub(crate) struct Failing {
    pub(crate) bytes_left: usize,
}

impl Write for Failing {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        match bytes.len().min(self.bytes_left) {
            0 => Err(io::ErrorKind::Other.into()),
            len => {
                self.bytes_left -= len;
                Ok(len)
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Directory that is removed at the end of a test.
#[derive(Debug)]
pub(crate) struct TempDir(PathBuf);

impl TempDir {
    pub(crate) fn new(name: &str) -> Self {
        let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("xmf-mp4-{name}-{}", process::id()));
        fs::create_dir_all(&path).expect("create the temporary directory");
        Self(path)
    }

    pub(crate) fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        // A leftover directory in the target directory is harmless.
        let _ = fs::remove_dir_all(&self.0);
    }
}
