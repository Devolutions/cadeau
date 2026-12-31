//! See `XmfMp4Reader.h`.

use core::ffi::{c_char, c_int};
use core::ptr;
use std::ffi::CString;
use std::fs::File;

use xmf_mp4::{AudioTrack, Codec, Frames, ParseError, Recording, Track};

use crate::webm_types::{
    checked_size, AUDIO, ERROR_ARGUMENT, ERROR_INCOMPLETE_FILE, ERROR_INTERNAL, ERROR_INVALID_FILE, ERROR_OPEN,
    ERROR_READ, KEY_FRAME, TEXT, VIDEO,
};
use crate::{guard, path, XmfWebMFrame, XmfWebMTag, XmfWebMTrackInfo};

/// Duration of an event, as in the WebM files of the recorder.
const EVENT_DURATION_NS: u64 = 1_000_000_000;

/// Reads an MP4 file.
#[derive(Debug)]
pub struct XmfMp4Reader {
    frames: Frames<File>,
    /// The tracks that the file has, whose numbers start at 1.
    tracks: Vec<Track>,
    /// Header of the sound, which the caller may read until the reader is closed.
    audio: Option<AudioTrack>,
    /// Names and values, for the same time.
    tags: Vec<(CString, CString)>,
    /// The last event, in the form that it has in WebM.
    cue: Vec<u8>,
}

impl XmfMp4Reader {
    fn new(recording: Recording<File>) -> Self {
        let audio = recording.audio();
        let mut tracks = vec![Track::Video];
        tracks.extend(audio.is_some().then_some(Track::Audio));
        tracks.extend(recording.has_events().then_some(Track::Events));
        let tags = recording.tags().iter().filter_map(|(name, value)| {
            let is_empty = name.is_empty() || value.is_empty();
            let text = |text: &String| CString::new(text.as_str()).ok();
            text(name).zip(text(value)).filter(|_| !is_empty)
        });
        Self {
            tags: tags.collect(),
            tracks,
            audio,
            cue: Vec::new(),
            frames: recording.into_frames(),
        }
    }

    fn track(&self, number: u32) -> Option<Track> {
        let index = usize::try_from(number).ok()?.checked_sub(1)?;
        self.tracks.get(index).copied()
    }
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
        Ok(Box::into_raw(Box::new(XmfMp4Reader::new(recording))))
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
    // SAFETY: Same contract.
    let reader = unsafe { reader.as_ref() };
    reader.map_or(0, |reader| u32::try_from(reader.tracks.len()).unwrap_or(0))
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
        let Some(reader) = (unsafe { reader.as_ref() }) else {
            return ERROR_ARGUMENT;
        };
        let Some(track) = reader.track(track) else {
            return ERROR_ARGUMENT;
        };
        // SAFETY: It has room for the structure.
        unsafe { info.write(to_info(struct_size, reader, track)) };
        0
    })
}

fn to_info(struct_size: u32, reader: &XmfMp4Reader, track: Track) -> XmfWebMTrackInfo {
    /// Sound to decode before it is right after a seek, for Opus.
    const SEEK_PRE_ROLL_NS: u64 = 80_000_000;

    let recording = reader.frames.recording();
    let (kind, codec, codec_id) = match (track, recording.codec()) {
        (Track::Audio, _) => (AUDIO, 4, c"Opus"),
        (Track::Events, _) => (TEXT, 9, c"tx3g"),
        (Track::Video, Codec::H264) => (VIDEO, 10, c"avc1"),
        _ => (VIDEO, 0, c""),
    };
    let mut info = XmfWebMTrackInfo {
        struct_size,
        kind,
        codec,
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
    if let Some(audio) = reader.audio.as_ref().filter(|_| track == Track::Audio) {
        info.channels = audio.channels().unwrap_or(0).into();
        info.sampling_frequency = 48_000.0;
        info.codec_delay = audio.codec_delay_ns();
        info.seek_pre_roll = SEEK_PRE_ROLL_NS;
        info.codec_private = audio.codec_private.as_ptr();
        info.codec_private_size = audio.codec_private.len();
    }
    if track == Track::Events {
        info.name = c"Events".as_ptr();
    }
    if track != Track::Video {
        return info;
    }
    let size = recording.dimensions();
    (info.width, info.height) = (size.width, size.height);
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

/// Returns the number of tags.
///
/// # Safety
///
/// `reader` must be null or valid, and not be in use elsewhere.
#[no_mangle]
pub unsafe extern "C" fn XmfMp4Reader_GetTagCount(reader: *const XmfMp4Reader) -> u32 {
    // SAFETY: Same contract.
    let reader = unsafe { reader.as_ref() };
    reader.map_or(0, |reader| u32::try_from(reader.tags.len()).unwrap_or(0))
}

/// Gets a tag, whose index starts at 0. Returns 0 or an error.
///
/// # Safety
///
/// `reader` must be null or valid, and not be in use elsewhere. `tag` must be null or writable for the size at its start.
#[no_mangle]
pub unsafe extern "C" fn XmfMp4Reader_GetTag(reader: *const XmfMp4Reader, index: u32, tag: *mut XmfWebMTag) -> c_int {
    // SAFETY: Same contract.
    let Some(struct_size) = (unsafe { checked_size(tag) }) else {
        return ERROR_ARGUMENT;
    };
    // SAFETY: Same contract.
    let tags = unsafe { reader.as_ref() }.map_or(&[][..], |reader| &reader.tags);
    let Some((name, value)) = usize::try_from(index).ok().and_then(|index| tags.get(index)) else {
        return ERROR_ARGUMENT;
    };
    // SAFETY: It has room for the structure.
    unsafe {
        tag.write(XmfWebMTag {
            struct_size,
            track: 0,
            name: name.as_ptr(),
            value: value.as_ptr(),
            language: ptr::null(),
            data: ptr::null(),
            data_size: 0,
            flags: 0,
        });
    }
    0
}

/// Skips the frames of a track, or returns them again. Returns 0 or an error.
///
/// # Safety
///
/// `reader` must be null or valid, and not be in use elsewhere.
#[no_mangle]
pub unsafe extern "C" fn XmfMp4Reader_SetTrackEnabled(reader: *mut XmfMp4Reader, track: u32, enabled: bool) -> c_int {
    guard(ERROR_INTERNAL, || {
        // SAFETY: Same contract.
        let Some(reader) = (unsafe { reader.as_mut() }) else {
            return ERROR_ARGUMENT;
        };
        let Some(track) = reader.track(track) else {
            return ERROR_ARGUMENT;
        };
        reader.frames.set_track_enabled(track, enabled);
        0
    })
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
        let number = reader.tracks.iter().position(|track| *track == packet.track);
        let Some(number) = number.and_then(|index| u32::try_from(index + 1).ok()) else {
            return ERROR_INTERNAL;
        };
        let mut data = packet.data;
        let mut duration = 0;
        if let Some((kind, text)) = packet.event() {
            reader.cue.clear();
            for part in [kind, "\n\n", text] {
                reader.cue.extend_from_slice(part.as_bytes());
            }
            data = &reader.cue;
            duration = EVENT_DURATION_NS;
        }
        // SAFETY: It has room for the structure.
        unsafe {
            frame.write(XmfWebMFrame {
                struct_size,
                track: number,
                flags: if packet.is_keyframe { KEY_FRAME } else { 0 },
                reserved: 0,
                time: packet.timestamp_ns,
                duration,
                discard_padding: i64::try_from(packet.discard_padding_ns).unwrap_or(0),
                data: data.as_ptr(),
                size: data.len(),
                alpha: ptr::null(),
                alpha_size: 0,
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
