use core::fmt;
use std::ffi::CString;
use std::path::Path;
use std::time::Duration;

use xmf_sys::{
    XmfRecorder, XmfRecorder_Free, XmfRecorder_GetCurrentTime, XmfRecorder_GetFrameRate, XmfRecorder_GetTimeout,
    XmfRecorder_Init, XmfRecorder_New, XmfRecorder_SetBipBuffer, XmfRecorder_SetCodec, XmfRecorder_SetCurrentTime,
    XmfRecorder_SetFileName, XmfRecorder_SetFrameRate, XmfRecorder_SetFrameSize, XmfRecorder_SetKeyFrameInterval,
    XmfRecorder_SetMinimumFrameRate, XmfRecorder_SetVideoQuality, XmfRecorder_Timeout, XmfRecorder_Uninit,
    XmfRecorder_UpdateFrame, XMF_RECORDER_CODEC_AV1, XMF_RECORDER_CODEC_H264, XMF_RECORDER_CODEC_VP8,
    XMF_RECORDER_CODEC_VP9,
};

use crate::xmf::bip_buffer::BipBuffer;

#[derive(Debug, Clone)]
pub enum RecorderError {
    BadArgument { name: &'static str },
    InitFailed,
}

impl std::error::Error for RecorderError {}

impl fmt::Display for RecorderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RecorderError::BadArgument { name } => write!(f, "bad argument: {name}"),
            RecorderError::InitFailed => write!(f, "failed to initialize the recorder"),
        }
    }
}

/// Codec of a recording. It also chooses the format of the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum RecorderCodec {
    /// VP8 in WebM.
    #[default]
    Vp8,
    /// VP9 in WebM.
    ///
    /// For the same quality setting, the picture is better than with VP8, and text stays readable when the whole screen
    /// changes. For this, the recorder can exceed the bitrate for a while. The file is smaller or larger than with VP8,
    /// depending on what the screen shows. VP9 takes more processor time and memory.
    Vp9,
    /// AV1 in WebM. Not available yet.
    Av1,
    /// H.264 in MP4. Not available yet.
    H264,
}

impl RecorderCodec {
    fn to_raw(self) -> u32 {
        match self {
            Self::Vp8 => XMF_RECORDER_CODEC_VP8,
            Self::Vp9 => XMF_RECORDER_CODEC_VP9,
            Self::Av1 => XMF_RECORDER_CODEC_AV1,
            Self::H264 => XMF_RECORDER_CODEC_H264,
        }
    }
}

pub struct RecorderBuilder {
    frame_width: usize,
    frame_height: usize,
    codec: RecorderCodec,
    frame_rate: u32,
    video_quality: Option<u32>,
    minimum_frame_rate: Option<u32>,
    key_frame_interval: Option<Duration>,
    current_time: Option<u64>,
    bip_buffer: Option<BipBuffer>,
}

pub struct Recorder {
    ptr: *mut XmfRecorder,
}

impl RecorderBuilder {
    pub fn new(frame_width: usize, frame_height: usize) -> Self {
        Self {
            frame_width,
            frame_height,
            codec: RecorderCodec::default(),
            frame_rate: 10,
            video_quality: None,
            minimum_frame_rate: None,
            key_frame_interval: None,
            current_time: None,
            bip_buffer: None,
        }
    }

    /// Chooses the codec. [`init`](Self::init) fails with [`RecorderError::BadArgument`] if the library does not have it.
    ///
    /// With VP9, prefer an even width and height: some hardware decoders refuse odd sizes, and players then use more
    /// processor time, or cannot play the file.
    #[must_use]
    pub fn codec(mut self, codec: RecorderCodec) -> Self {
        self.codec = codec;
        self
    }

    #[must_use]
    pub fn frame_rate(mut self, frame_rate: u32) -> Self {
        self.frame_rate = frame_rate;
        self
    }

    #[must_use]
    pub fn video_quality(mut self, video_quality: u32) -> Self {
        self.video_quality = Some(video_quality);
        self
    }

    #[must_use]
    pub fn minimum_frame_rate(mut self, frame_rate: u32) -> Self {
        self.minimum_frame_rate = Some(frame_rate);
        self
    }

