//! See `XmfConverter.h`.

use core::ffi::{c_char, c_int, c_void};
use core::num::NonZeroUsize;
use core::ops::ControlFlow;
use core::ptr;

use xmf_media::{Container, Converter, ConverterSettings, Losses, Progress, VideoCodec};

use crate::codec::codec_from_c;
use crate::media_error::{rewrite_code, to_code};
use crate::webm_types::{ERROR_ARGUMENT, ERROR_INTERNAL};
use crate::{guard, path};

/// Function that receives the progress, and returns `false` to cancel.
pub type XmfConverterProgress = Option<unsafe extern "C" fn(context: *mut c_void, done: u64, total: u64) -> bool>;

/// Returns a function that calls the one of the application, if there is one.
///
/// # Safety
///
/// While the result is in use, it must be possible to call `progress` with `context` on this thread. It must not unwind.
pub(crate) unsafe fn to_callback(
    progress: XmfConverterProgress,
    context: *mut c_void,
) -> impl FnMut(Progress) -> ControlFlow<()> {
    move |part| {
        // SAFETY: The caller guarantees that this is possible.
        let goes_on = progress.map_or(true, |progress| unsafe { progress(context, part.done, part.total) });
        if goes_on {
            ControlFlow::Continue(())
        } else {
            ControlFlow::Break(())
        }
    }
}

/// Encodes the video of a recording again.
#[derive(Debug)]
pub struct XmfConverter {
    converter: Converter,
    settings: ConverterSettings,
}

/// Returns a combination of values of `XmfConverterLoss`.
fn losses_to_c(losses: Losses) -> u32 {
    let flags = [
        (losses.sound, 1),
        (losses.text, 2),
        (losses.chapters, 4),
        (losses.tags, 8),
        (losses.other_video, 16),
        (losses.transparency, 32),
        (losses.colors, 64),
        (losses.attachments, 128),
    ];
    flags.iter().filter(|(is_lost, _)| *is_lost).map(|(_, flag)| flag).sum()
}

/// Changes the settings if the value is right. Returns whether it is.
///
/// # Safety
///
/// `converter` must be null or valid, and not be in use elsewhere.
unsafe fn set(converter: *mut XmfConverter, is_right: bool, change: impl FnOnce(&mut ConverterSettings)) -> bool {
    // SAFETY: Same contract.
    match unsafe { converter.as_mut() } {
        Some(converter) if is_right => {
            change(&mut converter.settings);
            true
        }
        _ => false,
    }
}

/// Opens a file. Returns null after an error.
///
/// # Safety
///
/// `input_path` must be null or a null-terminated string. `error` must be null or writable.
#[no_mangle]
pub unsafe extern "C" fn XmfConverter_Open(input_path: *const c_char, error: *mut c_int) -> *mut XmfConverter {
    let result = guard(Err(ERROR_INTERNAL), || {
        // SAFETY: Same contract.
        let path = unsafe { path::from_c(input_path) }.ok_or(ERROR_ARGUMENT)?;
        let converter = Converter::open(path).map_err(|error| to_code(&error))?;
        let settings = ConverterSettings::new(VideoCodec::Vp8);
        Ok(Box::into_raw(Box::new(XmfConverter { converter, settings })))
    });
    let (converter, code) = match result {
        Ok(converter) => (converter, 0),
        Err(code) => (ptr::null_mut(), code),
    };
    if !error.is_null() {
        // SAFETY: The caller guarantees that it is writable.
        unsafe { error.write(code) };
    }
    converter
}

/// Closes the file and frees the converter.
///
/// # Safety
///
/// `converter` must be null or come from [`XmfConverter_Open`]. It cannot be used any more.
#[no_mangle]
pub unsafe extern "C" fn XmfConverter_Close(converter: *mut XmfConverter) {
    if !converter.is_null() {
        guard((), || {
            // SAFETY: The caller gives back the box that `XmfConverter_Open` returned.
            drop(unsafe { Box::from_raw(converter) });
        });
    }
}

/// Chooses the new codec. Returns `false` if it is unknown.
///
/// # Safety
///
/// `converter` must be null or valid, and not be in use elsewhere.
#[no_mangle]
pub unsafe extern "C" fn XmfConverter_SetCodec(converter: *mut XmfConverter, codec: u32) -> bool {
    let Some(codec) = codec_from_c(codec) else {
        return false;
    };
    // SAFETY: Same contract.
    unsafe { set(converter, true, |settings| settings.codec = codec.video()) }
}

