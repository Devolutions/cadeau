//! Hides parts of finished recordings.

use core::fmt;
use std::ffi::{c_int, CString};
use std::ops::{ControlFlow, Range};
use std::path::Path;
use std::time::Duration;

use xmf_sys::{
    XmfRedactArea, XmfRedactor, XmfRedactor_AddArea, XmfRedactor_Close, XmfRedactor_DropTracks,
    XmfRedactor_DropTransparency, XmfRedactor_GetLostPictures, XmfRedactor_GetRemainingTexts, XmfRedactor_Open,
    XmfRedactor_RemoveTags, XmfRedactor_RemoveTexts, XmfRedactor_Run, XmfRedactor_SilenceSound, XMF_REDACT_BLACK,
    XMF_REDACT_BLUR_NOT_SAFE, XMF_REDACT_SQUARES_NOT_SAFE,
};

use crate::xmf::decoder::DecodeError;
use crate::xmf::progress::with_progress;
use crate::xmf::webm::{nanoseconds, WebmError};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum RedactorError {
    /// About the recording or the copy. [`WebmError::BadArgument`] is also for an area or a time that is not in the recording, and
    /// [`WebmError::Nothing`] means that there is nothing to hide.
    File(WebmError),
    /// About the pictures or the sound. [`DecodeError::Unsupported`] is also for those that cannot be encoded again, for example with more than
    /// 8 bits.
    Picture(DecodeError),
    /// The function that receives the progress stopped it.
    Cancelled,
    /// An area is not black in the copy, or some sound is not silent. The copy was removed.
    NotHidden,
}

impl std::error::Error for RedactorError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::File(error) => Some(error),
            Self::Picture(error) => Some(error),
            Self::Cancelled | Self::NotHidden => None,
        }
    }
}

impl fmt::Display for RedactorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::File(_) => "failed to read the recording, or to write the copy",
            Self::Picture(_) => "failed to change the pictures or the sound",
            Self::Cancelled => "the work was cancelled",
            Self::NotHidden => "an area, some sound or a text is not hidden in the copy",
        })
    }
}

impl RedactorError {
    fn check(result: c_int) -> Result<(), Self> {
        if (-1199..=-1101).contains(&result) {
            DecodeError::check(result).map_err(Self::Picture)?;
        } else {
            WebmError::check(result).map_err(|error| match error {
                WebmError::Cancelled => Self::Cancelled,
                WebmError::NotHidden => Self::NotHidden,
                error => Self::File(error),
            })?;
        }
        Ok(())
    }
}

/// What replaces the content of an area. Only black is for a secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum RedactStyle {
    /// Nothing of the content stays.
    #[default]
    Black,
    /// The content is blurred. This is not safe: a simple program found the right one of 5000 passwords each time. It is
    /// for how the picture looks, where the content is no secret. No picture is left out for it.
    BlurNotSafe,
    /// The content becomes squares of 16 pixels. This is not safe either.
    SquaresNotSafe,
}

impl RedactStyle {
    fn code(self) -> u32 {
        match self {
            Self::Black => XMF_REDACT_BLACK,
            Self::BlurNotSafe => XMF_REDACT_BLUR_NOT_SAFE,
            Self::SquaresNotSafe => XMF_REDACT_SQUARES_NOT_SAFE,
        }
    }
}

/// Area to hide during a time. See [`Redactor::add_area`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RedactArea {
    /// In pixels of the pictures, from the left.
    pub x: u32,
    /// In pixels of the pictures, from the top.
    pub y: u32,
    pub width: u32,
    pub height: u32,
    /// The end can be [`Duration::MAX`], for all the rest.
    pub time: Range<Duration>,
    /// Width and height of the pictures that the area is for, when it is not the size that the file tells, which is the first one.
    ///
    /// The size can change during a recording. Pictures of another size become entirely black during this time, since the area has no
    /// meaning there. When the size changes in the middle, add an area for each part of the time.
    pub picture_size: Option<(u32, u32)>,
    /// Where areas have a part in common, black wins.
    pub style: RedactStyle,
}

/// What [`Redactor::run`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct RedactSummary {
    /// Events, subtitles and chapters of the time of an area that are still in the copy. They can tell what is hidden.
    pub remaining_texts: u64,
    /// Pictures that could not be decoded. They are not in the copy, and the one before stays on the screen.
    pub lost_pictures: u64,
}

