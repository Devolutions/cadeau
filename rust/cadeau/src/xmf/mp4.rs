//! Reads the encoded frames of MP4 files.

use std::ffi::CString;
use std::path::Path;
use std::time::Duration;

use xmf_sys::{
    XmfMp4Reader, XmfMp4Reader_Close, XmfMp4Reader_GetDuration, XmfMp4Reader_GetTrack, XmfMp4Reader_GetTrackCount,
    XmfMp4Reader_NextFrame, XmfMp4Reader_Open, XmfMp4Reader_Seek, XmfWebMFrame, XmfWebMTrackInfo,
};

use crate::xmf::webm::{nanoseconds, WebmError, WebmFrame, WebmTrack};

/// Reads the frames of an MP4 file, from the start or from any time.
///
/// It is used like [`WebmReader`](crate::xmf::webm::WebmReader), with the same types. For now, it only has the first video
/// track, which must be H.264: this is what the recorder writes. Later versions can have more tracks.
///
/// The file may be cut short, or be a recording that is still being written. The reader then has what was there when it was
/// opened.
///
/// # Examples
///
/// ```no_run
/// use cadeau::xmf::decoder::VideoDecoder;
/// use cadeau::xmf::mp4::Mp4Reader;
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let mut reader = Mp4Reader::open("recording.mp4")?;
/// let mut decoder = VideoDecoder::for_track(&reader.tracks()[0], 1)?;
/// while let Some(packet) = reader.next_frame()? {
///     if packet.track == 0 {
///         decoder.decode(packet.data, packet.time)?;
///         while let Some(frame) = decoder.next_frame()? {
///             let pixels = frame.to_bgra()?;
/// #           let _ = pixels;
///         }
///     }
/// }
/// # Ok(())
/// # }
/// ```
#[derive(Debug)]
pub struct Mp4Reader {
    // INVARIANT: A valid pointer returned by `XmfMp4Reader_Open`, which is owned.
    ptr: *mut XmfMp4Reader,
    tracks: Vec<WebmTrack>,
}

// SAFETY: A reader can be used from any thread, by one at a time.
unsafe impl Send for Mp4Reader {}

impl Mp4Reader {
    /// Opens a file. Other programs can still write to it.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, WebmError> {
        let path = path.as_ref().to_str().and_then(|path| CString::new(path).ok());
        let path = path.ok_or(WebmError::BadArgument)?;
        let mut error = 0;
        // SAFETY: The path is a null-terminated string, and the error is writable.
        let ptr = unsafe { XmfMp4Reader_Open(path.as_ptr(), &mut error) };
        if ptr.is_null() {
            WebmError::check(error)?;
            return Err(WebmError::Unexpected);
        }
        let mut reader = Self {
            ptr,
            tracks: Vec::new(),
        };
        // SAFETY: The reader is valid.
        let count = unsafe { XmfMp4Reader_GetTrackCount(reader.ptr) };
        reader.tracks = (1..=count)
            .map(|number| reader.track(number))
            .collect::<Result<_, _>>()?;
        Ok(reader)
    }

    fn track(&self, number: u32) -> Result<WebmTrack, WebmError> {
        let mut info = XmfWebMTrackInfo::default();
        // SAFETY: The reader is valid, and the structure has its size.
        WebmError::check(unsafe { XmfMp4Reader_GetTrack(self.ptr, number, &mut info) })?;
        // SAFETY: The reader is valid, so what the structure points to is too.
        Ok(unsafe { WebmTrack::from_info(&info) })
    }

    /// Returns the tracks that can be read.
    pub fn tracks(&self) -> &[WebmTrack] {
        &self.tracks
    }

    /// Returns the time at which the last frame ends.
    pub fn duration(&self) -> Duration {
        // SAFETY: The reader is valid.
        Duration::from_nanos(unsafe { XmfMp4Reader_GetDuration(self.ptr) })
    }

    /// Reads the next frame, or returns `None` at the end of the file. For H.264, it has start codes.
    ///
    /// After [`WebmError::InvalidFile`], the next call gives the frame after the damaged one.
    pub fn next_frame(&mut self) -> Result<Option<WebmFrame<'_>>, WebmError> {
        let mut frame = XmfWebMFrame::default();
        // SAFETY: The reader is valid, and the structure has its size.
        if WebmError::check(unsafe { XmfMp4Reader_NextFrame(self.ptr, &mut frame) })? == 0 {
            return Ok(None);
        }
        // SAFETY: The frame is valid until the next call, which needs this borrow of the reader to end.
        Ok(Some(unsafe { WebmFrame::from_raw(&frame) }))
    }

    /// Moves to the last keyframe at or before `time`, or to the first one if they are all later, and returns its time.
    ///
    /// Without keyframes, this returns `None` and the position does not change.
    pub fn seek(&mut self, time: Duration) -> Result<Option<Duration>, WebmError> {
        let mut key_time = 0;
        // SAFETY: The reader is valid, and the time is writable.
        let found = WebmError::check(unsafe { XmfMp4Reader_Seek(self.ptr, nanoseconds(time), &mut key_time) })?;
        Ok((found > 0).then_some(Duration::from_nanos(key_time)))
    }
}

impl Drop for Mp4Reader {
    fn drop(&mut self) {
        // SAFETY: The reader is owned, and not used again.
        unsafe { XmfMp4Reader_Close(self.ptr) };
    }
}
