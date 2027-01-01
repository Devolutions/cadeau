//! Reads the choices of a test from its input.

use std::cell::Cell;
use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};
use std::rc::Rc;

/// The rest of an input. It gives zeros at the end.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Input<'data>(pub(crate) &'data [u8]);

impl<'data> Input<'data> {
    pub(crate) fn byte(&mut self) -> u8 {
        let Some((first, rest)) = self.0.split_first() else {
            return 0;
        };
        self.0 = rest;
        *first
    }

    pub(crate) fn u16(&mut self) -> u16 {
        u16::from_le_bytes([self.byte(), self.byte()])
    }

    pub(crate) fn below(&mut self, limit: usize) -> usize {
        usize::from(self.u16()) % limit.max(1)
    }

    /// Returns a time in nanoseconds, below a few seconds or anywhere.
    pub(crate) fn time_ns(&mut self) -> u64 {
        match self.byte() {
            0 => 0,
            1 => u64::MAX,
            2 => u64::MAX / 2,
            3 => u64::from(self.u16()) << 40,
            scale => u64::from(self.u16()) * 1_000 * u64::from(scale),
        }
    }

    /// Returns the next bytes, or what is left of them.
    pub(crate) fn take(&mut self, len: usize) -> &'data [u8] {
        let (taken, rest) = self.0.split_at(len.min(self.0.len()));
        self.0 = rest;
        taken
    }
}

/// Packets, each with a byte that tells how to use it.
#[derive(Debug)]
pub(crate) struct Packets<'data>(pub(crate) Input<'data>);

impl<'data> Iterator for Packets<'data> {
    type Item = (u8, &'data [u8]);

    fn next(&mut self) -> Option<Self::Item> {
        let Self(input) = self;
        if input.0.is_empty() {
            return None;
        }
        let kind = input.byte();
        let len = input.u16();
        Some((kind, input.take(len.into())))
    }
}

/// An input that [`Packets`] reads.
#[derive(Debug, Clone, Default)]
pub(crate) struct PacketWriter {
    pub(crate) data: Vec<u8>,
    /// Positions of the packets.
    pub(crate) starts: Vec<usize>,
}

impl PacketWriter {
    pub(crate) fn new(options: &[u8]) -> Self {
        Self {
            data: options.to_vec(),
            starts: Vec::new(),
        }
    }

    /// Leaves out the packets that are too large.
    pub(crate) fn add(&mut self, kind: u8, packet: &[u8]) {
        if let Ok(len) = u16::try_from(packet.len()) {
            self.data.push(kind);
            self.data.extend(len.to_le_bytes());
            self.starts.push(self.data.len());
            self.data.extend(packet);
        }
    }
}

/// File that is still being written: only its start can be read.
#[derive(Debug, Clone)]
pub(crate) struct GrowingFile<'data> {
    data: &'data [u8],
    len: Rc<Cell<usize>>,
    position: u64,
}

impl<'data> GrowingFile<'data> {
    /// Also returns the length, that can be changed later.
    pub(crate) fn new(data: &'data [u8], len: usize) -> (Self, Rc<Cell<usize>>) {
        let len = Rc::new(Cell::new(len.min(data.len())));
        let file = Self {
            data,
            len: Rc::clone(&len),
            position: 0,
        };
        (file, len)
    }
}

impl Read for GrowingFile<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let position = usize::try_from(self.position).unwrap_or(usize::MAX);
        let rest = self.data[..self.len.get()].get(position..).unwrap_or_default();
        let len = rest.len().min(buffer.len());
        buffer[..len].copy_from_slice(&rest[..len]);
        self.position += len as u64;
        Ok(len)
    }
}

impl Seek for GrowingFile<'_> {
    fn seek(&mut self, target: SeekFrom) -> io::Result<u64> {
        let position = match target {
            SeekFrom::Start(position) => Some(position),
            SeekFrom::End(offset) => (self.len.get() as u64).checked_add_signed(offset),
            SeekFrom::Current(offset) => self.position.checked_add_signed(offset),
        };
        self.position = position.ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.position)
    }
}

/// File that fails for good after some bytes, as when a program stops.
#[derive(Debug)]
pub(crate) struct StoppingFile {
    pub(crate) file: Cursor<Vec<u8>>,
    pub(crate) left: usize,
}

impl Read for StoppingFile {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.file.read(buffer)
    }
}

impl Seek for StoppingFile {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.file.seek(position)
    }
}

impl Write for StoppingFile {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.left == 0 {
            return Err(io::ErrorKind::Other.into());
        }
        let len = bytes.len().min(self.left);
        self.left -= len;
        self.file.write(&bytes[..len])
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
