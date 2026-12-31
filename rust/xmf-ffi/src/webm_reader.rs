//! See `XmfWebMReader.h`.

use core::ffi::{c_char, c_int};
use core::ptr;
use std::ffi::CString;
use std::fs::File;
use std::slice;

use miniz_oxide::inflate::decompress_to_vec_zlib_with_limit;
use xmf_media::Colors;
use xmf_mp4::DecoderConfig;
use xmf_webm::{
    Attachment, Chapter, CodecId, Interlacing, ParseError, Reader, SegmentHeader, SimpleTag, TagTarget, TextKind,
    Track, TrackEncoding, TrackSettings, VideoSettings, ZlibDecoder,
};

use crate::encryption::Key;
use crate::video_decoder::range_to_c;
use crate::webm_types::{
    checked_size, ALPHA_ID, AUDIO, ERROR_ARGUMENT, ERROR_ENCODED, ERROR_INCOMPLETE_FILE, ERROR_INTERNAL,
    ERROR_INVALID_FILE, ERROR_OPEN, ERROR_READ, ERROR_WRONG_KEY, KEY_FRAME, TAG_NOT_DEFAULT, TEXT, TRACK_DISABLED,
    TRACK_FORCED, TRACK_INTERLACED, TRACK_NOT_DEFAULT, TRACK_TRANSPARENT, VIDEO,
};
use crate::{guard, path, XmfWebMAttachment, XmfWebMChapter, XmfWebMFrame, XmfWebMTag, XmfWebMTrackInfo};

/// Codec ID of H.264 frames that have lengths instead of start codes.
const H264_ID: &[u8] = b"V_MPEG4/ISO/AVC";

pub(crate) struct Inflate;

impl ZlibDecoder for Inflate {
    fn decompress(&self, data: &[u8], max_len: usize) -> Option<Vec<u8>> {
        decompress_to_vec_zlib_with_limit(data, max_len).ok()
    }
}

/// Reads a WebM file.
#[derive(Debug)]
pub struct XmfWebMReader {
    reader: Reader<File>,
    /// Texts of each track, which the caller may read until the reader is closed.
    texts: Vec<TrackTexts>,
    /// Same for these, but until the reader is refreshed.
    chapters: Vec<ChapterTexts>,
    tags: Vec<FlatTag>,
    attachments: Vec<AttachmentTexts>,
    /// The last frame, for the codecs whose frames are not given as they are in the file.
    frame: Vec<u8>,
}

#[derive(Debug)]
struct TrackTexts {
    codec_id: CString,
    name: Option<CString>,
    language: Option<CString>,
    /// Only for H.264, unless this is damaged: the frames are then given as they are.
    h264: Option<DecoderConfig>,
}

#[derive(Debug)]
struct AttachmentTexts {
    name: Option<CString>,
    media_type: Option<CString>,
    description: Option<CString>,
    size: u64,
}

#[derive(Debug)]
struct ChapterTexts {
    start_ns: u64,
    end_ns: Option<u64>,
    title: Option<CString>,
    language: Option<CString>,
    id: Option<CString>,
}

/// Tag of the file, or of one track.
#[derive(Debug)]
struct FlatTag {
    /// 0 for the whole file.
    track: u32,
    name: CString,
    value: TagValue,
    language: Option<CString>,
    is_default: bool,
}

#[derive(Debug)]
enum TagValue {
    Text(CString),
    Binary(Vec<u8>),
}

impl TagValue {
    /// Returns `None` for a value that is empty or damaged.
    fn new(tag: &SimpleTag) -> Option<Self> {
        match &tag.binary {
            Some(data) => (!data.is_empty()).then(|| Self::Binary(data.clone())),
            None => to_text(&tag.value).map(Self::Text),
        }
    }
}

/// The parser of the files stops the texts at their first null byte.
fn to_text(text: &Vec<u8>) -> Option<CString> {
    CString::new(text.as_slice()).ok()
}

fn or_null(text: Option<&CString>) -> *const c_char {
    text.map_or(ptr::null(), |text| text.as_ptr())
}

impl ChapterTexts {
    fn new(chapter: &Chapter) -> Self {
        let title = chapter.titles.first();
        let language = title.and_then(|title| title.language_bcp47.as_ref().or(title.language.as_ref()));
        Self {
            start_ns: chapter.start_ns,
            end_ns: chapter.end_ns,
            title: title.and_then(|title| to_text(&title.text)),
            language: language.and_then(to_text),
            id: chapter.string_uid.as_ref().and_then(to_text),
        }
    }
}

