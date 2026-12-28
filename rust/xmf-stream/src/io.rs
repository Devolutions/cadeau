use std::io::{Read, Result, Write};

use crate::BipBuffer;

/// The side of a [`BipBuffer`] that the muxer writes to.
///
/// A write either stores all the bytes or fails without storing any, and grows the buffer when needed: see
/// [`BipBuffer::write_all`].
#[derive(Clone, Debug)]
pub struct BufferWriter {
    buffer: BipBuffer,
}

impl BufferWriter {
    /// Creates the writing side of `buffer`.
    pub fn new(buffer: BipBuffer) -> Self {
        Self { buffer }
    }
}

impl Write for BufferWriter {
    fn write(&mut self, data: &[u8]) -> Result<usize> {
        self.buffer.write_all(data)?;
        Ok(data.len())
    }

    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}

/// The side of a [`BipBuffer`] that the application reads from.
///
/// Reading never waits. A read of zero bytes means that the buffer is empty for now, not that the recording is over:
/// the buffer does not know when it ends.
///
/// During a live recording, only use [`read`](Read::read), and try again later when it returns 0. The other methods and
/// functions of the standard library take 0 for the end of the stream:
///
/// - [`read_exact`](Read::read_exact) fails with [`UnexpectedEof`](std::io::ErrorKind::UnexpectedEof), and loses the
///   bytes that it already read.
/// - [`read_to_end`](Read::read_to_end) and [`std::io::copy`] stop as soon as the reader catches up with the writer.
#[derive(Clone, Debug)]
pub struct BufferReader {
    buffer: BipBuffer,
}

impl BufferReader {
    /// Creates the reading side of `buffer`.
    pub fn new(buffer: BipBuffer) -> Self {
        Self { buffer }
    }
}

impl Read for BufferReader {
    fn read(&mut self, out: &mut [u8]) -> Result<usize> {
        Ok(self.buffer.read(out))
    }
}
