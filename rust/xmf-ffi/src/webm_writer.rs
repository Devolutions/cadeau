//! See `XmfWebMWriter.h`.

use core::ffi::{c_char, c_int, CStr};
use core::{ptr, slice};

use xmf_webm::{Chapter, ChapterTitle, CodecId, Colour, Dimensions, Interlacing, SimpleTag, Tag, TextKind, Track};

use crate::destination::Destination;
use crate::webm_file::{FileError, Packet, WebmFile};
use crate::webm_types::{
    checked_size, ALPHA_ID, AUDIO, ERROR_ARGUMENT, ERROR_INTERNAL, ERROR_NO_FRAME, ERROR_OPEN, ERROR_ORDER,
    ERROR_TOO_MUCH_WAITING, ERROR_WRITE, KEY_FRAME, TAG_NOT_DEFAULT, TEXT, TRACK_DISABLED, TRACK_FORCED,
    TRACK_INTERLACED, TRACK_NOT_DEFAULT, TRACK_TRANSPARENT, VIDEO,
};
use crate::{guard, path, XmfBipBuffer, XmfWebMChapter, XmfWebMFrame, XmfWebMTag, XmfWebMTrackInfo};

/// Writes a WebM file or stream.
#[derive(Debug)]
pub struct XmfWebMWriter(WebmFile);

impl From<FileError> for c_int {
    fn from(error: FileError) -> Self {
        match error {
            FileError::Open => ERROR_OPEN,
            FileError::Write => ERROR_WRITE,
            FileError::Argument => ERROR_ARGUMENT,
            FileError::Order => ERROR_ORDER,
            FileError::NoFrame => ERROR_NO_FRAME,
            FileError::TooMuchWaiting => ERROR_TOO_MUCH_WAITING,
        }
    }
}

/// Runs `body` with the writer. Returns its value, or an error.
///
/// # Safety
///
/// `writer` must be null or valid, and not be in use elsewhere.
unsafe fn with(writer: *mut XmfWebMWriter, body: impl FnOnce(&mut WebmFile) -> Result<c_int, FileError>) -> c_int {
    guard(ERROR_INTERNAL, || {
        // SAFETY: Same contract.
        let writer = unsafe { writer.as_mut() }.ok_or(FileError::Argument);
        writer
            .and_then(|writer| body(&mut writer.0))
            .unwrap_or_else(c_int::from)
    })
}

/// Creates a writer. Returns null after an error.
#[no_mangle]
pub extern "C" fn XmfWebMWriter_New() -> *mut XmfWebMWriter {
    guard(ptr::null_mut(), || {
        Box::into_raw(Box::new(XmfWebMWriter(WebmFile::new())))
    })
}

/// Frees the writer. Without [`XmfWebMWriter_Finish`], the output is not complete.
///
/// # Safety
///
/// `writer` must be null or come from [`XmfWebMWriter_New`]. It cannot be used any more.
#[no_mangle]
pub unsafe extern "C" fn XmfWebMWriter_Free(writer: *mut XmfWebMWriter) {
    if !writer.is_null() {
        guard((), || {
            // SAFETY: The caller gives back the box that `XmfWebMWriter_New` returned.
            drop(unsafe { Box::from_raw(writer) });
        });
    }
}

/// Writes to a file. Returns 0 or an error.
///
/// # Safety
///
/// `writer` must be null or valid, and not be in use elsewhere. `path` must be null or a null-terminated string.
#[no_mangle]
pub unsafe extern "C" fn XmfWebMWriter_SetFileName(writer: *mut XmfWebMWriter, path: *const c_char) -> c_int {
    let body = |writer: &mut WebmFile| {
        // SAFETY: Same contract.
        let path = unsafe { path::from_c(path) }.ok_or(FileError::Argument)?;
        writer.set_destination(Destination::File(path))?;
        Ok(0)
    };
    // SAFETY: Same contract.
    unsafe { with(writer, body) }
}

/// Writes a live stream to a buffer. Returns 0 or an error.
///
/// # Safety
///
/// `writer` must be null or valid, and not be in use elsewhere. `buffer` must be null or valid during the call.
#[no_mangle]
pub unsafe extern "C" fn XmfWebMWriter_SetBipBuffer(writer: *mut XmfWebMWriter, buffer: *mut XmfBipBuffer) -> c_int {
    let body = |writer: &mut WebmFile| {
        // SAFETY: Same contract.
        let buffer = unsafe { buffer.as_ref() }.ok_or(FileError::Argument)?;
        writer.set_destination(Destination::Buffer(buffer.buffer().clone()))?;
        Ok(0)
    };
    // SAFETY: Same contract.
    unsafe { with(writer, body) }
}

