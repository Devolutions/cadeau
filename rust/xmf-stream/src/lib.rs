//! Carries live recording output in XMF, without any C dependency.
//!
//! The muxer writes a recording into a [`BipBuffer`] from one thread, and the application reads it from another.
//! [`BipBuffer`] is a cheap handle: clone it to share the buffer. Every operation is atomic, and none waits for data.
//!
//! [`BufferWriter`] and [`BufferReader`] are the [`Write`](std::io::Write) and [`Read`](std::io::Read) sides.
//!
//! [`NamedPipe`] carries the output to another process instead.
//!
//! # Examples
//!
//! ```
//! use std::io::{Read, Write};
//!
//! use xmf_stream::{BipBuffer, BufferReader, BufferWriter};
//!
//! # fn main() -> std::io::Result<()> {
//! let buffer = BipBuffer::new(4096)?;
//! let mut reader = BufferReader::new(buffer.clone());
//! let mut writer = BufferWriter::new(buffer);
//!
//! let muxer = std::thread::spawn(move || writer.write_all(&[7; 10_000]));
//! muxer.join().expect("muxer thread")?;
//!
//! let mut output = Vec::new();
//! reader.read_to_end(&mut output)?;
//! assert_eq!(output, [7; 10_000]);
//! # Ok(())
//! # }
//! ```

#![deny(unsafe_code)] // Only allowed in `named_pipe::win32`.

#[forbid(unsafe_code)]
mod bip_buffer;
#[forbid(unsafe_code)]
mod error;
#[forbid(unsafe_code)]
mod io;
mod named_pipe;
#[forbid(unsafe_code)]
mod state;

#[cfg(test)]
use libloading as _; // Only used by the integration tests.

pub use bip_buffer::BipBuffer;
pub use error::BufferError;
pub use io::{BufferReader, BufferWriter};
pub use named_pipe::{NamedPipe, NamedPipeListener};
