//! Calls the writer of WebM files as C code does, and reads the files again.

#![allow(unused_crate_dependencies)]
#![allow(clippy::unwrap_used)]
#![allow(clippy::cast_possible_truncation)] // The numbers of the frames are small.
#![allow(clippy::undocumented_unsafe_blocks)] // The pointers all come from live variables of the same test.
#![allow(clippy::multiple_unsafe_ops_per_block)]

use core::mem::{self, size_of_val};
use core::{ptr, slice};
use std::ffi::{c_char, c_int, CStr, CString};
use std::fs::{self, File};
use std::io::Cursor;
use std::path::PathBuf;
use std::{env, process};

use xmf_ffi::*;
use xmf_webm::{
    check_event_list, CodecId, Dimensions, EventListCheck, Frame, Muxer, Reader, RemuxOptions, SegmentHeader, TextCue,
    Track, TrackSettings,
};

const MS: u64 = 1_000_000;
const SECOND: u64 = 1000 * MS;

const VP8: u32 = 1;
const VP9: u32 = 2;
const AV1: u32 = 3;
const OPUS: u32 = 4;
const SUBTITLES: u32 = 6;
const METADATA: u32 = 9;

const ERROR_ARGUMENT: c_int = -1006;
const ERROR_ORDER: c_int = -1008;
const ERROR_NO_FRAME: c_int = -1009;

/// Starts of key frames.
const VP9_KEY_FRAME: &[u8] = &[0x82, 0x49, 0x83, 0x42, 0, 0x27, 0xF0, 0x16, 0x76, 0x06];
const AV1_HEADER: &[u8] = &[
    0x12, 0, 0x0A, 0x0B, 0, 0, 0, 0x24, 0xCF, 0x7F, 0x0D, 0xBF, 0xFF, 0x38, 0x08,
];

struct TempFile(PathBuf);

impl TempFile {
    fn new(name: &str) -> Self {
        Self(env::temp_dir().join(format!("xmf-ffi-writer-{}-{name}", process::id())))
    }

