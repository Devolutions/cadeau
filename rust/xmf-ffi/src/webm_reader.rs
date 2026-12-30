//! See `XmfWebMReader.h`.

use core::ffi::{c_char, c_int};
use core::ptr;
use std::ffi::CString;
use std::fs::File;

use xmf_webm::{CodecId, ParseError, Reader, Track, TrackSettings};

use crate::webm_types::{
    checked_size, ERROR_ARGUMENT, ERROR_INCOMPLETE_FILE, ERROR_INTERNAL, ERROR_INVALID_FILE, ERROR_OPEN, ERROR_READ,
    KEY_FRAME,
};
use crate::{guard, path, XmfWebMFrame, XmfWebMTrackInfo};

/// Reads a WebM file.
#[derive(Debug)]
pub struct XmfWebMReader {
    reader: Reader<File>,
    /// Texts of each track, which the caller may read until the reader is closed.
    texts: Vec<TrackTexts>,
}

#[derive(Debug)]
struct TrackTexts {
    codec_id: CString,
    name: Option<CString>,
    language: Option<CString>,
}

impl TrackTexts {
    fn new(track: &Track) -> Self {
        // The reader stops at the first null byte.
        let to_text = |text: &Vec<u8>| CString::new(text.as_slice()).ok();
        let language = track.language_bcp47.as_ref().or(track.language.as_ref());
        Self {
            codec_id: CString::new(track.codec_id.as_bytes()).unwrap_or_default(),
            name: track.name.as_ref().and_then(to_text),
            language: language.and_then(to_text),
        }
    }
}

fn to_code(error: &ParseError) -> c_int {
    match error {
        ParseError::Io(_) => ERROR_READ,
        ParseError::Truncated { .. } => ERROR_INCOMPLETE_FILE,
        _ => ERROR_INVALID_FILE,
    }
}

/// Opens a file. Returns null after an error.
///
/// # Safety
///
/// `path` must be null or a null-terminated string. `error` must be null or writable.
#[no_mangle]
pub unsafe extern "C" fn XmfWebMReader_Open(path: *const c_char, error: *mut c_int) -> *mut XmfWebMReader {
    let result = guard(Err(ERROR_INTERNAL), || {
        // SAFETY: Same contract.
        let path = unsafe { path::from_c(path) }.ok_or(ERROR_ARGUMENT)?;
        let file = File::open(path).map_err(|_| ERROR_OPEN)?;
        let reader = Reader::new(file).map_err(|error| to_code(&error))?;
        let texts = reader.header().tracks.iter().map(TrackTexts::new).collect();
        Ok(Box::into_raw(Box::new(XmfWebMReader { reader, texts })))
    });
    let (reader, code) = match result {
        Ok(reader) => (reader, 0),
        Err(code) => (ptr::null_mut(), code),
    };
    if !error.is_null() {
        // SAFETY: The caller guarantees that it is writable.
        unsafe { error.write(code) };
    }
    reader
}

/// Closes the file and frees the reader.
///
/// # Safety
///
/// `reader` must be null or come from [`XmfWebMReader_Open`]. It cannot be used any more.
#[no_mangle]
pub unsafe extern "C" fn XmfWebMReader_Close(reader: *mut XmfWebMReader) {
    if !reader.is_null() {
        guard((), || {
            // SAFETY: The caller gives back the box that `XmfWebMReader_Open` returned.
            drop(unsafe { Box::from_raw(reader) });
        });
    }
}

/// Returns the number of tracks.
///
/// # Safety
///
/// `reader` must be null or valid, and not be in use elsewhere.
#[no_mangle]
pub unsafe extern "C" fn XmfWebMReader_GetTrackCount(reader: *const XmfWebMReader) -> u32 {
    // SAFETY: Same contract.
    let reader = unsafe { reader.as_ref() };
    reader.map_or(0, |reader| u32::try_from(reader.texts.len()).unwrap_or(0))
}

/// Gets the settings of a track, whose number starts at 1. Returns 0 or an error.
///
/// # Safety
///
/// `reader` must be null or valid, and not be in use elsewhere. `info` must be null or writable for the size at its start.
#[no_mangle]
pub unsafe extern "C" fn XmfWebMReader_GetTrack(
    reader: *const XmfWebMReader,
    track: u32,
    info: *mut XmfWebMTrackInfo,
) -> c_int {
    // SAFETY: Same contract.
    let Some(struct_size) = (unsafe { checked_size(info) }) else {
        return ERROR_ARGUMENT;
    };
    guard(ERROR_INTERNAL, || {
        // SAFETY: Same contract.
        let Some(reader) = (unsafe { reader.as_ref() }) else {
            return ERROR_ARGUMENT;
        };
        let index = usize::try_from(track).ok().and_then(|track| track.checked_sub(1));
        let track = index.and_then(|index| Some((reader.reader.header().tracks.get(index)?, reader.texts.get(index)?)));
        let Some((track, texts)) = track else {
            return ERROR_ARGUMENT;
        };
        // SAFETY: It has room for the structure.
        unsafe {
            info.write(XmfWebMTrackInfo {
                struct_size,
                ..to_info(track, texts)
            });
        }
        0
    })
}

