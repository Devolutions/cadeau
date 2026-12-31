//! Makes small pictures of recordings.

use core::fmt;
use std::ffi::{c_int, CStr, CString};
use std::path::Path;
use std::slice;
use std::time::Duration;

use xmf_sys::{
    XmfImage_SaveFile, XmfPreview, XmfPreviewPicture, XmfPreview_Close, XmfPreview_GetDuration,
    XmfPreview_GetFirstPicture, XmfPreview_GetPicture, XmfPreview_Open, XmfPreview_OpenWithKey, XmfPreview_SaveClip,
    XMF_PREVIEW_EXACT, XMF_PREVIEW_KEY_FRAME,
};

use crate::xmf::decoder::DecodeError;
use crate::xmf::image::ImageError;
use crate::xmf::webm::{nanoseconds, WebmError};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewError {
    /// About the file. [`WebmError::NoVideo`] means that it has no picture yet, or only sound.
    File(WebmError),
    /// About its pictures.
    Picture(DecodeError),
}

impl std::error::Error for PreviewError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::File(error) => Some(error),
            Self::Picture(error) => Some(error),
        }
    }
}

impl fmt::Display for PreviewError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::File(_) => "failed to read the recording",
            Self::Picture(_) => "failed to decode the picture",
        })
    }
}

impl PreviewError {
    fn check(result: c_int) -> Result<(), Self> {
        if (-1199..=-1101).contains(&result) {
            DecodeError::check(result).map_err(Self::Picture)?;
        } else {
            WebmError::check(result).map_err(Self::File)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PreviewMode {
    /// The last keyframe at or before the time. This is fast, but it can be some seconds earlier.
    #[default]
    KeyFrame,
    /// What the screen shows at this time. All the pictures since the keyframe are decoded, which can take much longer.
    Exact,
}

/// Largest size of a picture. The picture keeps its shape, and is never larger than in the recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PreviewLimits {
    /// `None` for no limit. 0 is not possible.
    pub max_width: Option<u32>,
    /// Same for the height.
    pub max_height: Option<u32>,
}

impl PreviewLimits {
    /// The picture fits in a rectangle of this size.
    pub fn new(max_width: u32, max_height: u32) -> Self {
        Self {
            max_width: Some(max_width),
            max_height: Some(max_height),
        }
    }

    /// Values for C, where 0 is no limit.
    fn to_raw(self) -> Result<(u32, u32), PreviewError> {
        let limit = |max: Option<u32>| match max {
            Some(0) => Err(PreviewError::File(WebmError::BadArgument)),
            _ => Ok(max.unwrap_or(0)),
        };
        Ok((limit(self.max_width)?, limit(self.max_height)?))
    }
}

/// Picture of a [`Preview`].
#[derive(Clone, Copy)]
pub struct PreviewPicture<'a> {
    pub width: u32,
    pub height: u32,
    /// Bytes between the starts of two rows.
    pub step: u32,
    /// Time at which the recording starts to show it.
    pub time: Duration,
    /// Pixels of 4 bytes: blue, green, red and 255.
    pub data: &'a [u8],
}

impl fmt::Debug for PreviewPicture<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreviewPicture")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("time", &self.time)
            .finish_non_exhaustive()
    }
}

impl PreviewPicture<'_> {
    /// # Safety
    ///
    /// The structure must come from a call that succeeded, and its preview must not change during `'a`.
    unsafe fn from_raw(picture: &XmfPreviewPicture) -> Self {
        Self {
            width: picture.width,
            height: picture.height,
            step: picture.step,
            time: Duration::from_nanos(picture.time),
            // SAFETY: The picture has this many rows, and is valid until the next change.
            data: unsafe { slice::from_raw_parts(picture.data, picture.height as usize * picture.step as usize) },
        }
    }

    /// Saves the picture. The extension chooses the format: PNG, WebP or BMP.
    pub fn save_file(&self, path: impl AsRef<Path>) -> Result<(), ImageError> {
        let row = u64::from(self.width) * 4;
        let len = u64::from(self.height).saturating_sub(1) * u64::from(self.step) + row;
        if self.width == 0 || self.height == 0 || u64::from(self.step) < row || (self.data.len() as u64) < len {
            return Err(ImageError::BadArgument { name: "data" });
        }
        let path = path.as_ref().to_str().and_then(|path| CString::new(path).ok());
        let path = path.ok_or(ImageError::BadArgument { name: "path" })?;
        // SAFETY: The path is a null-terminated string, and the rows are all in the data.
        let is_saved =
            unsafe { XmfImage_SaveFile(path.as_ptr(), self.data.as_ptr(), self.width, self.height, self.step) };
        is_saved.then_some(()).ok_or(ImageError::OperationFailed)
    }
}