/// Hides parts of a finished recording in a copy: areas of the pictures, sound, texts and tags. This is for example for a password that was
/// on the screen.
///
/// It reads a WebM, Matroska or MP4 file, and the copy has the same format. The areas become black before the pictures are encoded again, so the
/// copy does not have what was there. Only the parts around these times are encoded again, with a little loss. The rest is copied without
/// a change. Only a copy without them can be made of MP4 files with sound in AAC, subtitles, chapters or covers, and of Matroska files with
/// attached files or SRT subtitles, see [`Redactor::drop_tracks`].
///
/// An area is hidden longer than asked, never shorter: for whole pictures, since a picture stays on the screen until the next one, and
/// from 100 ms before.
///
/// During this time, pictures where nothing changes outside of the areas are left out, except key frames: when somebody types a
/// password, their number would tell its length. Faint changes, such as a highlight under the mouse, are only shown with the next
/// picture.
///
/// # What this does not hide
///
/// - The original file, which does not change. Delete it if nobody must see it, with the thumbnails, clips and copies made before.
/// - The same content somewhere else: at another time or place on the screen, in the sound, and in the texts, unless they are removed.
/// - When something else changes on the screen at the same time. A few pictures can also stay on a still screen,
///   and more in a VP8 recording of the lowest quality.
/// - What the hidden content changed around it. The rest of these pictures was encoded a little differently, in a way that cannot be
///   seen. Somebody who has the exact screen could try passwords until everything is the same.
///
/// # Examples
///
/// ```no_run
/// use std::ops::ControlFlow;
/// use std::time::Duration;
///
/// use cadeau::xmf::redactor::{RedactArea, Redactor};
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let mut redactor = Redactor::open("recording.webm")?;
/// redactor.add_area(&RedactArea {
///     x: 100,
///     y: 200,
///     width: 300,
///     height: 40,
///     time: Duration::from_secs(5)..Duration::from_secs(9),
///     ..RedactArea::default()
/// })?;
/// let summary = redactor.run("redacted.webm", |_| ControlFlow::Continue(()))?;
/// if summary.remaining_texts > 0 {
///     println!("Some texts of this time are still there.");
/// }
/// # Ok(())
/// # }
/// ```
#[derive(Debug)]
pub struct Redactor {
    // INVARIANT: A valid pointer returned by `XmfRedactor_Open`, which is owned.
    ptr: *mut XmfRedactor,
}

// SAFETY: A redactor can be used from any thread, by one at a time.
unsafe impl Send for Redactor {}