/// Keeps room for the index at the start of the file. Returns 0 or an error.
///
/// # Safety
///
/// `writer` must be null or valid, and not be in use elsewhere.
#[no_mangle]
pub unsafe extern "C" fn XmfWebMWriter_SetCuesRoom(writer: *mut XmfWebMWriter, size: u32) -> c_int {
    let body = |writer: &mut WebmFile| {
        writer.set_cues_room(usize::try_from(size).map_err(|_| FileError::Argument)?)?;
        Ok(0)
    };
    // SAFETY: Same contract.
    unsafe { with(writer, body) }
}

/// Adds a track. Returns its number, or an error.
///
/// # Safety
///
/// `writer` must be null or valid, and not be in use elsewhere. `info` must be null or readable for the size at its start,
/// and what it points to must be readable.
#[no_mangle]
pub unsafe extern "C" fn XmfWebMWriter_AddTrack(writer: *mut XmfWebMWriter, info: *const XmfWebMTrackInfo) -> c_int {
    let body = |writer: &mut WebmFile| {
        // SAFETY: Same contract.
        unsafe { checked_size(info) }.ok_or(FileError::Argument)?;
        // SAFETY: The structure has all the fields.
        let info = unsafe { info.read() };
        // SAFETY: Same contract.
        let track = unsafe { to_track(&info) }.ok_or(FileError::Argument)?;
        c_int::try_from(writer.add_track(track)?).map_err(|_| FileError::Argument)
    };
    // SAFETY: Same contract.
    unsafe { with(writer, body) }
}

/// Returns `None` if the settings are not valid.
///
/// # Safety
///
/// What the structure points to must be readable.
unsafe fn to_track(info: &XmfWebMTrackInfo) -> Option<Track> {
    // The file would not tell that its frames are encoded.
    if info.encoding != 0 {
        return None;
    }
    let codec = match info.codec {
        // SAFETY: Same contract.
        0 => CodecId::from(unsafe { text(info.codec_id) }??),
        1 => CodecId::Vp8,
        2 => CodecId::Vp9,
        3 => CodecId::Av1,
        4 => CodecId::Opus,
        5 => CodecId::Vorbis,
        6 => CodecId::WebVtt(TextKind::Subtitles),
        7 => CodecId::WebVtt(TextKind::Captions),
        8 => CodecId::WebVtt(TextKind::Descriptions),
        9 => CodecId::WebVtt(TextKind::Metadata),
        _ => return None,
    };
    let expected_kind = match codec {
        CodecId::Vp8 | CodecId::Vp9 | CodecId::Av1 => Some(VIDEO),
        CodecId::Opus | CodecId::Vorbis => Some(AUDIO),
        CodecId::WebVtt(_) => Some(TEXT),
        CodecId::Srt => return None,
        _ => None,
    };
    if expected_kind.is_some_and(|expected| expected != info.kind) {
        return None;
    }

    let mut track = match (info.kind, codec) {
        (VIDEO, codec) => {
            let mut track = Track::video(codec, Dimensions::new(info.width, info.height));
            if let Some(video) = track.video_settings_mut() {
                let has_display_size = info.display_width > 0 && info.display_height > 0;
                video.display_size =
                    has_display_size.then_some(Dimensions::new(info.display_width, info.display_height));
                video.colour = to_colour(info);
                video.has_alpha = info.flags & TRACK_TRANSPARENT != 0;
                if info.flags & TRACK_INTERLACED != 0 {
                    video.interlacing = Interlacing::Interlaced;
                }
            }
            if info.flags & TRACK_TRANSPARENT != 0 {
                track.max_block_addition_id = ALPHA_ID;
            }
            track
        }
        #[allow(clippy::cast_possible_truncation)] // The files have 32-bit floats.
        (AUDIO, codec) => Track::audio(codec, info.sampling_frequency as f32, info.channels),
        (TEXT, CodecId::WebVtt(kind)) => Track::text(kind),
        _ => return None,
    };
    track.is_enabled = info.flags & TRACK_DISABLED == 0;
    track.is_default = info.flags & TRACK_NOT_DEFAULT == 0;
    track.is_forced = info.flags & TRACK_FORCED != 0;
    track.codec_delay_ns = info.codec_delay;
    track.seek_pre_roll_ns = info.seek_pre_roll;
    track.default_duration_ns = Some(info.default_duration).filter(|duration| *duration > 0);
    if info.codec_private_size > 0 {
        // SAFETY: Same contract.
        track.codec_private = Some(unsafe { bytes(info.codec_private, info.codec_private_size) }?.to_vec());
    }
    // SAFETY: Same contract.
    track.name = unsafe { text(info.name) }?;
    // SAFETY: Same contract.
    (track.language, track.language_bcp47) = split_language(unsafe { text(info.language) }?);
    Some(track)
}