/// Makes small pictures of a recording: a thumbnail, or several pictures spread over its duration.
///
/// It reads the first video track of a WebM or MP4 file. The file can be a recording that is still being written: the preview
/// then has what was there when it was opened. After an error, it can still be used for other times.
///
/// # Examples
///
/// ```no_run
/// use std::time::Duration;
///
/// use cadeau::xmf::preview::{Preview, PreviewLimits, PreviewMode};
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let mut preview = Preview::open("recording.webm")?;
/// let limits = PreviewLimits::new(320, 180);
/// preview.first_picture(limits)?.save_file("thumbnail.png")?;
///
/// // Ten pictures over the whole recording.
/// for index in 0..10 {
///     let time = preview.duration().unwrap_or_default() * index / 10;
///     let picture = preview.picture(time, PreviewMode::KeyFrame, limits)?;
///     picture.save_file(format!("{index}.png"))?;
/// }
///
/// // The same as a video of 6 seconds.
/// preview.save_clip("preview.webm", 12, Duration::from_millis(500), limits)?;
/// # Ok(())
/// # }
/// ```
#[derive(Debug)]
pub struct Preview {
    // INVARIANT: A valid pointer returned by `XmfPreview_Open` or `XmfPreview_OpenWithKey`, which is owned.
    ptr: *mut XmfPreview,
}

// SAFETY: A preview can be used from any thread, by one at a time.
unsafe impl Send for Preview {}

impl Preview {
    /// Opens a WebM or MP4 file. Its content tells which one it is, and not its name. Other programs can still write to it.
    ///
    /// [`WebmError::Encoded`] means that the file is encrypted: see [`open_with_key`](Self::open_with_key).
    pub fn open(path: impl AsRef<Path>) -> Result<Self, PreviewError> {
        Self::open_raw(path.as_ref(), |path, error| {
            // SAFETY: The path is a null-terminated string, and the error is writable.
            unsafe { XmfPreview_Open(path.as_ptr(), error) }
        })
    }

    /// Opens an encrypted WebM file. [`WebmReader`](crate::xmf::webm::WebmReader) tells which key it needs.
    ///
    /// The pictures are not encrypted, nor are the images that [`PreviewPicture::save_file`] saves: do not put them where others can
    /// see them. [`save_clip`](Self::save_clip) encrypts the clip with the key of the recording, and gives it the same ID.
    ///
    /// This does not tell whether the key is right. The first picture or clip does, with [`WebmError::WrongKey`]. The key is not
    /// used if the video is not encrypted: clips are then not encrypted.
    pub fn open_with_key(path: impl AsRef<Path>, key: &[u8; 16]) -> Result<Self, PreviewError> {
        Self::open_raw(path.as_ref(), |path, error| {
            // SAFETY: The path is a null-terminated string, the key has 16 bytes, and the error is writable.
            unsafe { XmfPreview_OpenWithKey(path.as_ptr(), key.as_ptr(), error) }
        })
    }

    /// `open` returns null, or a preview that nothing else has.
    fn open_raw(path: &Path, open: impl FnOnce(&CStr, &mut c_int) -> *mut XmfPreview) -> Result<Self, PreviewError> {
        let path = path.to_str().and_then(|path| CString::new(path).ok());
        let path = path.ok_or(PreviewError::File(WebmError::BadArgument))?;
        let mut error = 0;
        let ptr = open(&path, &mut error);
        if ptr.is_null() {
            PreviewError::check(error)?;
            return Err(PreviewError::File(WebmError::Unexpected));
        }
        Ok(Self { ptr })
    }