    /// Changes the longest time between key frames.
    ///
    /// Players can only seek to a key frame, and decode all the frames from there. A shorter time makes seeking faster, and
    /// the file larger. By default, there is only a highest number of frames, 15 times the frame rate or less: this can be
    /// much longer than 15 seconds when the screen does not change often. The precision is one millisecond, which is also the
    /// shortest time.
    #[must_use]
    pub fn key_frame_interval(mut self, interval: Duration) -> Self {
        self.key_frame_interval = Some(interval);
        self
    }

    #[must_use]
    pub fn current_time(mut self, current_time: u64) -> Self {
        self.current_time = Some(current_time);
        self
    }

    #[must_use]
    pub fn bip_buffer(mut self, bip_buffer: BipBuffer) -> Self {
        self.bip_buffer = Some(bip_buffer);
        self
    }

    pub fn init(self, filename: impl AsRef<Path>) -> Result<Recorder, RecorderError> {
        self.init_impl(filename.as_ref())
    }

    fn init_impl(self, filename: &Path) -> Result<Recorder, RecorderError> {
        let mut recorder = Recorder::new();

        recorder.set_filename(filename)?;
        recorder.set_frame_size(self.frame_width, self.frame_height)?;
        recorder.set_codec(self.codec)?;
        recorder.set_frame_rate(self.frame_rate);

        if let Some(video_quality) = self.video_quality {
            recorder.set_video_quality(video_quality);
        }

        if let Some(minimum_frame_rate) = self.minimum_frame_rate {
            recorder.set_minimum_frame_rate(minimum_frame_rate);
        }

        if let Some(interval) = self.key_frame_interval {
            recorder.set_key_frame_interval(interval);
        }

        if let Some(current_time) = self.current_time {
            recorder.set_current_time(current_time);
        }

        if let Some(bip_buffer) = self.bip_buffer {
            recorder.set_bip_buffer(bip_buffer);
        }

        recorder.init()?;

        Ok(recorder)
    }
}

impl Recorder {
    pub fn builder(frame_width: usize, frame_height: usize) -> RecorderBuilder {
        RecorderBuilder::new(frame_width, frame_height)
    }

    /// Updates the frame at specified region with the image data found in the provided buffer
    ///
    /// `buffer` must be a 24-bit colors array of `surface_step * height == width × height × 4` bytes.
    /// Since the provided image data must be encoded with a pixel depth of 4 (24-bit colors),
    /// the relation `surface_step / width == 4` must hold too.
    #[expect(clippy::nonminimal_bool)]
    pub fn update_frame(
        &mut self,
        buffer: &[u8],
        x: usize,
        y: usize,
        width: usize,
        height: usize,
        surface_step: usize,
    ) -> Result<(), RecorderError> {
        // INVARIANT: surface_step * height <= buffer.len()
        // INVARIANT: width * height * 4 <= buffer.len()
        if !(surface_step * height <= buffer.len()) {
            return Err(RecorderError::BadArgument { name: "buffer" });
        }
        if !(width * height * 4 <= buffer.len()) {
            return Err(RecorderError::BadArgument { name: "buffer" });
        }

        let x = u32::try_from(x).map_err(|_| RecorderError::BadArgument { name: "x" })?;
        let y = u32::try_from(y).map_err(|_| RecorderError::BadArgument { name: "y" })?;
        let width = u32::try_from(width).map_err(|_| RecorderError::BadArgument { name: "width" })?;
        let height = u32::try_from(height).map_err(|_| RecorderError::BadArgument { name: "height" })?;
        let surface_step =
            u32::try_from(surface_step).map_err(|_| RecorderError::BadArgument { name: "surface_step" })?;

        // SAFETY: Per invariants on buffer.len(), there are enough bytes to read for the specified surface.
        unsafe { XmfRecorder_UpdateFrame(self.ptr, buffer.as_ptr(), x, y, width, height, surface_step) };

        Ok(())
    }

    #[inline]
    pub fn get_timeout(&mut self) -> u32 {
        // SAFETY: FFI call with no outstanding precondition.
        unsafe { XmfRecorder_GetTimeout(self.ptr) }
    }

    #[inline]
    pub fn timeout(&mut self) {
        // SAFETY: FFI call with no outstanding precondition.
        unsafe { XmfRecorder_Timeout(self.ptr) }
    }