impl AttachmentTexts {
    fn new(attachment: &Attachment) -> Self {
        Self {
            name: to_text(&attachment.name).filter(|name| !name.is_empty()),
            media_type: to_text(&attachment.media_type).filter(|kind| !kind.is_empty()),
            description: attachment.description.as_ref().and_then(to_text),
            size: attachment.size,
        }
    }
}

/// Lists the tags of the file and of its tracks. Those about chapters, or about other tags, are left out.
fn flatten_tags(header: &SegmentHeader) -> Vec<FlatTag> {
    let mut flat = Vec::new();
    for tag in &header.tags {
        let tracks: Vec<u32> = if tag.targets.is_empty() {
            vec![0]
        } else {
            let to_track = |target: &TagTarget| match target {
                TagTarget::Track(number) => Some(number.get().into()),
                _ => None,
            };
            tag.targets.iter().filter_map(to_track).collect()
        };
        for track in tracks {
            flat.extend(tag.simple_tags.iter().filter_map(|tag| {
                Some(FlatTag {
                    track,
                    name: to_text(&tag.name)?,
                    value: TagValue::new(tag)?,
                    language: tag.language_bcp47.as_ref().or(tag.language.as_ref()).and_then(to_text),
                    is_default: tag.is_default,
                })
            }));
        }
    }
    flat
}

impl XmfWebMReader {
    fn new(reader: Reader<File>) -> Self {
        let mut reader = Self {
            texts: reader.header().tracks.iter().map(TrackTexts::new).collect(),
            reader,
            chapters: Vec::new(),
            tags: Vec::new(),
            attachments: Vec::new(),
            frame: Vec::new(),
        };
        reader.update_metadata();
        reader
    }

    fn update_metadata(&mut self) {
        let header = self.reader.header();
        self.chapters = header.chapters.iter().map(ChapterTexts::new).collect();
        self.tags = flatten_tags(header);
        self.attachments = self.reader.attachments().iter().map(AttachmentTexts::new).collect();
    }
}

impl TrackTexts {
    fn new(track: &Track) -> Self {
        let language = track.language_bcp47.as_ref().or(track.language.as_ref());
        Self {
            codec_id: CString::new(track.codec_id.as_bytes()).unwrap_or_default(),
            name: track.name.as_ref().and_then(to_text),
            language: language.and_then(to_text),
            h264: track
                .codec_private
                .as_deref()
                .filter(|_| track.is_video() && track.codec_id.as_bytes() == H264_ID)
                .and_then(DecoderConfig::parse),
        }
    }
}

pub(crate) fn to_code(error: &ParseError) -> c_int {
    match error {
        ParseError::Io(_) => ERROR_READ,
        ParseError::Truncated { .. } => ERROR_INCOMPLETE_FILE,
        ParseError::Encoded { .. } => ERROR_ENCODED,
        ParseError::WrongKey { .. } => ERROR_WRONG_KEY,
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
        let mut reader = Reader::new_matroska(file).map_err(|error| to_code(&error))?;
        reader.set_zlib_decoder(Inflate);
        Ok(Box::into_raw(Box::new(XmfWebMReader::new(reader))))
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
        let header = reader.reader.header();
        let track = index.and_then(|index| {
            let encoding = reader.reader.track_encoding(header.track_number(index)?);
            Some((header.tracks.get(index)?, reader.texts.get(index)?, encoding))
        });
        let Some((track, texts, encoding)) = track else {
            return ERROR_ARGUMENT;
        };
        // SAFETY: It has room for the structure.
        unsafe {
            info.write(XmfWebMTrackInfo {
                struct_size,
                encoding: match encoding {
                    None => 0,
                    Some(TrackEncoding::Encrypted) => 2,
                    Some(_) => 1,
                },
                ..to_info(track, texts)
            });
        }
        0
    })
}