    /// Returns the duration, or `None` if the file does not tell it, such as a WebM recording that is not finished.
    pub fn duration(&self) -> Option<Duration> {
        // SAFETY: The preview is valid.
        let duration = unsafe { XmfPreview_GetDuration(self.ptr) };
        (duration > 0).then_some(Duration::from_nanos(duration))
    }

    /// Makes the picture of a time. Before the first one, this gives the first one, and after the end the last one.
    ///
    /// To make several ones, call this with increasing times: pictures with the same keyframe are then decoded only once.
    pub fn picture(
        &mut self,
        time: Duration,
        mode: PreviewMode,
        limits: PreviewLimits,
    ) -> Result<PreviewPicture<'_>, PreviewError> {
        let mode = match mode {
            PreviewMode::KeyFrame => XMF_PREVIEW_KEY_FRAME,
            PreviewMode::Exact => XMF_PREVIEW_EXACT,
        };
        let (width, height) = limits.to_raw()?;
        let mut picture = XmfPreviewPicture::default();
        // SAFETY: The preview is valid, and the structure has its size.
        let result = unsafe { XmfPreview_GetPicture(self.ptr, nanoseconds(time), mode, width, height, &mut picture) };
        PreviewError::check(result)?;
        // SAFETY: The call gave this picture, and the next one needs this borrow to end.
        Ok(unsafe { PreviewPicture::from_raw(&picture) })
    }

    /// Makes the first picture that is not empty, for example for a list of recordings.
    ///
    /// A picture is empty when 99 % of it has the same color, or nearly: it is black, for instance, or only has a mouse pointer.
    ///
    /// This looks at the first picture, then at keyframes of the first 2 minutes, 20 at most. If there is no keyframe but the
    /// first one, it looks at the 50 pictures after it instead. If all of them are empty, or damaged, this gives the first good
    /// one.
    pub fn first_picture(&mut self, limits: PreviewLimits) -> Result<PreviewPicture<'_>, PreviewError> {
        let (width, height) = limits.to_raw()?;
        let mut picture = XmfPreviewPicture::default();
        // SAFETY: The preview is valid, and the structure has its size.
        PreviewError::check(unsafe { XmfPreview_GetFirstPicture(self.ptr, width, height, &mut picture) })?;
        // SAFETY: The call gave this picture, and the next one needs this borrow to end.
        Ok(unsafe { PreviewPicture::from_raw(&picture) })
    }

    /// Makes a short silent video of pictures that are spread over the recording, for example to show when the mouse is over an
    /// item of a list. It is a WebM file with VP9.
    ///
    /// It starts with the picture of [`first_picture`](Self::first_picture). The others are keyframes, or exact pictures where
    /// there are not enough keyframes. They all have the size of the first one, rounded down to an even one: those of another
    /// shape are in the middle, on black. Where a picture is damaged, the one before stays.
    ///
    /// With the preview of an encrypted recording, the clip is encrypted with the same key.
    /// [`webm_change_key`](crate::xmf::encryption::webm_change_key) can decrypt it.
    ///
    /// There can be 1 to 1000 pictures, and each one is shown from 20 milliseconds to 1 minute. A file that is already at `path` is
    /// replaced, but it cannot be the recording. After an error in the middle, there is no file.
    pub fn save_clip(
        &mut self,
        path: impl AsRef<Path>,
        count: u32,
        picture_duration: Duration,
        limits: PreviewLimits,
    ) -> Result<(), PreviewError> {
        let path = path.as_ref().to_str().and_then(|path| CString::new(path).ok());
        let path = path.ok_or(PreviewError::File(WebmError::BadArgument))?;
        let (width, height) = limits.to_raw()?;
        let duration = nanoseconds(picture_duration);
        // SAFETY: The preview is valid, and the path is a null-terminated string.
        PreviewError::check(unsafe { XmfPreview_SaveClip(self.ptr, path.as_ptr(), count, duration, width, height) })
    }
}

impl Drop for Preview {
    fn drop(&mut self) {
        // SAFETY: The preview is owned, and not used again.
        unsafe { XmfPreview_Close(self.ptr) };
    }
}
