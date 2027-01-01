//! Encodes the video of recordings again, with another codec.

use core::fmt;
use std::ffi::{c_int, CString};
use std::ops::ControlFlow;
use std::path::Path;
use std::ptr;
use std::time::Duration;

use xmf_sys::{
    XmfConverter, XmfConverter_Close, XmfConverter_GetLosses, XmfConverter_GetLostPictures, XmfConverter_Open,
    XmfConverter_Run, XmfConverter_SetCodec, XmfConverter_SetFormat, XmfConverter_SetFrameRate,
    XmfConverter_SetKeyFrameInterval, XmfConverter_SetQuality, XmfConverter_SetThreads, XMF_CONVERTER_FORMAT_AUTO,
    XMF_CONVERTER_FORMAT_MATROSKA, XMF_CONVERTER_FORMAT_MP4, XMF_CONVERTER_FORMAT_WEBM, XMF_CONVERTER_LOSS_ATTACHMENTS,
    XMF_CONVERTER_LOSS_CHAPTERS, XMF_CONVERTER_LOSS_COLORS, XMF_CONVERTER_LOSS_OTHER_VIDEO, XMF_CONVERTER_LOSS_SOUND,
    XMF_CONVERTER_LOSS_TAGS, XMF_CONVERTER_LOSS_TEXT, XMF_CONVERTER_LOSS_TRANSPARENCY,
};

use crate::xmf::decoder::DecodeError;
use crate::xmf::progress::with_progress;
use crate::xmf::recorder::RecorderCodec;
use crate::xmf::webm::WebmError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ConverterError {
    /// About the recording or the new file. [`WebmError::BadArgument`] is also for a setting that is not possible.
    File(WebmError),
    /// About the pictures. [`DecodeError::Unsupported`] is also for a size that the new codec does not support.
    Picture(DecodeError),
    /// The new file would be WebM with H.264, which is not possible.
    Format,
    /// The function that receives the progress stopped it.
    Cancelled,
}

impl std::error::Error for ConverterError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::File(error) => Some(error),
            Self::Picture(error) => Some(error),
            Self::Format | Self::Cancelled => None,
        }
    }
}

impl fmt::Display for ConverterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::File(_) => "failed to read the recording, or to write the new one",
            Self::Picture(_) => "failed to convert the pictures",
            Self::Format => "WebM files cannot have H.264: use a name that ends with .mp4 or .mkv, or another codec",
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

/// Format of the new file. See [`Converter::set_format`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[non_exhaustive]
pub enum ConverterFormat {
    /// The name of the new file tells it: MP4 for `.mp4` and `.m4v`, WebM for `.webm`, and Matroska for `.mkv`.
    ///
    /// With another name, it is MP4 for H.264, and WebM for the other codecs.
    #[default]
    Auto,
    /// WebM, which cannot have H.264.
    WebM,
    /// MP4. Fewer players know VP8, VP9 and AV1 in MP4 than H.264.
    Mp4,
    /// Matroska, which can have all the codecs.
    ///
    /// It keeps everything that the recording has: several sounds in any codec, all kinds of texts, chapters, tags and attached files.
    /// Browsers and the players of phones often do not play it.
    Matroska,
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
    /// The files that are attached to a Matroska file, or the covers of an MP4 file. Another Matroska file keeps them all. An MP4 file
    /// keeps those that are pictures (JPEG, PNG or BMP), as covers, up to 16 MiB.
    pub attachments: bool,
}

