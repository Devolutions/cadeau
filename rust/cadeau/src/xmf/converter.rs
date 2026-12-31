//! Encodes the video of recordings again, with another codec.

use core::fmt;
use std::any::Any;
use std::ffi::{c_int, c_void, CString};
use std::ops::ControlFlow;
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::path::Path;
use std::time::Duration;

use xmf_sys::{
    XmfConverter, XmfConverter_Close, XmfConverter_GetLosses, XmfConverter_GetLostPictures, XmfConverter_Open,
    XmfConverter_Run, XmfConverter_SetCodec, XmfConverter_SetFrameRate, XmfConverter_SetKeyFrameInterval,
    XmfConverter_SetQuality, XMF_CONVERTER_LOSS_ATTACHMENTS, XMF_CONVERTER_LOSS_CHAPTERS, XMF_CONVERTER_LOSS_COLORS,
    XMF_CONVERTER_LOSS_OTHER_VIDEO, XMF_CONVERTER_LOSS_SOUND, XMF_CONVERTER_LOSS_TAGS, XMF_CONVERTER_LOSS_TEXT,
    XMF_CONVERTER_LOSS_TRANSPARENCY,
};

use crate::xmf::decoder::DecodeError;
use crate::xmf::recorder::RecorderCodec;
use crate::xmf::webm::WebmError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ConverterError {
    /// About the recording or the new file. [`WebmError::BadArgument`] is also for a setting that is not possible.
    File(WebmError),
    /// About the pictures. [`DecodeError::Unsupported`] is also for a size that the new codec does not support.
    Picture(DecodeError),
    /// The function that receives the progress stopped it.
    Cancelled,
}

impl std::error::Error for ConverterError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::File(error) => Some(error),
            Self::Picture(error) => Some(error),
            Self::Cancelled => None,
        }
    }
}

impl fmt::Display for ConverterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::File(_) => "failed to read the recording, or to write the new one",
            Self::Picture(_) => "failed to convert the pictures",
            Self::Cancelled => "the conversion was cancelled",
        })
    }
}

impl ConverterError {
    fn check(result: c_int) -> Result<(), Self> {
        if (-1199..=-1101).contains(&result) {
            DecodeError::check(result).map_err(Self::Picture)?;
        } else {
            WebmError::check(result).map_err(|error| match error {
                WebmError::Cancelled => Self::Cancelled,
                error => Self::File(error),
            })?;
        }
        Ok(())
    }
}

/// What the new file cannot have. See [`Converter::losses`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct ConverterLosses {
    pub sound: bool,
    /// Events, subtitles and other texts.
    pub text: bool,
    pub chapters: bool,
    pub tags: bool,
    /// All the video tracks except the first one.
    pub other_video: bool,
    pub transparency: bool,
    /// A part of the colors: the new video has 8 bits, and only VP9 can have the color of each pixel (4:4:4).
    pub colors: bool,
    /// The files that are attached to a Matroska file.
    pub attachments: bool,
}

/// Encodes the video of a recording again with another codec, and copies the rest: for example VP8 in WebM to H.264 in MP4, or to
/// AV1 in WebM.
///
/// It reads a WebM file (VP8, VP9 or AV1) or an MP4 file (H.264). Each picture loses some quality, as with any encoder. All the
/// pictures are kept, with their times.
///
/// # Examples
///
/// ```no_run
/// use std::ops::ControlFlow;
///
/// use cadeau::xmf::converter::Converter;
/// use cadeau::xmf::recorder::RecorderCodec;
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let mut converter = Converter::open("recording.webm")?;
/// converter.set_codec(RecorderCodec::H264)?;
/// if converter.losses().sound {
///     println!("The new file will have no sound.");
/// }
/// converter.run("recording.mp4", |progress| {
///     println!("{:.0} %", progress * 100.0);
///     ControlFlow::Continue(())
/// })?;
/// # Ok(())
/// # }
/// ```
#[derive(Debug)]
pub struct Converter {
    // INVARIANT: A valid pointer returned by `XmfConverter_Open`, which is owned.
    ptr: *mut XmfConverter,
}

// SAFETY: A converter can be used from any thread, by one at a time.
unsafe impl Send for Converter {}

