//! See `XmfMp4Reader.h`.

use core::ffi::{c_char, c_int};
use core::ptr;
use std::fs::File;

use xmf_mp4::{Codec, Frames, ParseError, Recording, Track};

use crate::webm_types::{
    checked_size, ERROR_ARGUMENT, ERROR_INCOMPLETE_FILE, ERROR_INTERNAL, ERROR_INVALID_FILE, ERROR_OPEN, ERROR_READ,
    KEY_FRAME, VIDEO,
};
use crate::{guard, path, XmfWebMFrame, XmfWebMTrackInfo};

/// Number of the only track that this reader gives.
const TRACK: u32 = 1;

/// Reads an MP4 file.
#[derive(Debug)]
pub struct XmfMp4Reader {
    frames: Frames<File>,
}

pub(crate) fn to_code(error: &ParseError) -> c_int {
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
pub unsafe extern "C" fn XmfMp4Reader_Open(path: *const c_char, error: *mut c_int) -> *mut XmfMp4Reader {
    let result = guard(Err(ERROR_INTERNAL), || {
        // SAFETY: Same contract.
        let path = unsafe { path::from_c(path) }.ok_or(ERROR_ARGUMENT)?;
        let file = File::open(path).map_err(|_| ERROR_OPEN)?;
        let recording = Recording::parse(file).map_err(|error| to_code(&error))?;
        let mut frames = recording.into_frames();
        frames.set_track_enabled(Track::Audio, false);
        frames.set_track_enabled(Track::Events, false);
        Ok(Box::into_raw(Box::new(XmfMp4Reader { frames })))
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
/// `reader` must be null or come from [`XmfMp4Reader_Open`]. It cannot be used any more.
#[no_mangle]
pub unsafe extern "C" fn XmfMp4Reader_Close(reader: *mut XmfMp4Reader) {
    if !reader.is_null() {
        guard((), || {
            // SAFETY: The caller gives back the box that `XmfMp4Reader_Open` returned.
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
pub unsafe extern "C" fn XmfMp4Reader_GetTrackCount(reader: *const XmfMp4Reader) -> u32 {
    if reader.is_null() {
        0
    } else {
        TRACK
    }
}

/// Gets the settings of a track, whose number starts at 1. Returns 0 or an error.
///
/// # Safety
///
/// `reader` must be null or valid, and not be in use elsewhere. `info` must be null or writable for the size at its start.
#[no_mangle]
pub unsafe extern "C" fn XmfMp4Reader_GetTrack(
    reader: *const XmfMp4Reader,
    track: u32,
    info: *mut XmfWebMTrackInfo,
) -> c_int {
    // SAFETY: Same contract.
    let Some(struct_size) = (unsafe { checked_size(info) }) else {
        return ERROR_ARGUMENT;
    };
    guard(ERROR_INTERNAL, || {
        // SAFETY: Same contract.
        let Some(reader) = (unsafe { reader.as_ref() }).filter(|_| track == TRACK) else {
            return ERROR_ARGUMENT;
        };
        // SAFETY: It has room for the structure.
        unsafe { info.write(to_info(struct_size, reader.frames.recording())) };
        0
    })
}

fn to_info(struct_size: u32, recording: &Recording<File>) -> XmfWebMTrackInfo {
    let (codec, codec_id) = match recording.codec() {
        Codec::H264 => (10, c"avc1"),
        _ => (0, c""),
    };
    let size = recording.dimensions();
    let mut info = XmfWebMTrackInfo {
        struct_size,
        kind: VIDEO,
        codec,
        width: size.width,
        height: size.height,
        display_width: 0,
        display_height: 0,
        color_primaries: 0,
        color_transfer: 0,
        color_matrix: 0,
        color_range: 0,
        channels: 0,
        sampling_frequency: 0.0,
        codec_delay: 0,
        seek_pre_roll: 0,
        default_duration: 0,
        // The key frames have what the decoder needs.
        codec_private: ptr::null(),
        codec_private_size: 0,
        codec_id: codec_id.as_ptr(),
        name: ptr::null(),
        language: ptr::null(),
        encoding: 0,
        flags: 0,
    };
    if let Some(colour) = recording.colour() {
        info.color_primaries = colour.primaries.into();
        info.color_transfer = colour.transfer_characteristics.into();
        info.color_matrix = colour.matrix_coefficients.into();
        info.color_range = if colour.is_full_range { 2 } else { 1 };
    }
    info
}

/// Returns the duration in nanoseconds.
///
/// # Safety
///
/// `reader` must be null or valid, and not be in use elsewhere.
#[no_mangle]
pub unsafe extern "C" fn XmfMp4Reader_GetDuration(reader: *const XmfMp4Reader) -> u64 {
    // SAFETY: Same contract.
    let reader = unsafe { reader.as_ref() };
    reader.map_or(0, |reader| reader.frames.recording().duration_ns())
}

/// Reads the next frame. Returns 1, 0 at the end of the file, or an error.
///
/// # Safety
///
/// `reader` must be null or valid, and not be in use elsewhere. `frame` must be null or writable for the size at its start.
#[no_mangle]
pub unsafe extern "C" fn XmfMp4Reader_NextFrame(reader: *mut XmfMp4Reader, frame: *mut XmfWebMFrame) -> c_int {
    // SAFETY: Same contract.
    let Some(struct_size) = (unsafe { checked_size(frame) }) else {
        return ERROR_ARGUMENT;
    };
    guard(ERROR_INTERNAL, || {
        // SAFETY: Same contract.
        let Some(reader) = (unsafe { reader.as_mut() }) else {
            return ERROR_ARGUMENT;
        };
        let packet = match reader.frames.next_frame() {
            Ok(Some(packet)) => packet,
            Ok(None) => return 0,
            Err(error) => return to_code(&error),
        };
        // SAFETY: It has room for the structure.
        unsafe {
            frame.write(XmfWebMFrame {
                struct_size,
                track: TRACK,
                flags: if packet.is_keyframe { KEY_FRAME } else { 0 },
                reserved: 0,
                time: packet.timestamp_ns,
                duration: 0,
                discard_padding: 0,
                data: packet.data.as_ptr(),
                size: packet.data.len(),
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
pub unsafe extern "C" fn XmfMp4Reader_Seek(reader: *mut XmfMp4Reader, time: u64, key_time: *mut u64) -> c_int {
    guard(ERROR_INTERNAL, || {
        // SAFETY: Same contract.
        let Some(reader) = (unsafe { reader.as_mut() }) else {
            return ERROR_ARGUMENT;
        };
        let found = reader.frames.seek(time);
        if !key_time.is_null() {
            // SAFETY: The caller guarantees that it is writable.
            unsafe { key_time.write(found.unwrap_or(0)) };
        }
        found.is_some().into()
    })
}