/// Gets the ID of the key of a track, which has no bytes if the track is not encrypted. Returns 0 or an error.
///
/// # Safety
///
/// `reader` must be null or a valid reader. `key_id_size` must be null, or have the room at `key_id` in bytes, and be writable.
/// `key_id` must be null or writable for this size.
#[no_mangle]
pub unsafe extern "C" fn XmfWebMReader_GetKeyId(
    reader: *const XmfWebMReader,
    track: u32,
    key_id: *mut u8,
    key_id_size: *mut u32,
) -> c_int {
    guard(ERROR_INTERNAL, || {
        // SAFETY: Same contract.
        let (Some(reader), Some(size)) = (unsafe { reader.as_ref() }, unsafe { key_id_size.as_mut() }) else {
            return ERROR_ARGUMENT;
        };
        let index = usize::try_from(track).ok().and_then(|track| track.checked_sub(1));
        let Some(track) = index.and_then(|index| reader.reader.header().tracks.get(index)) else {
            return ERROR_ARGUMENT;
        };
        let id = track
            .encryption
            .as_ref()
            .map_or(&[][..], |encryption| &encryption.key_id);
        let Ok(len) = u32::try_from(id.len()) else {
            return ERROR_INVALID_FILE;
        };
        let room = core::mem::replace(size, len);
        if key_id.is_null() {
            return 0;
        }
        if room < len {
            return ERROR_ARGUMENT;
        }
        // SAFETY: There is enough room, and the caller guarantees the rest.
        unsafe { key_id.copy_from_nonoverlapping(id.as_ptr(), id.len()) };
        0
    })
}

/// Gives a key to the reader. Returns 0 or an error.
///
/// # Safety
///
/// `reader` must be null or a valid reader. `key` must be null or readable for 16 bytes, and `key_id` for `key_id_size` bytes.
#[no_mangle]
pub unsafe extern "C" fn XmfWebMReader_AddKey(
    reader: *mut XmfWebMReader,
    key: *const u8,
    key_id: *const u8,
    key_id_size: u32,
) -> c_int {
    guard(ERROR_INTERNAL, || {
        // SAFETY: Same contract.
        let Some(reader) = (unsafe { reader.as_mut() }) else {
            return ERROR_ARGUMENT;
        };
        // SAFETY: Same contract.
        match unsafe { Key::from_c(key, key_id, key_id_size) } {
            Ok(key) => {
                let id = key.id().to_vec();
                reader.reader.add_cipher(&id, key.into_cipher());
                0
            }
            Err(code) => code,
        }
    })
}

/// Returns the matrix and the range of the colors, as in `XmfWebMTrackInfo`.
fn matrix_and_range(video: &VideoSettings) -> (u32, u32) {
    Colors::from_webm(video).map_or((0, 0), |colors| (colors.matrix, range_to_c(colors.range)))
}

fn color_code(value: Option<u64>) -> Option<u32> {
    u32::try_from(value?).ok()
}

fn to_flags(track: &Track) -> u32 {
    let mut flags = 0;
    let mut set = |flag, is_set| {
        if is_set {
            flags |= flag;
        }
    };
    set(TRACK_DISABLED, !track.is_enabled);
    set(TRACK_NOT_DEFAULT, !track.is_default);
    set(TRACK_FORCED, track.is_forced);
    if let TrackSettings::Video(video) = &track.settings {
        set(TRACK_INTERLACED, video.interlacing == Interlacing::Interlaced);
        set(TRACK_TRANSPARENT, video.has_alpha);
    }
    flags
}