fn to_info(track: &Track, texts: &TrackTexts) -> XmfWebMTrackInfo {
    let text = |text: &Option<CString>| text.as_ref().map_or(ptr::null(), |text| text.as_ptr());
    let codec_private = track.codec_private.as_deref().filter(|data| !data.is_empty());
    let mut info = XmfWebMTrackInfo {
        struct_size: 0,
        kind: if track.is_video() { 1 } else { 2 },
        codec: match track.codec_id {
            CodecId::Vp8 => 1,
            CodecId::Vp9 => 2,
            CodecId::Av1 => 3,
            CodecId::Opus => 4,
            CodecId::Vorbis => 5,
            _ => 0,
        },
        width: 0,
        height: 0,
        display_width: 0,
        display_height: 0,
        color_primaries: 0,
        color_transfer: 0,
        color_matrix: 0,
        color_range: 0,
        channels: 0,
        sampling_frequency: 0.0,
        codec_delay: track.codec_delay_ns,
        seek_pre_roll: track.seek_pre_roll_ns,
        default_duration: track.default_duration_ns.unwrap_or(0),
        codec_private: codec_private.map_or(ptr::null(), <[u8]>::as_ptr),
        codec_private_size: codec_private.map_or(0, <[u8]>::len),
        codec_id: texts.codec_id.as_ptr(),
        name: text(&texts.name),
        language: text(&texts.language),
    };
    match &track.settings {
        TrackSettings::Video(video) => {
            (info.width, info.height) = (video.size.width, video.size.height);
            if let Some(size) = video.display_size {
                (info.display_width, info.display_height) = (size.width, size.height);
            }
            if let Some(colour) = &video.colour {
                let code = |value: Option<u64>| value.and_then(|value| u32::try_from(value).ok());
                info.color_primaries = code(colour.primaries).unwrap_or(2);
                info.color_transfer = code(colour.transfer_characteristics).unwrap_or(2);
                info.color_matrix = code(colour.matrix_coefficients).unwrap_or(2);
                info.color_range = code(colour.range).filter(|range| matches!(range, 1 | 2)).unwrap_or(0);
            }
        }
        TrackSettings::Audio(audio) => {
            info.sampling_frequency = audio.sampling_frequency.into();
            info.channels = audio.channels;
        }
        _ => {}
    }
    info
}

/// Returns the duration in nanoseconds, or 0 if it is unknown.
///
/// # Safety
///
/// `reader` must be null or valid, and not be in use elsewhere.
#[no_mangle]
pub unsafe extern "C" fn XmfWebMReader_GetDuration(reader: *const XmfWebMReader) -> u64 {
    // SAFETY: Same contract.
    let reader = unsafe { reader.as_ref() };
    reader.and_then(|reader| reader.reader.duration_ns()).unwrap_or(0)
}

/// Reads the next frame. Returns 1, 0 at the end of the file, or an error.
///
/// # Safety
///
/// `reader` must be null or valid, and not be in use elsewhere. `frame` must be null or writable for the size at its start.
#[no_mangle]
pub unsafe extern "C" fn XmfWebMReader_NextFrame(reader: *mut XmfWebMReader, frame: *mut XmfWebMFrame) -> c_int {
    // SAFETY: Same contract.
    let Some(struct_size) = (unsafe { checked_size(frame) }) else {
        return ERROR_ARGUMENT;
    };
    guard(ERROR_INTERNAL, || {
        // SAFETY: Same contract.
        let Some(reader) = (unsafe { reader.as_mut() }) else {
            return ERROR_ARGUMENT;
        };
        let packet = match reader.reader.next_frame() {
            Ok(Some(packet)) => packet,
            Ok(None) => return 0,
            Err(error) => return to_code(&error),
        };
        // SAFETY: It has room for the structure.
        unsafe {
            frame.write(XmfWebMFrame {
                struct_size,
                track: packet.frame.track.get().into(),
                flags: if packet.frame.is_keyframe { KEY_FRAME } else { 0 },
                reserved: 0,
                time: packet.frame.timestamp_ns,
                duration: packet.duration_ns.unwrap_or(0),
                discard_padding: packet.frame.discard_padding_ns.unwrap_or(0),
                data: packet.frame.data.as_ptr(),
                size: packet.frame.data.len(),
            });
        }
        1
    })
}

/// Moves to the last key frame at or before a time. Returns 1, 0 if there is no key frame, or an error.
///
/// # Safety
///
/// `reader` must be null or valid, and not be in use elsewhere. `key_time` must be null or writable.
#[no_mangle]
pub unsafe extern "C" fn XmfWebMReader_Seek(reader: *mut XmfWebMReader, time: u64, key_time: *mut u64) -> c_int {
    guard(ERROR_INTERNAL, || {
        // SAFETY: Same contract.
        let Some(reader) = (unsafe { reader.as_mut() }) else {
            return ERROR_ARGUMENT;
        };
        let found = match reader.reader.seek(time) {
            Ok(found) => found,
            Err(error) => return to_code(&error),
        };
        if !key_time.is_null() {
            // SAFETY: The caller guarantees that it is writable.
            unsafe { key_time.write(found.unwrap_or(0)) };
        }
        found.is_some().into()
    })
}

/// Looks for what was added to the file. Returns 0 or an error.
///
/// # Safety
///
/// `reader` must be null or valid, and not be in use elsewhere.
#[no_mangle]
pub unsafe extern "C" fn XmfWebMReader_Refresh(reader: *mut XmfWebMReader) -> c_int {
    guard(ERROR_INTERNAL, || {
        // SAFETY: Same contract.
        let Some(reader) = (unsafe { reader.as_mut() }) else {
            return ERROR_ARGUMENT;
        };
        reader.reader.refresh().map_or_else(|error| to_code(&error), |()| 0)
    })
}