/// Chooses the field of a language: the one of ISO 639-2, then the one of BCP 47.
fn split_language(language: Option<Vec<u8>>) -> (Option<Vec<u8>>, Option<Vec<u8>>) {
    match language {
        Some(language) if language.len() == 3 && language.iter().all(u8::is_ascii_lowercase) => (Some(language), None),
        // Old players only know the first field, and it means English when it is absent.
        Some(language) => (Some(b"und".to_vec()), Some(language)),
        None => (None, None),
    }
}

fn to_colour(info: &XmfWebMTrackInfo) -> Option<Colour> {
    let codes = [
        info.color_primaries,
        info.color_transfer,
        info.color_matrix,
        info.color_range,
    ];
    if codes == [0; 4] {
        return None;
    }
    let unless_zero = |code: u32| Some(u64::from(code)).filter(|code| *code > 0);
    Some(Colour {
        primaries: unless_zero(info.color_primaries),
        transfer_characteristics: unless_zero(info.color_transfer),
        matrix_coefficients: Some(info.color_matrix.into()),
        range: unless_zero(info.color_range),
        ..Colour::default()
    })
}

/// Reads an optional text: null and an empty one both mean that there is none. Returns `None` if it is not UTF-8.
///
/// # Safety
///
/// `text` must be null or a null-terminated string.
pub(crate) unsafe fn text(text: *const c_char) -> Option<Option<Vec<u8>>> {
    if text.is_null() {
        return Some(None);
    }
    // SAFETY: Same contract.
    let text = unsafe { CStr::from_ptr(text) }.to_str().ok()?;
    Some(Some(text.as_bytes().to_vec()).filter(|text| !text.is_empty()))
}

/// Returns `None` if there is no data, or too much.
///
/// # Safety
///
/// `data` must be null or readable for `size` bytes, as long as the result is used.
unsafe fn bytes<'a>(data: *const u8, size: usize) -> Option<&'a [u8]> {
    if data.is_null() || size == 0 || isize::try_from(size).is_err() {
        return None;
    }
    // SAFETY: It is not null, the size is not too large, and the caller guarantees the rest.
    Some(unsafe { slice::from_raw_parts(data, size) })
}

/// Writes a frame. Returns 0 or an error.
///
/// # Safety
///
/// `writer` must be null or valid, and not be in use elsewhere. `frame` must be null or readable for the size at its start,
/// and its data must be readable.
#[no_mangle]
pub unsafe extern "C" fn XmfWebMWriter_WriteFrame(writer: *mut XmfWebMWriter, frame: *const XmfWebMFrame) -> c_int {
    let body = |writer: &mut WebmFile| {
        // SAFETY: Same contract.
        unsafe { checked_size(frame) }.ok_or(FileError::Argument)?;
        // SAFETY: The structure has all the fields.
        let frame = unsafe { frame.read() };
        writer.write(Packet {
            track: frame.track,
            time_ns: frame.time,
            duration_ns: frame.duration,
            is_key_frame: frame.flags & KEY_FRAME != 0,
            discard_padding_ns: frame.discard_padding,
            // SAFETY: Same contract.
            data: unsafe { bytes(frame.data, frame.size) }.ok_or(FileError::Argument)?,
            alpha: if frame.alpha_size == 0 {
                &[]
            } else {
                // SAFETY: Same contract.
                unsafe { bytes(frame.alpha, frame.alpha_size) }.ok_or(FileError::Argument)?
            },
        })?;
        Ok(0)
    };
    // SAFETY: Same contract.
    unsafe { with(writer, body) }
}

/// Writes a text of a text track. Returns 0 or an error.
///
/// # Safety
///
/// `writer` must be null or valid, and not be in use elsewhere. `text` must be null or a null-terminated string.
#[no_mangle]
pub unsafe extern "C" fn XmfWebMWriter_WriteText(
    writer: *mut XmfWebMWriter,
    track: u32,
    time: u64,
    duration: u64,
    text: *const c_char,
) -> c_int {
    let body = |writer: &mut WebmFile| {
        if text.is_null() {
            return Err(FileError::Argument);
        }
        // SAFETY: It is not null, and the caller guarantees the rest.
        let text = unsafe { CStr::from_ptr(text) }.to_str();
        writer.write_text(track, time, duration, text.map_err(|_| FileError::Argument)?)?;
        Ok(0)
    };
    // SAFETY: Same contract.
    unsafe { with(writer, body) }
}