/// Chooses the format of the new file, as a value of `XmfConverterFormat`. Returns `false` if it is unknown.
///
/// # Safety
///
/// `converter` must be null or valid, and not be in use elsewhere.
#[no_mangle]
pub unsafe extern "C" fn XmfConverter_SetFormat(converter: *mut XmfConverter, format: u32) -> bool {
    let container = match format {
        0 => None,
        1 => Some(Container::WebM),
        2 => Some(Container::Mp4),
        3 => Some(Container::Matroska),
        _ => return false,
    };
    // SAFETY: Same contract.
    unsafe { set(converter, true, |settings| settings.container = container) }
}

/// Sets the quality, from 1 to 10. Returns `false` for another value.
///
/// # Safety
///
/// `converter` must be null or valid, and not be in use elsewhere.
#[no_mangle]
pub unsafe extern "C" fn XmfConverter_SetQuality(converter: *mut XmfConverter, quality: u32) -> bool {
    // SAFETY: Same contract.
    unsafe {
        set(converter, (1..=10).contains(&quality), |settings| {
            settings.quality = quality
        })
    }
}

/// Sets the frame rate that the bitrate is for. Returns `false` for 0.
///
/// # Safety
///
/// `converter` must be null or valid, and not be in use elsewhere.
#[no_mangle]
pub unsafe extern "C" fn XmfConverter_SetFrameRate(converter: *mut XmfConverter, frame_rate: u32) -> bool {
    // SAFETY: Same contract.
    unsafe { set(converter, frame_rate != 0, |settings| settings.frame_rate = frame_rate) }
}

/// Sets the longest time between key frames, in milliseconds. Returns `false` for 0.
///
/// # Safety
///
/// `converter` must be null or valid, and not be in use elsewhere.
#[no_mangle]
pub unsafe extern "C" fn XmfConverter_SetKeyFrameInterval(converter: *mut XmfConverter, interval: u32) -> bool {
    // SAFETY: Same contract.
    unsafe {
        set(converter, interval != 0, |settings| {
            settings.key_frame_interval = interval
        })
    }
}

/// Sets the largest number of threads, from 1 to 8, or 0 to choose it. Returns `false` for another value.
///
/// # Safety
///
/// `converter` must be null or valid, and not be in use elsewhere.
#[no_mangle]
pub unsafe extern "C" fn XmfConverter_SetThreads(converter: *mut XmfConverter, threads: u32) -> bool {
    let number = usize::try_from(threads).ok().and_then(NonZeroUsize::new);
    // SAFETY: Same contract.
    unsafe { set(converter, threads <= 8, |settings| settings.threads = number) }
}

/// Returns what the new file cannot have, as values of `XmfConverterLoss`.
///
/// # Safety
///
/// `converter` must be null or valid, and not be in use elsewhere. `output_path` must be null or a null-terminated string.
#[no_mangle]
pub unsafe extern "C" fn XmfConverter_GetLosses(converter: *const XmfConverter, output_path: *const c_char) -> u32 {
    // SAFETY: Same contract.
    let converter = unsafe { converter.as_ref() };
    guard(0, || {
        // SAFETY: Same contract.
        let path = unsafe { path::from_c(output_path) };
        converter.map_or(0, |XmfConverter { converter, settings }| {
            let container = settings
                .container
                .unwrap_or_else(|| Container::for_output(path.as_deref(), settings.codec));
            losses_to_c(converter.losses(settings.codec, container))
        })
    })
}

/// Writes the new file. Returns 0 or an error.
///
/// # Safety
///
/// `converter` must be null or valid, and not be in use elsewhere, nor by `progress`. `output_path` must be null or a
/// null-terminated string. It must be possible to call `progress` with `context` on this thread, and it must not unwind.
#[no_mangle]
pub unsafe extern "C" fn XmfConverter_Run(
    converter: *mut XmfConverter,
    output_path: *const c_char,
    progress: XmfConverterProgress,
    context: *mut c_void,
) -> c_int {
    // SAFETY: Same contract.
    let converter = unsafe { converter.as_mut() };
    guard(ERROR_INTERNAL, || {
        // SAFETY: Same contract.
        let path = unsafe { path::from_c(output_path) };
        let (Some(converter), Some(path)) = (converter, path) else {
            return ERROR_ARGUMENT;
        };
        // SAFETY: Same contract.
        let progress = unsafe { to_callback(progress, context) };
        let result = converter.converter.run(path, converter.settings, progress);
        result.map_or_else(|error| rewrite_code(&error), |()| 0)
    })
}

/// Returns how many pictures the last run could not decode.
///
/// # Safety
///
/// `converter` must be null or valid, and not be in use elsewhere.
#[no_mangle]
pub unsafe extern "C" fn XmfConverter_GetLostPictures(converter: *const XmfConverter) -> u64 {
    // SAFETY: Same contract.
    unsafe { converter.as_ref() }.map_or(0, |converter| converter.converter.lost_pictures())
}
