//! Lets a viewer join a live recording after its start.

use std::time::Duration;
use std::{ptr, slice};

use xmf_sys::{XmfLiveStream, XmfLiveStream_Free, XmfLiveStream_GetStart, XmfLiveStream_New, XmfLiveStream_Write};

use crate::xmf::webm::WebmError;

/// Receives the bytes of a live WebM stream, and gives a start to the viewers that come late.
///
/// The bytes are those that the application reads from the [`BipBuffer`](crate::xmf::bip_buffer::BipBuffer) of a recorder. The
/// header and what comes since the last key frame are kept. H.264 recordings are not WebM, and are refused.
///
/// Put it with the list of viewers in one mutex. For each piece of the stream, call [`write`](Self::write) and add the piece to what
/// each viewer has to receive. For a new viewer, call [`start`](Self::start) and make this the first thing to receive. With two
/// locks, a piece can come in between, and the viewer misses it or gets it twice. Send the bytes outside of the lock.
///
/// Use [`RecorderBuilder::key_frame_interval`](crate::xmf::recorder::RecorderBuilder::key_frame_interval) with 2 to 5 seconds: a viewer
/// starts that much in the past at most, and this is also how much is in memory.
///
/// Never skip a part of the stream for a viewer that is too slow: close the connection, or forget what waits and send a new start.
/// See `XmfLiveStream.h` for what a web page must then do.
#[derive(Debug)]
pub struct LiveStream {
    ptr: *mut XmfLiveStream,
}

// SAFETY: The native object has no link to a thread.
unsafe impl Send for LiveStream {}

/// What a new viewer must receive first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct LiveStart<'stream> {
    /// It can end in the middle of a frame. The rest is in what is written next.
    pub data: &'stream [u8],
    /// Time of the key frame. It is not 0: all the viewers have the same times.
    pub time: Duration,
}

impl LiveStream {
    /// Waits for a stream. A start has at most 64 MB. Above it, there is no start until the next key frame.
    #[must_use]
    pub fn new() -> Self {
        Self::with_max_size(0)
    }

    /// Same as [`new`](Self::new), with another limit in bytes. 0 is the default.
    #[must_use]
    pub fn with_max_size(max_size: usize) -> Self {
        // SAFETY: FFI call with no outstanding precondition.
        let ptr = unsafe { XmfLiveStream_New(max_size) };
        Self { ptr }
    }

    /// Adds the next bytes of the stream, from the first one. They can end anywhere.
    ///
    /// # Errors
    ///
    /// Fails when some bytes are missing or damaged, when another recording starts, or when the header is larger than the
    /// limit. This is final: all the next calls fail too, and another recording needs a new `LiveStream`.
    pub fn write(&mut self, data: &[u8]) -> Result<(), WebmError> {
        // SAFETY: `data` is readable for its length.
        let result = unsafe { XmfLiveStream_Write(self.ptr, data.as_ptr(), data.len()) };
        WebmError::check(result).map(|_| ())
    }

    /// Returns what a new viewer must receive first, or `None` if there is no key frame yet.
    ///
    /// The next thing to send is what is written after this call.
    ///
    /// # Errors
    ///
    /// Fails after an error of [`write`](Self::write).
    pub fn start(&self) -> Result<Option<LiveStart<'_>>, WebmError> {
        let (mut data, mut size, mut time) = (ptr::null(), 0, 0);
        // SAFETY: The three pointers are writable.
        let result = unsafe { XmfLiveStream_GetStart(self.ptr, &mut data, &mut size, &mut time) };
        if WebmError::check(result)? == 0 || data.is_null() {
            return Ok(None);
        }
        // SAFETY: The data is valid until the next call to `write`, which the borrow of `self` prevents.
        let data = unsafe { slice::from_raw_parts(data, size) };
        Ok(Some(LiveStart {
            data,
            time: Duration::from_nanos(time),
        }))
    }
}

impl Default for LiveStream {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for LiveStream {
    fn drop(&mut self) {
        // SAFETY: Data owned by this type, and we are not going to use it again after executing drop.
        unsafe { XmfLiveStream_Free(self.ptr) };
    }
}