impl ConverterLosses {
    pub(super) fn from_flags(losses: u32) -> Self {
        let has = |flag: u32| losses & flag != 0;
        Self {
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
}

/// Encodes the video of a recording again with another codec, and copies the rest: for example VP8 in WebM to H.264 in MP4, or to
/// AV1 in WebM, MP4 or Matroska.
///
/// It reads a WebM or Matroska file, or an MP4 file, with VP8, VP9, AV1 or H.264. Each picture loses some quality, as with any encoder. All the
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
/// if converter.losses("recording.mp4").sound {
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
    /// Opens a WebM, Matroska or MP4 file. Its content tells which one it is, and not its name.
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

    /// Chooses the new codec. The default is VP8.
    pub fn set_codec(&mut self, codec: RecorderCodec) -> Result<(), ConverterError> {
        // SAFETY: The converter is valid.
        accepted(unsafe { XmfConverter_SetCodec(self.ptr, codec.to_raw()) })
    }

    /// Chooses the format of the new file, whatever its name is. The default is [`ConverterFormat::Auto`].
    pub fn set_format(&mut self, format: ConverterFormat) -> Result<(), ConverterError> {
        let format = match format {
            ConverterFormat::Auto => XMF_CONVERTER_FORMAT_AUTO,
            ConverterFormat::WebM => XMF_CONVERTER_FORMAT_WEBM,
            ConverterFormat::Mp4 => XMF_CONVERTER_FORMAT_MP4,
            ConverterFormat::Matroska => XMF_CONVERTER_FORMAT_MATROSKA,
        };
        // SAFETY: The converter is valid.
        accepted(unsafe { XmfConverter_SetFormat(self.ptr, format) })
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

    /// Sets the largest number of threads, from 1 to 8, or 0 to choose it, which is the default: half of the processors, and fewer for
    /// very large pictures. The new file is the same with any number.
    ///
    /// Each thread converts a part of the recording, of at least one minute, which starts at a keyframe. So a short recording, or one
    /// with few keyframes, uses fewer threads. Each one needs memory: about 60 MB for pictures of 1920x1200, and 220 MB in 4K.
    pub fn set_threads(&mut self, threads: u32) -> Result<(), ConverterError> {
        // SAFETY: The converter is valid.
        accepted(unsafe { XmfConverter_SetThreads(self.ptr, threads) })
    }

    /// Tells what the new file cannot have, for the codec and the format that are set.
    ///
    /// `path` is the one that [`run`](Self::run) will get, since its name can tell the format. The file does not have to exist.
    ///
    /// MP4 files can have one sound, which must be in Opus, the events, and the tags about the whole file. They cannot have the
    /// rest, such as chapters and subtitles. From an MP4 file, only the same can be copied, also to WebM. Old Apple devices do not
    /// play Opus in MP4 files: they show the video without sound, and this is not a loss here.
    ///
    /// WebM files cannot have attached files or covers, nor subtitles of another kind than WebVTT, such as SRT. Matroska files can have all
    /// this: they only lose the transparency, some of the colors, and the tracks of an MP4 file that have no place there.
    ///
    /// This only looks at the headers and at the first picture. So it does not tell that MP4 files cannot have events of more than
    /// 65,535 bytes with their kind: the end of the text is cut, and an event whose kind is too long is left out.
    pub fn losses(&self, path: impl AsRef<Path>) -> ConverterLosses {
        // `run` refuses the paths that are not possible.
        let path = c_path(path.as_ref()).ok();
        let path = path.as_ref().map_or(ptr::null(), |path| path.as_ptr());
        // SAFETY: The converter is valid, and the path is null or a null-terminated string.
        let losses = unsafe { XmfConverter_GetLosses(self.ptr, path) };
        ConverterLosses::from_flags(losses)
    }

    /// Writes the new file, and returns how many pictures of the recording could not be decoded. This can take minutes.
    ///
    /// These pictures are left out, with those that need them, and the one before stays on the screen.
    ///
    /// The new file appears when it is complete: until then, it is in the same folder with `.part` after its name. After an error,
    /// there is no new file, and one that was there before is the same. It cannot be the recording.
    ///
    /// The end of the name can tell the format, see [`ConverterFormat`]. H.264 in WebM gives [`ConverterError::Format`], and nothing
    /// is written.
    ///
    /// `progress` receives a number from 0 to 1 several times per second. [`ControlFlow::Break`] stops the conversion with
    /// [`ConverterError::Cancelled`].
    pub fn run(
        &mut self,
        path: impl AsRef<Path>,
        progress: impl FnMut(f64) -> ControlFlow<()>,
    ) -> Result<u64, ConverterError> {
        let path = c_path(path.as_ref())?;
        let result = with_progress(progress, |function, context| {
            // SAFETY: The converter is valid, and the path is a null-terminated string. The function can be called with the context.
            unsafe { XmfConverter_Run(self.ptr, path.as_ptr(), Some(function), context) }
        });
        ConverterError::check(result).map_err(|error| match error {
            // The other arguments are always right.
            ConverterError::File(WebmError::BadArgument) => ConverterError::Format,
            error => error,
        })?;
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