impl Redactor {
    /// Opens a WebM or MP4 file. Its content tells which one it is, and not its name.
    ///
    /// # Errors
    ///
    /// Fails if the file cannot be read, or if something of it would be lost: when it is encrypted, and when it has several
    /// videos.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, RedactorError> {
        let path = c_path(path.as_ref())?;
        let mut error = 0;
        // SAFETY: The path is a null-terminated string, and the error is writable.
        let ptr = unsafe { XmfRedactor_Open(path.as_ptr(), &mut error) };
        if ptr.is_null() {
            RedactorError::check(error)?;
            return Err(RedactorError::File(WebmError::Unexpected));
        }
        Ok(Self { ptr })
    }

    /// Hides an area during a time. It grows to even positions, so it can be a little larger.
    ///
    /// # Errors
    ///
    /// Fails if the area is empty or not entirely in the pictures, or if the time is empty or starts after the end of the recording:
    /// nothing would be hidden there.
    pub fn add_area(&mut self, area: &RedactArea) -> Result<(), RedactorError> {
        let (picture_width, picture_height) = match area.picture_size {
            // This would mean the size of the file.
            Some((0, 0)) => return Err(RedactorError::File(WebmError::BadArgument)),
            size => size.unwrap_or_default(),
        };
        let area = XmfRedactArea {
            style: area.style.code(),
            x: area.x,
            y: area.y,
            width: area.width,
            height: area.height,
            picture_width,
            picture_height,
            start: nanoseconds(area.time.start),
            end: nanoseconds(area.time.end),
            ..XmfRedactArea::default()
        };
        // SAFETY: The redactor and the area are valid.
        RedactorError::check(unsafe { XmfRedactor_AddArea(self.ptr, &area) })
    }

    /// Replaces the sound of a time by silence. The rest of the sound is copied without a change.
    ///
    /// It is silent for longer than asked, never shorter: usually up to 40 ms before and after. Nothing happens if there is no sound at
    /// that time.
    ///
    /// # Errors
    ///
    /// Fails if the time is empty or starts after the end of the recording, and with [`DecodeError::Unsupported`] if the file has other
    /// sound than Opus with one or two channels, such as Vorbis. Nothing is then silent.
    pub fn silence_sound(&mut self, time: Range<Duration>) -> Result<(), RedactorError> {
        // SAFETY: The redactor is valid.
        RedactorError::check(unsafe {
            XmfRedactor_SilenceSound(self.ptr, nanoseconds(time.start), nanoseconds(time.end))
        })
    }

    /// Removes the events, subtitles and chapters of a time, also those that only have a part in it, and from 100 ms before.
    ///
    /// Without this, they stay, and [`RedactSummary::remaining_texts`] counts those of the time of an area.
    pub fn remove_texts(&mut self, time: Range<Duration>) -> Result<(), RedactorError> {
        // SAFETY: The redactor is valid.
        RedactorError::check(unsafe {
            XmfRedactor_RemoveTexts(self.ptr, nanoseconds(time.start), nanoseconds(time.end))
        })
    }

    /// Removes the title of the file and all its tags, which have no time. The names of the tracks stay.
    pub fn remove_tags(&mut self) {
        // SAFETY: The redactor is valid.
        unsafe { XmfRedactor_RemoveTags(self.ptr) };
    }

    /// Accepts to lose the transparency of the pictures. Without this, [`run`](Self::run) fails if there is an area and the pictures are
    /// transparent.
    ///
    /// This is not needed for a file that only says that it is transparent, as when a browser records a canvas: [`run`](Self::run) first
    /// looks at all the pictures.
    ///
    /// The colors of the transparent pixels can then be seen, if the recording has some.
    pub fn drop_transparency(&mut self) {
        // SAFETY: The redactor is valid.
        unsafe { XmfRedactor_DropTransparency(self.ptr) };
    }

    /// Accepts that the copy of a file of another program does not have all its sound and texts. Without this, [`run`](Self::run) fails
    /// when an MP4 file has sound in another codec than Opus, such as AAC, a second sound, subtitles, chapters or covers, which can show
    /// what has to be hidden. It also does when a Matroska file has attached files, or texts that WebM does not have, such as SRT.
    pub fn drop_tracks(&mut self) {
        // SAFETY: The redactor is valid.
        unsafe { XmfRedactor_DropTracks(self.ptr) };
    }

    /// Writes the copy, then reads it again to check that the black areas are black, and that the sound is silent. This can take minutes.
    ///
    /// The copy appears when it is complete and right: until then, it is in the same folder with `.part` after its name. After an error,
    /// there is no copy, and a file that was there before is the same. It cannot be the recording.
    ///
    /// `progress` receives a number from 0 to 1 several times per second. [`ControlFlow::Break`] stops with
    /// [`RedactorError::Cancelled`].
    pub fn run(
        &mut self,
        path: impl AsRef<Path>,
        progress: impl FnMut(f64) -> ControlFlow<()>,
    ) -> Result<RedactSummary, RedactorError> {
        let path = c_path(path.as_ref())?;
        let result = with_progress(progress, |function, context| {
            // SAFETY: The redactor is valid, and the path is a null-terminated string. The function can be called with the context.
            unsafe { XmfRedactor_Run(self.ptr, path.as_ptr(), Some(function), context) }
        });
        RedactorError::check(result)?;
        Ok(RedactSummary {
            // SAFETY: The redactor is valid.
            remaining_texts: unsafe { XmfRedactor_GetRemainingTexts(self.ptr) },
            // SAFETY: The redactor is valid.
            lost_pictures: unsafe { XmfRedactor_GetLostPictures(self.ptr) },
        })
    }
}

impl Drop for Redactor {
    fn drop(&mut self) {
        // SAFETY: The redactor is owned, and not used again.
        unsafe { XmfRedactor_Close(self.ptr) };
    }
}

fn c_path(path: &Path) -> Result<CString, RedactorError> {
    let path = path.to_str().and_then(|path| CString::new(path).ok());
    path.ok_or(RedactorError::File(WebmError::BadArgument))
}