    #[inline]
    pub fn get_frame_rate(&mut self) -> u32 {
        // SAFETY: FFI call with no outstanding precondition.
        unsafe { XmfRecorder_GetFrameRate(self.ptr) }
    }

    #[inline]
    pub fn set_video_quality(&mut self, video_quality: u32) {
        // SAFETY: FFI call with no outstanding precondition.
        unsafe { XmfRecorder_SetVideoQuality(self.ptr, video_quality) }
    }

    #[inline]
    pub fn set_current_time(&mut self, current_time: u64) {
        // SAFETY: FFI call with no outstanding precondition.
        unsafe { XmfRecorder_SetCurrentTime(self.ptr, current_time) }
    }

    #[inline]
    pub fn get_current_time(&mut self) -> u64 {
        // SAFETY: FFI call with no outstanding precondition.
        unsafe { XmfRecorder_GetCurrentTime(self.ptr) }
    }

    /// Returns a raw pointer to the underlying FFI handle.
    #[inline]
    pub const fn as_ptr(&self) -> *mut XmfRecorder {
        self.ptr
    }

    // == Hidden from the idiomatic API == //

    fn new() -> Self {
        // SAFETY: FFI call with no outstanding precondition.
        let ptr = unsafe { XmfRecorder_New() };

        Self { ptr }
    }

    fn set_filename(&mut self, filename: &Path) -> Result<(), RecorderError> {
        let filename = filename
            .to_str()
            .and_then(|s| CString::new(s).ok())
            .ok_or(RecorderError::BadArgument { name: "filename" })?;

        // SAFETY: filename is a valid C string (null-terminated char array).
        unsafe { XmfRecorder_SetFileName(self.ptr, filename.as_ptr()) };

        Ok(())
    }

    fn set_frame_size(&mut self, frame_width: usize, frame_height: usize) -> Result<(), RecorderError> {
        let frame_width = u32::try_from(frame_width).map_err(|_| RecorderError::BadArgument { name: "frame_width" })?;
        let frame_height =
            u32::try_from(frame_height).map_err(|_| RecorderError::BadArgument { name: "frame_height" })?;

        // SAFETY: FFI call with no outstanding precondition.
        unsafe { XmfRecorder_SetFrameSize(self.ptr, frame_width, frame_height) };

        Ok(())
    }

    fn set_codec(&mut self, codec: RecorderCodec) -> Result<(), RecorderError> {
        // SAFETY: FFI call with no outstanding precondition.
        let is_available = unsafe { XmfRecorder_SetCodec(self.ptr, codec.to_raw()) };

        if is_available {
            Ok(())
        } else {
            Err(RecorderError::BadArgument { name: "codec" })
        }
    }

    fn set_frame_rate(&mut self, frame_rate: u32) {
        // SAFETY: FFI call with no outstanding precondition.
        unsafe { XmfRecorder_SetFrameRate(self.ptr, frame_rate) };
    }

    fn set_minimum_frame_rate(&mut self, frame_rate: u32) {
        // SAFETY: FFI call with no outstanding precondition.
        unsafe { XmfRecorder_SetMinimumFrameRate(self.ptr, frame_rate) }
    }

    fn set_key_frame_interval(&mut self, interval: Duration) {
        // Zero would be the default.
        let interval = u32::try_from(interval.as_millis()).unwrap_or(u32::MAX).max(1);
        // SAFETY: FFI call with no outstanding precondition.
        unsafe { XmfRecorder_SetKeyFrameInterval(self.ptr, interval) }
    }

    fn set_bip_buffer(&mut self, bip_buffer: BipBuffer) {
        // SAFETY: FFI call with no outstanding precondition.
        unsafe { XmfRecorder_SetBipBuffer(self.ptr, bip_buffer.as_ptr()) }
    }

    fn init(&mut self) -> Result<(), RecorderError> {
        // SAFETY: FFI call with no outstanding precondition.
        let ret = unsafe { XmfRecorder_Init(self.ptr) };

        if ret {
            Ok(())
        } else {
            Err(RecorderError::InitFailed)
        }
    }

    fn uninit(&mut self) {
        // SAFETY: FFI call with no outstanding precondition.
        unsafe { XmfRecorder_Uninit(self.ptr) }
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.uninit();

        // SAFETY: Data owned by this type, and we are not going to use it again after executing drop.
        unsafe { XmfRecorder_Free(self.ptr) };
    }
}