    fn text(&self) -> CString {
        CString::new(self.0.to_str().unwrap()).unwrap()
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

struct Writer(*mut XmfWebMWriter);

impl Writer {
    fn new() -> Self {
        let writer = XmfWebMWriter_New();
        assert!(!writer.is_null());
        Self(writer)
    }

    fn to_file(file: &TempFile) -> Self {
        let writer = Self::new();
        assert_eq!(unsafe { XmfWebMWriter_SetFileName(writer.0, file.text().as_ptr()) }, 0);
        writer
    }

    fn add(&self, info: &XmfWebMTrackInfo) -> c_int {
        unsafe { XmfWebMWriter_AddTrack(self.0, info) }
    }

    fn write_frame(&self, track: u32, time: u64, flags: u32, data: &[u8]) -> c_int {
        let mut frame: XmfWebMFrame = unsafe { mem::zeroed() };
        frame.struct_size = u32::try_from(size_of_val(&frame)).unwrap();
        frame.track = track;
        frame.time = time;
        frame.flags = flags;
        frame.data = data.as_ptr();
        frame.size = data.len();
        unsafe { XmfWebMWriter_WriteFrame(self.0, &frame) }
    }

    fn write_text(&self, track: u32, time: u64, duration: u64, text: &str) -> c_int {
        let text = CString::new(text).unwrap();
        unsafe { XmfWebMWriter_WriteText(self.0, track, time, duration, text.as_ptr()) }
    }

    fn add_chapter(&self, start: u64, end: u64, title: Option<&str>) -> c_int {
        let title = title.map(|title| CString::new(title).unwrap());
        let mut chapter: XmfWebMChapter = unsafe { mem::zeroed() };
        chapter.struct_size = u32::try_from(size_of_val(&chapter)).unwrap();
        (chapter.start, chapter.end) = (start, end);
        chapter.title = title.as_ref().map_or(ptr::null(), |title| title.as_ptr());
        unsafe { XmfWebMWriter_AddChapter(self.0, &chapter) }
    }

    fn add_tag(&self, track: u32, name: &str, value: &str, language: &str) -> c_int {
        let [name, value, language] = [name, value, language].map(|text| CString::new(text).unwrap());
        let mut tag: XmfWebMTag = unsafe { mem::zeroed() };
        tag.struct_size = u32::try_from(size_of_val(&tag)).unwrap();
        (tag.track, tag.name, tag.value, tag.language) = (track, name.as_ptr(), value.as_ptr(), language.as_ptr());
        unsafe { XmfWebMWriter_AddTag(self.0, &tag) }
    }

    fn finish(&self) -> c_int {
        unsafe { XmfWebMWriter_Finish(self.0) }
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        unsafe { XmfWebMWriter_Free(self.0) };
    }
}

fn new_info() -> XmfWebMTrackInfo {
    let mut info: XmfWebMTrackInfo = unsafe { mem::zeroed() };
    info.struct_size = u32::try_from(size_of_val(&info)).unwrap();
    info
}

fn video(codec: u32) -> XmfWebMTrackInfo {
    let mut info = new_info();
    (info.kind, info.codec, info.width, info.height) = (1, codec, 640, 360);
    info
}

fn text(codec: u32) -> XmfWebMTrackInfo {
    let mut info = new_info();
    (info.kind, info.codec) = (3, codec);
    info
}

fn opus() -> XmfWebMTrackInfo {
    const HEAD: &[u8] = b"OpusHead";
    let mut info = new_info();
    (info.kind, info.codec, info.channels, info.sampling_frequency) = (2, OPUS, 2, 48_000.0);
    (info.codec_private, info.codec_private_size) = (HEAD.as_ptr(), HEAD.len());
    info
}

/// Returns the track, the time in milliseconds, the mark of key frames and the data of all the frames.
fn read(bytes: &[u8]) -> Vec<(u8, u64, bool, Vec<u8>)> {
    let mut reader = Reader::new(Cursor::new(bytes)).unwrap();
    let mut frames = Vec::new();
    while let Some(packet) = reader.next_frame().unwrap() {
        let frame = packet.frame;
        frames.push((
            frame.track.get(),
            frame.timestamp_ns / MS,
            frame.is_keyframe,
            frame.data.to_vec(),
        ));
    }
    frames
}

#[test]
fn what_the_reader_returns_can_be_written() {
    let (first, second) = (TempFile::new("first é.webm"), TempFile::new("second.webm"));

    let writer = Writer::to_file(&first);
    let mut picture = video(VP8);
    (picture.display_width, picture.display_height) = (800, 360);
    (picture.color_primaries, picture.color_transfer) = (1, 13);
    (picture.color_matrix, picture.color_range) = (1, 2);
    picture.default_duration = 100 * MS;
    let (name, language) = (CString::new("Écran").unwrap(), CString::new("fr-CA").unwrap());
    (picture.name, picture.language) = (name.as_ptr(), language.as_ptr());
    assert_eq!(writer.add(&picture), 1);
    let mut sound = opus();
    (sound.codec_delay, sound.seek_pre_roll) = (6_500_000, 80 * MS);
    let language = CString::new("fre").unwrap();
    sound.language = language.as_ptr();
    assert_eq!(writer.add(&sound), 2);
    let mut other = opus();
    let id = CString::new("A_TEST").unwrap();
    (other.codec, other.codec_id, other.codec_private_size) = (0, id.as_ptr(), 0);
    assert_eq!(writer.add(&other), 3);
    for index in 0..40 {
        let time = index * 100 * MS;
        assert_eq!(
            writer.write_frame(1, time, u32::from(index % 10 == 0), &[1, index as u8]),
            0
        );
        assert_eq!(writer.write_frame(2, time, 0, &[2, index as u8]), 0);
        assert_eq!(writer.write_frame(3, time + 20 * MS, 0, &[3, index as u8]), 0);
    }
    assert_eq!(writer.finish(), 0);

    // Copies it with the C interface only.
    let writer = Writer::to_file(&second);
    unsafe {
        let mut error = 0;
        let reader = XmfWebMReader_Open(first.text().as_ptr(), &mut error);
        assert_eq!((error, XmfWebMReader_GetTrackCount(reader)), (0, 3));
        for track in 1..=3 {
            let mut info = new_info();
            assert_eq!(XmfWebMReader_GetTrack(reader, track, &mut info), 0);
            assert_eq!(writer.add(&info), c_int::try_from(track).unwrap());
        }
        let mut frame: XmfWebMFrame = mem::zeroed();
        frame.struct_size = u32::try_from(size_of_val(&frame)).unwrap();
        while XmfWebMReader_NextFrame(reader, &mut frame) == 1 {
            assert_eq!(XmfWebMWriter_WriteFrame(writer.0, &frame), 0);
        }
        XmfWebMReader_Close(reader);
    }
    assert_eq!(writer.finish(), 0);

    let (first, second) = (fs::read(&first.0).unwrap(), fs::read(&second.0).unwrap());
    let frames = read(&first);
    assert_eq!(frames.len(), 120);
    assert!(frames
        .iter()
        .all(|(track, time, is_key, _)| *is_key == (*track != 1 || time % 1000 == 0)));
    assert_eq!(frames, read(&second));

    let mut reader = Reader::new(Cursor::new(&first)).unwrap();
    let copy = Reader::new(Cursor::new(&second)).unwrap();
    assert_eq!(reader.seek(2500 * MS).unwrap(), Some(2000 * MS));
    assert_eq!(reader.duration_ns(), Some(3920 * MS));
    // The copy also knows how long the last picture lasts.
    assert_eq!(copy.duration_ns(), Some(4000 * MS));
    for (track, copy) in reader.header().tracks.iter().zip(&copy.header().tracks) {
        let mut copy = copy.clone();
        copy.uid = track.uid;
        assert_eq!(track, &copy);
    }
    let picture = &reader.header().tracks[0];
    assert_eq!(picture.name.as_deref(), Some("Écran".as_bytes()));
    assert_eq!(picture.language.as_deref(), Some(&b"und"[..]));
    assert_eq!(picture.language_bcp47.as_deref(), Some(&b"fr-CA"[..]));
    assert_eq!(reader.header().tracks[1].language.as_deref(), Some(&b"fre"[..]));
    let TrackSettings::Video(settings) = &picture.settings else {
        panic!("not a video track");
    };
    assert_eq!(settings.colour, Some(xmf_webm::Colour::full_range_bt709()));
}

#[test]
fn the_private_data_comes_from_the_first_frame() {
    for (codec, key_frame, is_required) in [(VP9, VP9_KEY_FRAME, false), (AV1, AV1_HEADER, true)] {
        let file = TempFile::new(&format!("private-{codec}.webm"));
        let private_data = || {
            let reader = Reader::new(File::open(&file.0).unwrap()).unwrap();
            reader.header().tracks[1].codec_private.clone()
        };

        // The header waits for the picture.
        let writer = Writer::to_file(&file);
        assert_eq!((writer.add(&opus()), writer.add(&video(codec))), (1, 2));
        assert_eq!(writer.write_frame(1, 0, 0, b"sound 0"), 0);
        assert_eq!(writer.write_frame(2, 10 * MS, 0, key_frame), ERROR_ARGUMENT);
        assert_eq!(writer.write_frame(2, 10 * MS, 1, b"damaged"), ERROR_ARGUMENT);
        assert_eq!(writer.write_frame(2, 20 * MS, 1, key_frame), 0);
        assert_eq!(writer.write_frame(1, 40 * MS, 0, b"sound 1"), 0);
        assert_eq!(writer.write_frame(2, 60 * MS, 0, b"picture"), 0);
        assert_eq!(writer.finish(), 0);
        let made = private_data().unwrap();
        assert!(made.len() >= 4, "{made:?}");
        let times: Vec<_> = read(&fs::read(&file.0).unwrap())
            .iter()
            .map(|frame| (frame.0, frame.1))
            .collect();
        assert_eq!(times, [(1, 0), (2, 20), (1, 40), (2, 60)]);

        // The one that is given stays.
        let writer = Writer::to_file(&file);
        let mut info = video(codec);
        (info.codec_private, info.codec_private_size) = (b"given".as_ptr(), 5);
        assert_eq!((writer.add(&opus()), writer.add(&info)), (1, 2));
        assert_eq!(writer.write_frame(2, 0, 1, key_frame), 0);
        assert_eq!(writer.finish(), 0);
        assert_eq!(private_data().as_deref(), Some(&b"given"[..]));

        // Another track is not lost when this one never starts, or starts late.
        for has_late_frame in [false, true] {
            let writer = Writer::to_file(&file);
            assert_eq!((writer.add(&video(VP8)), writer.add(&video(codec))), (1, 2));
            for index in 0..30 {
                assert_eq!(writer.write_frame(1, index * 100 * MS, 1, b"picture"), 0);
            }
            if has_late_frame {
                assert_eq!(writer.write_frame(2, 3 * SECOND, 1, key_frame), 0);
            }
            assert_eq!(writer.finish(), 0);
            assert_eq!(
                read(&fs::read(&file.0).unwrap()).len(),
                if has_late_frame { 31 } else { 30 }
            );
            assert_eq!(private_data().is_some(), is_required);
        }
    }
}

#[test]
fn frames_must_be_in_order() {
    let file = TempFile::new("order.webm");
    let writer = Writer::to_file(&file);
    assert_eq!((writer.add(&video(VP8)), writer.add(&opus())), (1, 2));
    assert_eq!(writer.write_frame(1, 100 * MS, 1, b"0"), 0);
    // The sound waits in the muxer, which does not check its order.
    assert_eq!(writer.write_frame(2, 500 * MS, 0, b"1"), 0);
    assert_eq!(writer.write_frame(2, 499 * MS, 0, b"late"), ERROR_ORDER);
    assert_eq!(writer.write_frame(1, 99 * MS, 1, b"late"), ERROR_ORDER);
    // A picture can be older than the sound.
    assert_eq!(writer.write_frame(1, 490 * MS, 1, b"2"), 0);
    assert_eq!(writer.write_frame(2, 500 * MS, 0, b"x"), 0);
    assert_eq!(writer.write_frame(2, 510 * MS, 0, b"3"), 0);
    // More than what a cluster can hold.
    assert_eq!(writer.write_frame(1, 200 * SECOND, 1, b"4"), 0);
    assert_eq!(writer.finish(), 0);
    let data: Vec<_> = read(&fs::read(&file.0).unwrap())
        .into_iter()
        .map(|frame| frame.3)
        .collect();
    assert_eq!(data, [b"0", b"2", b"1", b"x", b"3", b"4"]);

    // Without video, a frame is not older than the last one of any track.
    let writer = Writer::to_file(&file);
    assert_eq!((writer.add(&opus()), writer.add(&opus())), (1, 2));
    assert_eq!(writer.write_frame(1, 500 * MS, 0, b"0"), 0);
    assert_eq!(writer.write_frame(2, 499 * MS, 0, b"late"), ERROR_ORDER);
    assert_eq!(writer.write_frame(2, 500 * MS, 0, b"1"), 0);
    assert_eq!(writer.finish(), 0);
}

#[test]
fn late_tracks_do_not_break_the_file() {
    let file = TempFile::new("late.webm");
    // The first picture comes after a minute of sound, and one of the sounds is late.
    for codec in [VP8, VP9] {
        let writer = Writer::to_file(&file);
        assert_eq!(
            (writer.add(&opus()), writer.add(&video(codec)), writer.add(&opus())),
            (1, 2, 3)
        );
        for second in 10..=60 {
            assert_eq!(writer.write_frame(1, second * SECOND, 0, b"sound"), 0);
        }
        assert_eq!(writer.write_frame(3, 5 * SECOND, 0, b"late"), 0);
        assert_eq!(writer.write_frame(3, 25 * SECOND, 0, b"late"), 0);
        assert_eq!(writer.write_frame(2, 50 * SECOND, 1, VP9_KEY_FRAME), 0);
        assert_eq!(writer.write_frame(1, 61 * SECOND, 0, b"sound"), 0);
        assert_eq!(writer.write_frame(2, 62 * SECOND, 1, VP9_KEY_FRAME), 0);
        assert_eq!(writer.finish(), 0);
        let frames = read(&fs::read(&file.0).unwrap());
        assert_eq!(frames.len(), 56);
        let sounds: Vec<_> = frames
            .iter()
            .filter(|frame| frame.0 != 2)
            .map(|frame| frame.1)
            .collect();
        assert!(sounds.windows(2).all(|pair| pair[0] <= pair[1]), "{sounds:?}");
    }
}

fn c_text(text: &str) -> CString {
    CString::new(text).unwrap()
}

fn to_string(text: *const c_char) -> Option<String> {
    (!text.is_null()).then(|| unsafe { CStr::from_ptr(text) }.to_str().unwrap().to_owned())
}

type Chapter = (u64, u64, Option<String>, Option<String>);

/// Start and end in milliseconds, title and language.
fn chapters(reader: *mut XmfWebMReader) -> Vec<Chapter> {
    let get = |index| unsafe {
        let mut chapter: XmfWebMChapter = mem::zeroed();
        chapter.struct_size = u32::try_from(size_of_val(&chapter)).unwrap();
        assert_eq!(XmfWebMReader_GetChapter(reader, index, &mut chapter), 0);
        let texts = (to_string(chapter.title), to_string(chapter.language));
        (chapter.start / MS, chapter.end / MS, texts.0, texts.1)
    };
    (0..unsafe { XmfWebMReader_GetChapterCount(reader) }).map(get).collect()
}

/// Track, name, value and language.
fn tags(reader: *mut XmfWebMReader) -> Vec<(u32, String, String, Option<String>)> {
    let get = |index| unsafe {
        let mut tag: XmfWebMTag = mem::zeroed();
        tag.struct_size = u32::try_from(size_of_val(&tag)).unwrap();
        assert_eq!(XmfWebMReader_GetTag(reader, index, &mut tag), 0);
        let (name, value) = (to_string(tag.name).unwrap(), to_string(tag.value).unwrap());
        (tag.track, name, value, to_string(tag.language))
    };
    (0..unsafe { XmfWebMReader_GetTagCount(reader) }).map(get).collect()
}

#[test]
fn texts_chapters_and_tags_are_in_the_file() {
    let (file, copy) = (TempFile::new("events.webm"), TempFile::new("events-copy.webm"));
    // The header of VP9 waits for the first picture, with the text and the tags.
    for codec in [VP8, VP9] {
        let writer = Writer::to_file(&file);
        assert_eq!(writer.add(&text(METADATA)), 1);
        assert_eq!((writer.add(&video(codec)), writer.add(&text(SUBTITLES))), (2, 3));
        assert_eq!(writer.add_tag(0, "USER", "someone é", ""), 0);
        assert_eq!(writer.write_text(1, 0, 3 * SECOND, "window: Éditeur"), 0);
        assert_eq!(writer.add_tag(2, "TITLE", "Screen", "fr-CA"), 0);
        for second in 0..10 {
            assert_eq!(writer.write_frame(2, second * SECOND, 1, VP9_KEY_FRAME), 0);
        }
        // A frame can have settings, and come from the reader.
        let cue = b"id\nline:0\ntwo\nlines";
        assert_eq!(writer.write_frame(3, 9 * SECOND, 0, cue), 0);
        assert_eq!(writer.write_text(1, 9500 * MS, 60 * SECOND, "alert: disk"), 0);
        assert_eq!(writer.add_chapter(9 * SECOND, 0, Some("Alert")), 0);
        assert_eq!(writer.add_chapter(0, 2 * SECOND, None), 0);
        assert_eq!(writer.add_tag(0, "ALERTS", "1", "eng"), 0);
        assert_eq!(writer.finish(), 0);

        // All of it can go to the start of the file.
        let mut options = RemuxOptions::default();
        options.keep_all = true;
        xmf_webm::remux_file_with(&file.0, &copy.0, options).unwrap();

        for file in [&file, &copy] {
            let mut error = 0;
            let reader = unsafe { XmfWebMReader_Open(file.text().as_ptr(), &mut error) };
            assert_eq!((error, unsafe { XmfWebMReader_GetTrackCount(reader) }), (0, 3));
            let kinds = [1, 2, 3].map(|track| {
                let mut info = new_info();
                assert_eq!(unsafe { XmfWebMReader_GetTrack(reader, track, &mut info) }, 0);
                (info.kind, info.codec)
            });
            assert_eq!(kinds, [(3, METADATA), (1, codec), (3, SUBTITLES)]);
            let input = Cursor::new(fs::read(&file.0).unwrap());
            assert_eq!(check_event_list(input).unwrap(), EventListCheck::Right);
            let (title, language) = (Some("Alert".to_owned()), Some("eng".to_owned()));
            assert_eq!(chapters(reader), [(0, 2000, None, None), (9000, 0, title, language)]);
            let mut found = tags(reader);
            found.sort();
            let expected = [
                (0, "ALERTS", "1", Some("eng")),
                (0, "USER", "someone é", None),
                (2, "TITLE", "Screen", Some("fr-CA")),
            ]
            .map(|(track, name, value, language)| (track, name.into(), value.into(), language.map(str::to_owned)));
            assert_eq!(found, expected);

            // Only the text.
            let mut texts = Vec::new();
            unsafe {
                assert_eq!(XmfWebMReader_SetTrackEnabled(reader, 2, false), 0);
                assert_eq!(XmfWebMReader_SetTrackEnabled(reader, 4, false), ERROR_ARGUMENT);
                let mut frame: XmfWebMFrame = mem::zeroed();
                frame.struct_size = u32::try_from(size_of_val(&frame)).unwrap();
                while XmfWebMReader_NextFrame(reader, &mut frame) == 1 {
                    let data = slice::from_raw_parts(frame.data, frame.size);
                    let cue = TextCue::parse(data).unwrap();
                    texts.push((
                        frame.track,
                        frame.time / MS,
                        frame.duration / MS,
                        cue.settings.to_owned(),
                        cue.text.to_owned(),
                    ));
                }
                XmfWebMReader_Close(reader);
            }
            let expected = [
                (1, 0, 3000, "", "window: Éditeur"),
                (3, 9000, 0, "line:0", "two\nlines"),
                (1, 9500, 60_000, "", "alert: disk"),
            ];
            let expected = expected.map(|text| (text.0, text.1, text.2, text.3.to_owned(), text.4.to_owned()));
            assert_eq!(texts, expected);
        }
    }
}

#[test]
fn the_flags_ids_and_binary_tags_are_in_the_file() {
    let (first, second) = (TempFile::new("details.webm"), TempFile::new("details-copy.webm"));
    let mut picture = video(VP8);
    // Disabled, not the default one, interlaced and transparent.
    picture.flags = 1 | 2 | 8 | 16;
    let mut subtitles = text(SUBTITLES);
    subtitles.flags = 4;
    let (name, title, value) = (c_text("PICTURE"), c_text("TITLE"), c_text("Titre"));
    let (id, start) = (c_text("intro"), c_text("Start"));
    let mut tag: XmfWebMTag = unsafe { mem::zeroed() };
    tag.struct_size = u32::try_from(size_of_val(&tag)).unwrap();
    let mut binary = tag;
    (binary.name, binary.data, binary.data_size) = (name.as_ptr(), [0, 255, 0].as_ptr(), 3);
    let mut translated = tag;
    (translated.name, translated.value, translated.flags) = (title.as_ptr(), value.as_ptr(), 1);
    let mut chapter: XmfWebMChapter = unsafe { mem::zeroed() };
    chapter.struct_size = u32::try_from(size_of_val(&chapter)).unwrap();
    (chapter.title, chapter.id) = (start.as_ptr(), id.as_ptr());

    let writer = Writer::to_file(&first);
    assert_eq!((writer.add(&picture), writer.add(&subtitles)), (1, 2));
    unsafe {
        assert_eq!(XmfWebMWriter_AddTag(writer.0, &binary), 0);
        assert_eq!(XmfWebMWriter_AddTag(writer.0, &translated), 0);
        // Both values, then none.
        let mut wrong = binary;
        wrong.value = value.as_ptr();
        assert_eq!(XmfWebMWriter_AddTag(writer.0, &wrong), ERROR_ARGUMENT);
        wrong = translated;
        wrong.value = ptr::null();
        assert_eq!(XmfWebMWriter_AddTag(writer.0, &wrong), ERROR_ARGUMENT);
        assert_eq!(XmfWebMWriter_AddChapter(writer.0, &chapter), 0);
    }
    assert_eq!(writer.write_frame(1, 0, 1, b"key"), 0);
    assert_eq!(writer.finish(), 0);

    // The second file is a copy made with what is read from the first one.
    let writer = Writer::to_file(&second);
    for (file, copy) in [(&first, Some(&writer)), (&second, None)] {
        let mut error = 0;
        let reader = unsafe { XmfWebMReader_Open(file.text().as_ptr(), &mut error) };
        assert_eq!(error, 0);
        for (track, flags) in [(1, 1 | 2 | 8 | 16), (2, 4)] {
            let mut info = new_info();
            assert_eq!(unsafe { XmfWebMReader_GetTrack(reader, track, &mut info) }, 0);
            assert_eq!(info.flags, flags);
            if let Some(writer) = copy {
                assert_eq!(writer.add(&info), c_int::try_from(track).unwrap());
            }
        }
        assert_eq!(unsafe { XmfWebMReader_GetTagCount(reader) }, 2);
        let (mut binary, mut translated, mut chapter) = (tag, tag, chapter);
        unsafe {
            assert_eq!(XmfWebMReader_GetTag(reader, 0, &mut binary), 0);
            assert_eq!(XmfWebMReader_GetTag(reader, 1, &mut translated), 0);
            assert_eq!(XmfWebMReader_GetChapter(reader, 0, &mut chapter), 0);
            assert!(binary.value.is_null() && binary.flags == 0);
            assert_eq!(slice::from_raw_parts(binary.data, binary.data_size), [0, 255, 0]);
        }
        assert_eq!(to_string(binary.name).as_deref(), Some("PICTURE"));
        assert!(translated.data.is_null() && translated.data_size == 0);
        assert_eq!(translated.flags, 1);
        assert_eq!(to_string(translated.value).as_deref(), Some("Titre"));
        assert_eq!(to_string(chapter.id).as_deref(), Some("intro"));
        if let Some(writer) = copy {
            unsafe {
                assert_eq!(XmfWebMWriter_AddTag(writer.0, &binary), 0);
                assert_eq!(XmfWebMWriter_AddTag(writer.0, &translated), 0);
                assert_eq!(XmfWebMWriter_AddChapter(writer.0, &chapter), 0);
            }
            assert_eq!(writer.write_frame(1, 0, 1, b"key"), 0);
            assert_eq!(writer.finish(), 0);
        }
        unsafe { XmfWebMReader_Close(reader) };
    }

    // The transparency of a file is told.
    let mut header = SegmentHeader::new("test");
    let mut track = Track::video(CodecId::Vp8, Dimensions::new(64, 48));
    track.video_settings_mut().unwrap().has_alpha = true;
    let track = header.add_track(track).unwrap();
    let mut muxer = Muxer::new_seekable(File::create(&first.0).unwrap(), header).unwrap();
    let frame = Frame {
        track,
        timestamp_ns: 0,
        is_keyframe: true,
        discard_padding_ns: None,
        data: b"key",
    };
    muxer.write_frame(frame).unwrap();
    drop(muxer.finalize().unwrap());
    let mut info = new_info();
    unsafe {
        let reader = XmfWebMReader_Open(first.text().as_ptr(), ptr::null_mut());
        assert_eq!(XmfWebMReader_GetTrack(reader, 1, &mut info), 0);
        XmfWebMReader_Close(reader);
    }
    assert_eq!(info.flags, 16);
}

#[test]
fn wrong_texts_chapters_and_tags_are_refused() {
    let file = TempFile::new("wrong-events.webm");
    let writer = Writer::to_file(&file);
    let mut wrong = text(VP8);
    assert_eq!(writer.add(&wrong), ERROR_ARGUMENT);
    (wrong.kind, wrong.codec) = (2, METADATA);
    assert_eq!(writer.add(&wrong), ERROR_ARGUMENT);
    assert_eq!((writer.add(&video(VP8)), writer.add(&text(METADATA))), (1, 2));

    assert_eq!(writer.add_tag(3, "A", "B", ""), ERROR_ARGUMENT);
    assert_eq!(writer.add_tag(0, "", "B", ""), ERROR_ARGUMENT);
    assert_eq!(writer.add_tag(0, "A", "", ""), ERROR_ARGUMENT);
    assert_eq!(writer.add_chapter(SECOND, 1, None), ERROR_ARGUMENT);
    assert_eq!(writer.add_chapter(u64::MAX, 0, None), ERROR_ARGUMENT);
    unsafe {
        assert_eq!(XmfWebMWriter_AddTag(writer.0, ptr::null()), ERROR_ARGUMENT);
        assert_eq!(XmfWebMWriter_AddChapter(writer.0, ptr::null()), ERROR_ARGUMENT);
        assert_eq!(XmfWebMWriter_WriteText(writer.0, 2, 0, 0, ptr::null()), ERROR_ARGUMENT);
        assert_eq!(XmfWebMReader_GetChapterCount(ptr::null()), 0);
        assert_eq!(XmfWebMReader_GetTagCount(ptr::null()), 0);
        let mut chapter: XmfWebMChapter = mem::zeroed();
        chapter.struct_size = u32::try_from(size_of_val(&chapter)).unwrap();
        assert_eq!(XmfWebMReader_GetChapter(ptr::null(), 0, &mut chapter), ERROR_ARGUMENT);
        chapter.struct_size -= 1;
        assert_eq!(XmfWebMWriter_AddChapter(writer.0, &chapter), ERROR_ARGUMENT);
    }

    assert_eq!(writer.write_frame(1, SECOND, 1, b"picture"), 0);
    // This is not a cue.
    assert_eq!(writer.write_frame(2, SECOND, 0, b"text"), ERROR_ARGUMENT);
    assert_eq!(writer.write_text(2, 0, 0, "late"), ERROR_ORDER);
    assert_eq!(writer.write_text(2, SECOND, 0, ""), 0);
    assert_eq!(writer.finish(), 0);
    assert_eq!(writer.add_tag(0, "A", "B", ""), ERROR_ARGUMENT);
    assert_eq!(writer.add_chapter(0, 0, None), ERROR_ARGUMENT);
    assert_eq!(read(&fs::read(&file.0).unwrap()).len(), 2);
}

#[test]
fn a_live_stream_goes_to_a_buffer() {
    let writer = Writer::new();
    let buffer = XmfBipBuffer_New(1 << 16);
    assert_eq!(unsafe { XmfWebMWriter_SetBipBuffer(writer.0, buffer) }, 0);
    assert_eq!(writer.add(&video(VP8)), 1);
    let mut stream = vec![0; 1 << 16];
    let mut len = 0;
    for index in 0..30 {
        assert_eq!(writer.write_frame(1, index * SECOND, 1, &[index as u8]), 0);
        let rest = &mut stream[len..];
        let size = unsafe { XmfBipBuffer_Read(buffer, rest.as_mut_ptr(), rest.len()) };
        // Each frame is there at once.
        assert!(size > 0);
        len += usize::try_from(size).unwrap();
    }
    unsafe { XmfBipBuffer_Free(buffer) };
    // The writer keeps its own access to the buffer.
    assert_eq!(writer.write_frame(1, 30 * SECOND, 1, b"unread"), 0);
    assert_eq!(writer.finish(), 0);
    assert_eq!(read(&stream[..len]).len(), 30);
}

#[test]
fn the_index_can_be_at_the_start() {
    let file = TempFile::new("cues.webm");
    for room in [0, 4096] {
        let writer = Writer::to_file(&file);
        assert_eq!(unsafe { XmfWebMWriter_SetCuesRoom(writer.0, room) }, 0);
        assert_eq!(writer.add(&video(VP8)), 1);
        for index in 0..20 {
            assert_eq!(writer.write_frame(1, index * SECOND, 1, b"picture"), 0);
        }
        assert_eq!(writer.finish(), 0);
        let bytes = fs::read(&file.0).unwrap();
        let find = |id: &[u8]| bytes.windows(4).rposition(|window| window == id).unwrap();
        let (cues, cluster) = (find(&[0x1C, 0x53, 0xBB, 0x6B]), find(&[0x1F, 0x43, 0xB6, 0x75]));
        assert_eq!(cues < cluster, room > 0);
    }
}

#[test]
fn a_file_that_is_not_finished_can_be_read() {
    let file = TempFile::new("unfinished.webm");
    let writer = Writer::to_file(&file);
    assert_eq!(writer.add(&video(VP8)), 1);
    assert!(!file.0.exists());
    for index in 0..100 {
        assert_eq!(writer.write_frame(1, index * SECOND, 1, &[7; 1000]), 0);
    }
    assert!(read(&fs::read(&file.0).unwrap()).len() > 90);
    drop(writer);
    assert_eq!(read(&fs::read(&file.0).unwrap()).len(), 100);
}

#[test]
fn wrong_calls_give_errors() {
    let file = TempFile::new("errors.webm");
    let writer = Writer::new();
    let null = ptr::null_mut();
    unsafe {
        XmfWebMWriter_Free(null);
        assert_eq!(XmfWebMWriter_Finish(null), ERROR_ARGUMENT);
        assert_eq!(XmfWebMWriter_SetFileName(null, file.text().as_ptr()), ERROR_ARGUMENT);
        assert_eq!(XmfWebMWriter_SetFileName(writer.0, ptr::null()), ERROR_ARGUMENT);
        assert_eq!(XmfWebMWriter_SetBipBuffer(writer.0, ptr::null_mut()), ERROR_ARGUMENT);
        assert_eq!(XmfWebMWriter_SetCuesRoom(writer.0, (16 << 20) + 1), ERROR_ARGUMENT);
        assert_eq!(XmfWebMWriter_AddTrack(writer.0, ptr::null()), ERROR_ARGUMENT);
        assert_eq!(XmfWebMWriter_WriteFrame(writer.0, ptr::null()), ERROR_ARGUMENT);
    }

    type Change = fn(&mut XmfWebMTrackInfo);
    let video_changes: [Change; 14] = [
        |info| info.struct_size -= 1,
        |info| info.kind = 0,
        |info| info.kind = 2,
        |info| info.codec = 0,
        |info| info.codec = 99,
        |info| info.codec = OPUS,
        |info| info.width = 0,
        |info| info.color_range = 9,
        |info| info.codec_private_size = 5,
        |info| info.encoding = 1,
        // Files cannot have these times.
        |info| info.codec_delay = 1 << 63,
        |info| info.seek_pre_roll = 1 << 63,
        |info| info.default_duration = 1 << 63,
        |info| {
            const LATIN1: &[u8] = b"\xC9cran\0";
            info.name = LATIN1.as_ptr().cast();
        },
    ];
    for (index, change) in video_changes.iter().enumerate() {
        let mut info = video(VP8);
        change(&mut info);
        assert_eq!(writer.add(&info), ERROR_ARGUMENT, "change {index}");
    }
    let audio_changes: [Change; 4] = [
        |info| info.codec_private_size = 0,
        |info| info.channels = 0,
        |info| info.sampling_frequency = 0.0,
        |info| info.sampling_frequency = f64::NAN,
    ];
    for (index, change) in audio_changes.iter().enumerate() {
        let mut info = opus();
        change(&mut info);
        assert_eq!(writer.add(&info), ERROR_ARGUMENT, "change {index}");
    }

    assert_eq!(writer.finish(), ERROR_NO_FRAME);
    let writer = Writer::new();
    assert_eq!(writer.add(&video(VP8)), 1);
    // There is no output.
    assert_eq!(writer.write_frame(1, 0, 1, b"0"), ERROR_ARGUMENT);
    let missing = TempFile::new("missing").0.join("file.webm");
    let missing = CString::new(missing.to_str().unwrap()).unwrap();
    assert_eq!(unsafe { XmfWebMWriter_SetFileName(writer.0, missing.as_ptr()) }, 0);
    assert_eq!(writer.write_frame(1, 0, 1, b"0"), -1001);
    // Another name can be tried.
    assert_eq!(unsafe { XmfWebMWriter_SetFileName(writer.0, file.text().as_ptr()) }, 0);
    for (track, data) in [(0, &b"0"[..]), (2, b"0"), (1, b"")] {
        assert_eq!(writer.write_frame(track, 0, 1, data), ERROR_ARGUMENT);
    }
    assert_eq!(writer.write_frame(1, 1 << 63, 1, b"0"), ERROR_ARGUMENT);
    assert!(!file.0.exists());
    assert_eq!(writer.write_frame(1, 0, 1, b"0"), 0);
    // It is too late for the settings.
    unsafe {
        assert_eq!(
            XmfWebMWriter_SetFileName(writer.0, file.text().as_ptr()),
            ERROR_ARGUMENT
        );
        assert_eq!(XmfWebMWriter_SetCuesRoom(writer.0, 100), ERROR_ARGUMENT);
    }
    assert_eq!(writer.add(&video(VP8)), ERROR_ARGUMENT);
    assert_eq!(writer.finish(), 0);
    assert_eq!(writer.write_frame(1, SECOND, 1, b"1"), ERROR_ARGUMENT);
    assert_eq!(writer.finish(), ERROR_ARGUMENT);
    assert_eq!(read(&fs::read(&file.0).unwrap()).len(), 1);
}

#[test]
fn the_transparency_is_in_the_file() {
    const TRANSPARENT: u32 = 16;
    let file = TempFile::new("transparency.webm");
    let writer = Writer::to_file(&file);
    let mut transparent = video(VP9);
    transparent.flags = TRANSPARENT;
    assert_eq!(writer.add(&transparent), 1);
    assert_eq!(writer.add(&video(VP8)), 2);

    let write = |track: u32, time: u64, alpha: *const u8, alpha_size: usize| {
        let mut frame: XmfWebMFrame = unsafe { mem::zeroed() };
        frame.struct_size = u32::try_from(size_of_val(&frame)).unwrap();
        (frame.track, frame.time, frame.flags) = (track, time * MS, 1);
        (frame.data, frame.size) = (VP9_KEY_FRAME.as_ptr(), VP9_KEY_FRAME.len());
        (frame.alpha, frame.alpha_size) = (alpha, alpha_size);
        unsafe { XmfWebMWriter_WriteFrame(writer.0, &frame) }
    };
    let alphas: [&[u8]; 3] = [b"first", b"", b"third"];
    // The first frame waits in the writer, since the header needs what is in it.
    for (time, alpha) in (0..).zip(alphas) {
        assert_eq!(write(1, time, alpha.as_ptr(), alpha.len()), 0);
    }
    assert_eq!(write(1, 3, ptr::null(), 5), ERROR_ARGUMENT);
    assert_eq!(write(2, 3, b"other".as_ptr(), 5), ERROR_ARGUMENT);
    assert_eq!(write(2, 3, ptr::null(), 0), 0);
    assert_eq!(writer.finish(), 0);

    let mut found = Vec::new();
    unsafe {
        let mut result = 0;
        let reader = XmfWebMReader_Open(file.text().as_ptr(), &mut result);
        assert_eq!(result, 0);
        let mut info = new_info();
        assert_eq!(XmfWebMReader_GetTrack(reader, 1, &mut info), 0);
        assert_eq!(info.flags, TRANSPARENT);
        assert_eq!(XmfWebMReader_GetTrack(reader, 2, &mut info), 0);
        assert_eq!(info.flags, 0);
        let mut frame: XmfWebMFrame = mem::zeroed();
        frame.struct_size = u32::try_from(size_of_val(&frame)).unwrap();
        while XmfWebMReader_NextFrame(reader, &mut frame) == 1 {
            assert_eq!(slice::from_raw_parts(frame.data, frame.size), VP9_KEY_FRAME);
            assert_eq!(frame.alpha.is_null(), frame.alpha_size == 0);
            let alpha = if frame.alpha.is_null() {
                Vec::new()
            } else {
                slice::from_raw_parts(frame.alpha, frame.alpha_size).to_vec()
            };
            found.push((frame.track, frame.time / MS, alpha));
        }
        XmfWebMReader_Close(reader);
    }
    let expected = [(1, 0, alphas[0]), (1, 1, alphas[1]), (1, 2, alphas[2]), (2, 3, b"")];
    assert_eq!(
        found,
        expected.map(|(track, time, alpha)| (track, time, alpha.to_vec()))
    );
}
