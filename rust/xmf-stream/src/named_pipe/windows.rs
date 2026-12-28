use std::fs::OpenOptions;
use std::io::{Error, ErrorKind, Result};
use std::os::windows::fs::OpenOptionsExt;
use std::time::{Duration, Instant};
use std::{mem, thread};

use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_NO_DATA, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED};
use windows_sys::Win32::Storage::FileSystem::SECURITY_IDENTIFICATION;

use super::win32::{Creation, PipeInstance};

pub(super) use std::fs::File as Stream;

/// How long a client waits for the listener to accept the previous one.
const BUSY_TIMEOUT: Duration = Duration::from_secs(2);
const BUSY_POLL_INTERVAL: Duration = Duration::from_millis(5);

#[derive(Debug)]
pub(super) struct Listener {
    path: String,
    max_instances: u8,
    /// The instance of the pipe that the next client connects to, or is already connected to. There is always one, so
    /// that no other process can take the name between two clients.
    next: PipeInstance,
}

impl Listener {
    pub(super) fn bind(name: &str, max_clients: u8) -> Result<Self> {
        let path = path(name);
        // One more for `next`. The system takes 255 for no limit.
        let max_instances = max_clients.saturating_add(1);
        let next = PipeInstance::create(&path, max_instances, Creation::FirstInstance).map_err(|error| {
            if is_error(&error, ERROR_ACCESS_DENIED) || is_error(&error, ERROR_PIPE_BUSY) {
                Error::new(ErrorKind::AddrInUse, error)
            } else {
                error
            }
        })?;
        Ok(Self {
            path,
            max_instances,
            next,
        })
    }

    pub(super) fn accept(&mut self) -> Result<Stream> {
        if let Err(error) = self.next.connect() {
            // The client connected before this call, and may already be gone. What it wrote can still be read.
            if !is_error(&error, ERROR_PIPE_CONNECTED) && !is_error(&error, ERROR_NO_DATA) {
                return Err(error);
            }
        }

        // If the maximum number of clients is reached, this one stays in `next` for a later call.
        let next = PipeInstance::create(&self.path, self.max_instances, Creation::AdditionalInstance)?;
        Ok(mem::replace(&mut self.next, next).into())
    }
}

pub(super) fn connect(name: &str) -> Result<Stream> {
    open(name, OpenOptions::new().read(true))
}

pub(super) fn connect_duplex(name: &str) -> Result<Stream> {
    open(name, OpenOptions::new().read(true).write(true))
}

fn open(name: &str, options: &mut OpenOptions) -> Result<Stream> {
    // The server can know who the client is, but cannot act on its behalf.
    options.share_mode(0).security_qos_flags(SECURITY_IDENTIFICATION);

    let path = path(name);
    let deadline = Instant::now() + BUSY_TIMEOUT;
    loop {
        match options.open(&path) {
            Err(error) if is_error(&error, ERROR_PIPE_BUSY) && Instant::now() < deadline => {
                thread::sleep(BUSY_POLL_INTERVAL);
            }
            result => return result,
        }
    }
}

fn path(name: &str) -> String {
    format!(r"\\.\pipe\{name}")
}

fn is_error(error: &Error, code: u32) -> bool {
    error.raw_os_error().and_then(|code| u32::try_from(code).ok()) == Some(code)
}