impl Converter {
    /// Opens a WebM or MP4 file. Its content tells which one it is, and not its name.
    ///
    /// It cannot be encrypted: [`webm_change_key`](crate::xmf::encryption::webm_change_key) makes a copy without encryption.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, ConverterError> {
        let path = c_path(path.as_ref())?;
        let mut error = 0;
        // SAFETY: The path is a null-terminated string, and the error is writable.
        let ptr = unsafe { XmfConverter_Open(path.as_ptr(), &mut error) };
        if ptr.is_null() {
            ConverterError::check(error)?;
            return Err(ConverterError::File(WebmError::Unexpected));
        }
        Ok(Self { ptr })
    }

    /// Chooses the new codec, and so the format of the new file: MP4 for H.264, and WebM for the others. The default is VP8.
    pub fn set_codec(&mut self, codec: RecorderCodec) -> Result<(), ConverterError> {
        // SAFETY: The converter is valid.
        accepted(unsafe { XmfConverter_SetCodec(self.ptr, codec.to_raw()) })
    }

    /// Sets the quality, from 1 to 10. The default is 5.
    pub fn set_quality(&mut self, quality: u32) -> Result<(), ConverterError> {
        // SAFETY: The converter is valid.
        accepted(unsafe { XmfConverter_SetQuality(self.ptr, quality) })
    }

    /// Tells how many pictures there are per second, at most. This only changes the bitrate: no picture is left out.
    ///
    /// The default is 24. It has no more effect above 30, and cannot be 0.
    pub fn set_frame_rate(&mut self, frame_rate: u32) -> Result<(), ConverterError> {
        // SAFETY: The converter is valid.
        accepted(unsafe { XmfConverter_SetFrameRate(self.ptr, frame_rate) })
    }

    /// Sets the longest time between two keyframes, where players can seek to. A still screen can have longer times.
    ///
    /// The default is 10 seconds. It cannot be less than 1 millisecond.
    pub fn set_keyframe_interval(&mut self, interval: Duration) -> Result<(), ConverterError> {
        let interval = u32::try_from(interval.as_millis()).unwrap_or(u32::MAX);
        // SAFETY: The converter is valid.
        accepted(unsafe { XmfConverter_SetKeyFrameInterval(self.ptr, interval) })
    }

    /// Tells what the new file cannot have, for the codec that is set.
    ///
    /// MP4 files cannot have the sound, events, chapters and tags of a recording yet. This only looks at the headers and at the
    /// first picture.
    pub fn losses(&self) -> ConverterLosses {
        // SAFETY: The converter is valid.
        let losses = unsafe { XmfConverter_GetLosses(self.ptr) };
        let has = |flag: u32| losses & flag != 0;
        ConverterLosses {
            sound: has(XMF_CONVERTER_LOSS_SOUND),
            text: has(XMF_CONVERTER_LOSS_TEXT),
            chapters: has(XMF_CONVERTER_LOSS_CHAPTERS),
            tags: has(XMF_CONVERTER_LOSS_TAGS),
            other_video: has(XMF_CONVERTER_LOSS_OTHER_VIDEO),
            transparency: has(XMF_CONVERTER_LOSS_TRANSPARENCY),
            colors: has(XMF_CONVERTER_LOSS_COLORS),
            attachments: has(XMF_CONVERTER_LOSS_ATTACHMENTS),
        }
    }

    /// Writes the new file, and returns how many pictures of the recording could not be decoded. This can take minutes.
    ///
    /// These pictures are left out, with those that need them, and the one before stays on the screen.
    ///
    /// The new file appears when it is complete: until then, it is in the same folder with `.part` after its name. After an error,
    /// there is no new file, and one that was there before is the same. It cannot be the recording.
    ///
    /// `progress` receives a number from 0 to 1 several times per second. [`ControlFlow::Break`] stops the conversion with
    /// [`ConverterError::Cancelled`].
    pub fn run(
        &mut self,
        path: impl AsRef<Path>,
        progress: impl FnMut(f64) -> ControlFlow<()>,
    ) -> Result<u64, ConverterError> {
        let path = c_path(path.as_ref())?;
        let mut caller = Caller { progress, panic: None };
        let context: *mut c_void = ptr_of(&mut caller).cast();
        let function = function_for(&caller);
        // SAFETY: The converter is valid, and the path is a null-terminated string. The function has the type of the context, which
        // nothing else uses during the call.
        let result = unsafe { XmfConverter_Run(self.ptr, path.as_ptr(), Some(function), context) };
        if let Some(panic) = caller.panic {
            resume_unwind(panic);
        }
        ConverterError::check(result)?;
        // SAFETY: The converter is valid.
        Ok(unsafe { XmfConverter_GetLostPictures(self.ptr) })
    }
}

impl Drop for Converter {
    fn drop(&mut self) {
        // SAFETY: The converter is owned, and not used again.
        unsafe { XmfConverter_Close(self.ptr) };
    }
}

/// What the library gives back to [`report`].
struct Caller<F> {
    progress: F,
    /// Panic of the function, which must not go through the library.
    panic: Option<Box<dyn Any + Send>>,
}

fn ptr_of<F>(caller: &mut Caller<F>) -> *mut Caller<F> {
    caller
}

/// Returns [`report`] for the type of a caller, which has no name.
fn function_for<F: FnMut(f64) -> ControlFlow<()>>(
    _: &Caller<F>,
) -> unsafe extern "C" fn(*mut c_void, u64, u64) -> bool {
    report::<F>
}

/// # Safety
///
/// `context` must be a valid `Caller<F>` that nothing else uses.
unsafe extern "C" fn report<F: FnMut(f64) -> ControlFlow<()>>(context: *mut c_void, done: u64, total: u64) -> bool {
    // SAFETY: Same contract.
    let caller = unsafe { &mut *context.cast::<Caller<F>>() };
    if caller.panic.is_some() {
        return false;
    }
    let progress = if total == 0 {
        0.0
    } else {
        (done as f64 / total as f64).min(1.0)
    };
    match catch_unwind(AssertUnwindSafe(|| (caller.progress)(progress))) {
        Ok(flow) => flow.is_continue(),
        Err(panic) => {
            caller.panic = Some(panic);
            false
        }
    }
}

fn c_path(path: &Path) -> Result<CString, ConverterError> {
    let path = path.to_str().and_then(|path| CString::new(path).ok());
    path.ok_or(ConverterError::File(WebmError::BadArgument))
}

fn accepted(is_accepted: bool) -> Result<(), ConverterError> {
    if is_accepted {
        Ok(())
    } else {
        Err(ConverterError::File(WebmError::BadArgument))
    }
}