fn to_info(track: &Track, texts: &TrackTexts) -> XmfWebMTrackInfo {
    let codec_private = track.codec_private.as_deref();
    // The key frames have what the decoder needs.
    let codec_private = codec_private.filter(|data| !data.is_empty() && texts.h264.is_none());
    let mut info = XmfWebMTrackInfo {
        struct_size: 0,
        kind: match &track.settings {
            TrackSettings::Video(_) => VIDEO,
            TrackSettings::Text => TEXT,
            _ => AUDIO,
        },
        codec: match track.codec_id {
            CodecId::Vp8 => 1,
            CodecId::Vp9 => 2,
            CodecId::Av1 => 3,
            CodecId::Opus => 4,
            CodecId::Vorbis => 5,
            CodecId::WebVtt(TextKind::Subtitles) => 6,
            CodecId::WebVtt(TextKind::Captions) => 7,
            CodecId::WebVtt(TextKind::Descriptions) => 8,
            CodecId::WebVtt(TextKind::Metadata) => 9,
            _ if texts.h264.is_some() => 10,
            CodecId::Srt => 11,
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
        name: or_null(texts.name.as_ref()),
        language: or_null(texts.language.as_ref()),
        encoding: 0,
        flags: to_flags(track),
    };
    match &track.settings {
        TrackSettings::Video(video) => {
            (info.width, info.height) = (video.size.width, video.size.height);
            if let Some(size) = video.display_size {
                (info.display_width, info.display_height) = (size.width, size.height);
            }
            if let Some(colour) = &video.colour {
                info.color_primaries = color_code(colour.primaries).unwrap_or(2);
                info.color_transfer = color_code(colour.transfer_characteristics).unwrap_or(2);
            }
            (info.color_matrix, info.color_range) = matrix_and_range(video);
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

/// Returns the number of chapters.
///
/// # Safety
///
/// `reader` must be null or valid, and not be in use elsewhere.
#[no_mangle]
pub unsafe extern "C" fn XmfWebMReader_GetChapterCount(reader: *const XmfWebMReader) -> u32 {
    // SAFETY: Same contract.
    let reader = unsafe { reader.as_ref() };
    reader.map_or(0, |reader| u32::try_from(reader.chapters.len()).unwrap_or(0))
}

/// Gets a chapter, whose index starts at 0. Returns 0 or an error.
///
/// # Safety
///
/// `reader` must be null or valid, and not be in use elsewhere. `chapter` must be null or writable for the size at its start.
#[no_mangle]
pub unsafe extern "C" fn XmfWebMReader_GetChapter(
    reader: *const XmfWebMReader,
    index: u32,
    chapter: *mut XmfWebMChapter,
) -> c_int {
    // SAFETY: Same contract.
    let Some(struct_size) = (unsafe { checked_size(chapter) }) else {
        return ERROR_ARGUMENT;
    };
    // SAFETY: Same contract.
    let chapters = unsafe { reader.as_ref() }.map_or(&[][..], |reader| &reader.chapters);
    let Some(found) = usize::try_from(index).ok().and_then(|index| chapters.get(index)) else {
        return ERROR_ARGUMENT;
    };
    // SAFETY: It has room for the structure.
    unsafe {
        chapter.write(XmfWebMChapter {
            struct_size,
            reserved: 0,
            start: found.start_ns,
            end: found.end_ns.unwrap_or(0),
            title: or_null(found.title.as_ref()),
            language: or_null(found.language.as_ref()),
            id: or_null(found.id.as_ref()),
        });
    }
    0
}

/// Returns the number of tags.
///
/// # Safety
///
/// `reader` must be null or valid, and not be in use elsewhere.
#[no_mangle]
pub unsafe extern "C" fn XmfWebMReader_GetTagCount(reader: *const XmfWebMReader) -> u32 {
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
pub unsafe extern "C" fn XmfWebMReader_GetTag(reader: *const XmfWebMReader, index: u32, tag: *mut XmfWebMTag) -> c_int {
    // SAFETY: Same contract.
    let Some(struct_size) = (unsafe { checked_size(tag) }) else {
        return ERROR_ARGUMENT;
    };
    // SAFETY: Same contract.
    let tags = unsafe { reader.as_ref() }.map_or(&[][..], |reader| &reader.tags);
    let Some(found) = usize::try_from(index).ok().and_then(|index| tags.get(index)) else {
        return ERROR_ARGUMENT;
    };
    let (value, data) = match &found.value {
        TagValue::Text(value) => (value.as_ptr(), None),
        TagValue::Binary(data) => (ptr::null(), Some(data)),
    };
    // SAFETY: It has room for the structure.
    unsafe {
        tag.write(XmfWebMTag {
            struct_size,
            track: found.track,
            name: found.name.as_ptr(),
            value,
            language: or_null(found.language.as_ref()),
            data: data.map_or(ptr::null(), |data| data.as_ptr()),
            data_size: data.map_or(0, Vec::len),
            flags: if found.is_default { 0 } else { TAG_NOT_DEFAULT },
        });
    }
    0
}

/// Returns the number of attachments.
///
/// # Safety
///
/// `reader` must be null or valid, and not be in use elsewhere.
#[no_mangle]
pub unsafe extern "C" fn XmfWebMReader_GetAttachmentCount(reader: *const XmfWebMReader) -> u32 {
    // SAFETY: Same contract.
    let reader = unsafe { reader.as_ref() };
    reader.map_or(0, |reader| u32::try_from(reader.attachments.len()).unwrap_or(0))
}

/// Gets an attachment, whose index starts at 0. Returns 0 or an error.
///
/// # Safety
///
/// `reader` must be null or valid, and not be in use elsewhere. `attachment` must be null or writable for the size at its start.
#[no_mangle]
pub unsafe extern "C" fn XmfWebMReader_GetAttachment(
    reader: *const XmfWebMReader,
    index: u32,
    attachment: *mut XmfWebMAttachment,
) -> c_int {
    // SAFETY: Same contract.
    let Some(struct_size) = (unsafe { checked_size(attachment) }) else {
        return ERROR_ARGUMENT;
    };
    // SAFETY: Same contract.
    let attachments = unsafe { reader.as_ref() }.map_or(&[][..], |reader| &reader.attachments);
    let Some(found) = usize::try_from(index).ok().and_then(|index| attachments.get(index)) else {
        return ERROR_ARGUMENT;
    };
    // SAFETY: It has room for the structure.
    unsafe {
        attachment.write(XmfWebMAttachment {
            struct_size,
            reserved: 0,
            name: or_null(found.name.as_ref()),
            media_type: or_null(found.media_type.as_ref()),
            description: or_null(found.description.as_ref()),
            size: found.size,
        });
    }
    0
}

/// Reads a part of an attachment. Returns 0 or an error.
///
/// # Safety
///
/// `reader` must be null or valid, and not be in use elsewhere. `buffer` must be null or writable for `size` bytes, and `read` must
/// be null or writable.
#[no_mangle]
pub unsafe extern "C" fn XmfWebMReader_ReadAttachment(
    reader: *mut XmfWebMReader,
    index: u32,
    offset: u64,
    buffer: *mut u8,
    size: usize,
    read: *mut usize,
) -> c_int {
    let (code, count) = guard((ERROR_INTERNAL, 0), || {
        // SAFETY: Same contract.
        let reader = unsafe { reader.as_mut() };
        let index = usize::try_from(index).unwrap_or(usize::MAX);
        let Some(reader) = reader.filter(|reader| index < reader.attachments.len()) else {
            return (ERROR_ARGUMENT, 0);
        };
        if read.is_null() || buffer.is_null() || isize::try_from(size).is_err() {
            return (ERROR_ARGUMENT, 0);
        }
        // SAFETY: The caller guarantees that these bytes are writable. They may have no value yet.
        unsafe { buffer.write_bytes(0, size) };
        // SAFETY: They now have one, and nothing else uses them.
        let buffer = unsafe { slice::from_raw_parts_mut(buffer, size) };
        let result = reader.reader.read_attachment(index, offset, buffer);
        result.map_or_else(|error| (to_code(&error), 0), |count| (0, count))
    });
    if !read.is_null() {
        // SAFETY: The caller guarantees that it is writable.
        unsafe { read.write(count) };
    }
    code
}

/// Skips the frames of a track, or returns them again. Returns 0 or an error.
///
/// # Safety
///
/// `reader` must be null or valid, and not be in use elsewhere.
#[no_mangle]
pub unsafe extern "C" fn XmfWebMReader_SetTrackEnabled(reader: *mut XmfWebMReader, track: u32, enabled: bool) -> c_int {
    guard(ERROR_INTERNAL, || {
        // SAFETY: Same contract.
        let Some(reader) = (unsafe { reader.as_mut() }) else {
            return ERROR_ARGUMENT;
        };
        let index = usize::try_from(track).ok().and_then(|track| track.checked_sub(1));
        let Some(number) = index.and_then(|index| reader.reader.header().track_number(index)) else {
            return ERROR_ARGUMENT;
        };
        reader.reader.set_track_enabled(number, enabled);
        0
    })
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
        // The other additions depend on the file.
        let alpha = packet.additions.iter().find(|addition| addition.id == ALPHA_ID);
        let alpha = alpha.map(|addition| &addition.data).filter(|data| !data.is_empty());
        let texts = reader.texts.get(usize::from(packet.frame.track.get()) - 1);
        let data = match texts.and_then(|texts| texts.h264.as_ref()) {
            None => packet.frame.data,
            Some(config) => {
                let unpacked = config.unpack(packet.frame.data, packet.frame.is_keyframe, &mut reader.frame);
                if unpacked.is_none() {
                    return ERROR_INVALID_FILE;
                }
                &reader.frame
            }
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
                data: data.as_ptr(),
                size: data.len(),
                alpha: alpha.map_or(ptr::null(), |data| data.as_ptr()),
                alpha_size: alpha.map_or(0, Vec::len),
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
        let result = reader.reader.refresh();
        reader.update_metadata();
        result.map_or_else(|error| to_code(&error), |()| 0)
    })
}
