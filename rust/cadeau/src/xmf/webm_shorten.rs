//! Copies WebM recordings without the time where nothing happens.

use std::path::Path;
use std::time::Duration;

use xmf_sys::{XmfWebMPart, XmfWebM_ShortenFile, XMF_WEBM_SHORTEN_QUIET_SOUND};

use crate::xmf::webm::{nanoseconds, WebmError};
use crate::xmf::webm_edit::to_c_path;

/// More than the parts of a day with pauses of 2 seconds.
const CAPACITY: u32 = 50_000;

/// What counts as silence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WebmSilence {
    /// Only digital silence, which is what the recorder writes when it gets no sound. A microphone always has some noise, so
    /// its recordings hardly get shorter.
    #[default]
    Digital,
    /// Also sound below -60 dBFS. This is for microphones with a noise below about -70 dBFS: with more noise, nothing is
    /// silent. A voice whose loudest parts are below -45 dBFS can lose words.
    Quiet,
}

/// Part of a recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct WebmPart {
    pub start: Duration,
    pub end: Duration,
}

/// Parts of a recording that are not in its copy.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct WebmRemovedParts {
    /// In order, with their times in the recording.
    pub parts: Vec<WebmPart>,
}

impl WebmRemovedParts {
    /// Converts a time of the copy to the time in the recording.
    #[must_use]
    pub fn original_time(&self, time: Duration) -> Duration {
        let mut time = time;
        for part in &self.parts {
            if time < part.start {
                break;
            }
            time += part.end - part.start;
        }
        time
    }
}

/// Copies a file without the time where nothing happens. The frames are copied, and not encoded again.
///
/// A part is still when the picture does not change, there is no sound, no event happens and no text starts or ends. When it is
/// longer than `max_pause`, only that much of it stays, and at least 100 ms. What changes is never left out, and the sound stays
/// together with the picture. Texts and chapters move too.
///
/// The pictures of the silent parts are decoded and compared, which takes time. Very faint changes, of about 6 levels of 255, are
/// not seen. This is also true for a slow fade: it stays, but each step of about 6 levels takes `max_pause` at most.
///
/// The output cannot be the input. After an error, it can be incomplete.
///
/// # Errors
///
/// [`WebmError::Nothing`] means that there is no frame, [`WebmError::Encoded`] that a track is compressed or encrypted, and
/// [`WebmError::BadArgument`] that `max_pause` is 0. [`WebmError::Unexpected`] is also the result of more than 50,000 parts; the
/// copy is complete then.
pub fn webm_shorten(
    input: impl AsRef<Path>,
    output: impl AsRef<Path>,
    max_pause: Duration,
    silence: WebmSilence,
) -> Result<WebmRemovedParts, WebmError> {
    let input = to_c_path(input.as_ref())?;
    let output = to_c_path(output.as_ref())?;
    let flags = match silence {
        WebmSilence::Digital => 0,
        WebmSilence::Quiet => XMF_WEBM_SHORTEN_QUIET_SOUND,
    };
    let mut parts = vec![XmfWebMPart { start: 0, end: 0 }; CAPACITY as usize];
    // SAFETY: The paths are null-terminated, and there is room for the parts.
    let result = unsafe {
        XmfWebM_ShortenFile(
            input.as_ptr(),
            output.as_ptr(),
            nanoseconds(max_pause),
            flags,
            parts.as_mut_ptr(),
            CAPACITY,
        )
    };
    let count = usize::try_from(WebmError::check(result)?).map_err(|_| WebmError::Unexpected)?;
    let parts = parts.get(..count).ok_or(WebmError::Unexpected)?;
    let to_part = |part: &XmfWebMPart| WebmPart {
        start: Duration::from_nanos(part.start),
        end: Duration::from_nanos(part.end),
    };
    Ok(WebmRemovedParts {
        parts: parts.iter().map(to_part).collect(),
    })
}
