//! Named pipes, backed by Unix domain sockets on Unix.

use std::io::{Error, ErrorKind, Read, Result, Write};

#[cfg(unix)]
#[forbid(unsafe_code)]
mod unix;
#[cfg(windows)]
#[allow(unsafe_code)] // The standard library cannot create named pipe servers.
mod win32;
#[cfg(windows)]
#[forbid(unsafe_code)]
mod windows;

#[cfg(unix)]
use unix as sys;
#[cfg(windows)]
use windows as sys;

/// The server side of a named pipe, which waits for clients.
///
/// The name maps to `\\.\pipe\<name>` on Windows, and to a socket at `/tmp/.xmf-<user ID>/pipe-<name>` on Unix. It
/// is released when the listener is dropped.
///
/// # Security
///
/// Only processes of the same user, on the same computer, can connect. On Unix, this comes from the directory, which
/// must belong to the user and be closed to the others.
///
/// Administrators are not kept out. On Windows, another user can create a pipe of the same name first: `bind` then
/// fails, but clients would connect to it, so they should not send secrets. On Unix, another user can create the
/// directory first: `bind` and `connect` then fail until it is removed.
///
/// # Examples
///
/// ```
/// use std::io::{Read, Write};
///
/// use xmf_stream::{NamedPipe, NamedPipeListener};
///
/// # fn main() -> std::io::Result<()> {
/// let name = format!("xmf-stream-example-{}", std::process::id());
/// let mut listener = NamedPipeListener::bind(&name, 1)?;
/// let mut client = NamedPipe::connect(&name)?;
///
/// let mut server = listener.accept()?;
/// server.write_all(b"recording")?;
/// drop(server);
///
/// let mut output = Vec::new();
/// client.read_to_end(&mut output)?;
/// assert_eq!(output, b"recording");
/// # Ok(())
/// # }
/// ```
#[derive(Debug)]
pub struct NamedPipeListener(sys::Listener);

impl NamedPipeListener {
    /// Creates a named pipe.
    ///
    /// On Windows, `max_clients` limits the number of accepted clients that are connected at the same time, and 254 or
    /// more means no limit. Unix has no such limit.
    ///
    /// # Errors
    ///
    /// Fails with [`AddrInUse`](ErrorKind::AddrInUse) if the name is used by another listener or, on Windows, by any
    /// connection that is still open.
    ///
    /// Fails if the name is not valid or is too long, or if `max_clients` is zero. A name is not valid if it is empty,
    /// if it ends with a dot or a space, or if it contains a slash, a backslash or a null character.
    pub fn bind(name: &str, max_clients: u8) -> Result<Self> {
        check_name(name)?;
        if max_clients == 0 {
            return Err(Error::new(ErrorKind::InvalidInput, "at least one client is required"));
        }
        sys::Listener::bind(name, max_clients).map(Self)
    }

    /// Waits for a client, and returns the connection with it.
    ///
    /// A client that has already connected is accepted, even if it is gone.
    ///
    /// # Errors
    ///
    /// Fails on Windows if the maximum number of clients is already connected. The new client keeps waiting, and can be
    /// accepted after one of the connections is dropped.
    pub fn accept(&mut self) -> Result<NamedPipe> {
        self.0.accept().map(NamedPipe)
    }
}

/// One end of a connection through a named pipe, from [`connect`](Self::connect) or [`NamedPipeListener::accept`].
///
/// Reading waits for data, and returns 0 bytes when the other end is closed. Writing waits for room, and fails with
/// [`BrokenPipe`](ErrorKind::BrokenPipe) when the other end is closed. Data written before closing can still be read.
///
/// Reading and writing also work on `&NamedPipe`, but not at the same time on Windows: a read that waits for data
/// blocks the writes on the same end.
///
/// On Unix, when built with Rust older than 1.90, writing to a closed end raises `SIGPIPE`. It terminates the process,
/// unless the host ignores this signal, like Rust programs and .NET do.
#[derive(Debug)]
pub struct NamedPipe(sys::Stream);

impl NamedPipe {
    /// Connects to a named pipe to read from it.
    ///
    /// Writing fails on Windows: use [`connect_duplex`](Self::connect_duplex).
    ///
    /// On Windows, only one client can connect ahead of each [`accept`](NamedPipeListener::accept). The next ones wait
    /// here for up to two seconds. On Unix, they are queued and this returns at once.
    ///
    /// # Errors
    ///
    /// Fails if there is no such pipe, if its name is not valid or, on Windows, if the listener did not accept the
    /// previous client in time.
    pub fn connect(name: &str) -> Result<Self> {
        check_name(name)?;
        sys::connect(name).map(Self)
    }

    /// Connects to a named pipe to read from it and write to it.
    ///
    /// # Errors
    ///
    /// Fails like [`connect`](Self::connect), or if writing is not permitted.
    pub fn connect_duplex(name: &str) -> Result<Self> {
        check_name(name)?;
        sys::connect_duplex(name).map(Self)
    }
}

impl Read for &NamedPipe {
    fn read(&mut self, out: &mut [u8]) -> Result<usize> {
        if out.is_empty() {
            // The system would wait for data on Windows.
            return Ok(0);
        }

        match (&self.0).read(out) {
            // The other end was closed before reading everything. Linux reports it, but only after all the data.
            Err(error) if error.kind() == ErrorKind::ConnectionReset => Ok(0),
            result => result,
        }
    }
}

impl Write for &NamedPipe {
    fn write(&mut self, data: &[u8]) -> Result<usize> {
        (&self.0).write(data).map_err(|error| match error.kind() {
            ErrorKind::ConnectionReset => Error::new(ErrorKind::BrokenPipe, error),
            _ => error,
        })
    }

    fn flush(&mut self) -> Result<()> {
        (&self.0).flush()
    }
}

impl Read for NamedPipe {
    fn read(&mut self, out: &mut [u8]) -> Result<usize> {
        (&*self).read(out)
    }
}

impl Write for NamedPipe {
    fn write(&mut self, data: &[u8]) -> Result<usize> {
        (&*self).write(data)
    }

    fn flush(&mut self) -> Result<()> {
        (&*self).flush()
    }
}

fn check_name(name: &str) -> Result<()> {
    // Windows resolves `..` and both separators in pipe paths, which could then lead to an ordinary file. It also
    // removes dots and spaces at the end, which could lead to another pipe.
    if name.is_empty() || name.ends_with(['.', ' ']) || name.contains(['/', '\\', '\0']) {
        return Err(Error::new(ErrorKind::InvalidInput, "invalid pipe name"));
    }
    Ok(())
}