/// Reads a chapter, or returns `None` if it is not valid.
///
/// # Safety
///
/// `chapter` must be null or readable for the size at its start, and its texts must be null or null-terminated strings.
pub(crate) unsafe fn to_chapter(chapter: *const XmfWebMChapter) -> Option<Chapter> {
    // SAFETY: Same contract.
    unsafe { checked_size(chapter) }?;
    // SAFETY: The structure has all the fields.
    let info = unsafe { chapter.read() };
    // SAFETY: Same contract.
    let title = unsafe { text(info.title) }?;
    // SAFETY: Same contract.
    let language = unsafe { text(info.language) }?;
    // SAFETY: Same contract.
    let string_uid = unsafe { text(info.id) }?;
    let mut chapter = Chapter::default();
    chapter.string_uid = string_uid;
    chapter.start_ns = info.start;
    chapter.end_ns = Some(info.end).filter(|end_ns| *end_ns > 0);
    chapter.titles.extend(title.map(|text| {
        let (language, language_bcp47) = split_language(language);
        ChapterTitle {
            text,
            language,
            language_bcp47,
            ..ChapterTitle::default()
        }
    }));
    Some(chapter)
}

/// Reads a tag and the number of its track, or returns `None` if it is not valid.
///
/// # Safety
///
/// `tag` must be null or readable for the size at its start, its texts must be null or null-terminated strings, and its data must be
/// readable.
pub(crate) unsafe fn to_tag(tag: *const XmfWebMTag) -> Option<(u32, Tag)> {
    // SAFETY: Same contract.
    unsafe { checked_size(tag) }?;
    // SAFETY: The structure has all the fields.
    let info = unsafe { tag.read() };
    // SAFETY: Same contract.
    let name = unsafe { text(info.name) }.flatten()?;
    // SAFETY: Same contract. libxmf cannot remux a file that has an empty value.
    let value = unsafe { text(info.value) }?;
    // SAFETY: Same contract.
    let binary = unsafe { bytes(info.data, info.data_size) }.map(<[u8]>::to_vec);
    if value.is_some() == binary.is_some() {
        return None;
    }
    // SAFETY: Same contract.
    let language = unsafe { text(info.language) }?;
    let (language, language_bcp47) = split_language(language);
    let tag = Tag {
        simple_tags: vec![SimpleTag {
            name,
            value: value.unwrap_or_default(),
            binary,
            language,
            language_bcp47,
            is_default: info.flags & TAG_NOT_DEFAULT == 0,
            ..SimpleTag::default()
        }],
        ..Tag::default()
    };
    Some((info.track, tag))
}

/// Adds a chapter. Returns 0 or an error.
///
/// # Safety
///
/// `writer` must be null or valid, and not be in use elsewhere. `chapter` must be null or readable for the size at its
/// start, and its texts must be null or null-terminated strings.
#[no_mangle]
pub unsafe extern "C" fn XmfWebMWriter_AddChapter(writer: *mut XmfWebMWriter, chapter: *const XmfWebMChapter) -> c_int {
    let body = |writer: &mut WebmFile| {
        // SAFETY: Same contract.
        let chapter = unsafe { to_chapter(chapter) }.ok_or(FileError::Argument)?;
        writer.add_chapter(chapter)?;
        Ok(0)
    };
    // SAFETY: Same contract.
    unsafe { with(writer, body) }
}

/// Adds a tag. Returns 0 or an error.
///
/// # Safety
///
/// `writer` must be null or valid, and not be in use elsewhere. `tag` must be null or readable for the size at its start,
/// its texts must be null or null-terminated strings, and its data must be readable.
#[no_mangle]
pub unsafe extern "C" fn XmfWebMWriter_AddTag(writer: *mut XmfWebMWriter, tag: *const XmfWebMTag) -> c_int {
    let body = |writer: &mut WebmFile| {
        // SAFETY: Same contract.
        let (track, tag) = unsafe { to_tag(tag) }.ok_or(FileError::Argument)?;
        writer.add_tag(track, tag)?;
        Ok(0)
    };
    // SAFETY: Same contract.
    unsafe { with(writer, body) }
}

/// Completes and closes the output. Returns 0 or an error.
///
/// # Safety
///
/// `writer` must be null or valid, and not be in use elsewhere.
#[no_mangle]
pub unsafe extern "C" fn XmfWebMWriter_Finish(writer: *mut XmfWebMWriter) -> c_int {
    let body = |writer: &mut WebmFile| {
        writer.finish()?;
        Ok(0)
    };
    // SAFETY: Same contract.
    unsafe { with(writer, body) }
}
