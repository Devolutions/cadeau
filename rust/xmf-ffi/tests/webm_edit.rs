//! Cuts, joins and splits WebM files as C code does.

#![allow(unused_crate_dependencies)]
#![allow(clippy::unwrap_used)]
#![allow(clippy::undocumented_unsafe_blocks)] // The pointers all come from live variables of the same test.

use core::ffi::c_char;
use core::ptr;
use std::ffi::CString;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::{env, process};

use xmf_ffi::*;
use xmf_webm::{
    remux_file_changed, Attachment, Chapter, ChapterList, CodecId, Dimensions, Edition, Encryption, Frame, FrameCipher,
    Muxer, Packet, Reader, RemuxOptions, SegmentHeader, Track,
};

const SECOND: u64 = 1_000_000_000;

const ERROR_OPEN: i32 = -1001;
const ERROR_INVALID_FILE: i32 = -1002;
const ERROR_ARGUMENT: i32 = -1006;
const ERROR_NOTHING: i32 = -1012;
const ERROR_DIFFERENT_VIDEO: i32 = -1013;
const ERROR_DIFFERENT_AUDIO: i32 = -1014;
const ERROR_DIFFERENT_KEY: i32 = -1017;
const ERROR_TRACK: i32 = -1019;

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let path = env::temp_dir().join(format!("xmf-ffi-edit-{name}-{}", process::id()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self, name: &str) -> CString {
        CString::new(self.0.join(name).to_str().unwrap()).unwrap()
    }

    /// Writes 10 seconds, with a keyframe each second.
    fn write(&self, name: &str, codec: CodecId, audio: Option<&[u8]>) -> CString {
        let mut header = SegmentHeader::new("tests");
        header.add_track(Track::video(codec, Dimensions::new(64, 48))).unwrap();
        if let Some(data) = audio {
            let mut track = Track::audio(CodecId::Vorbis, 48_000.0, 2);
            track.codec_private = Some(data.to_vec());
            header.add_track(track).unwrap();
        }
        let numbers: Vec<_> = (0..header.tracks.len())
            .map(|index| header.track_number(index).unwrap())
            .collect();
        let mut muxer = Muxer::new_seekable(File::create(self.0.join(name)).unwrap(), header).unwrap();
        for index in 0..100 {
            for track in &numbers {
                let frame = Frame {
                    track: *track,
                    timestamp_ns: index * SECOND / 10,
                    is_keyframe: index % 10 == 0,
                    discard_padding_ns: None,
                    data: &[7; 100],
                };
                muxer.write_frame(frame).unwrap();
            }
        }
        muxer.set_end(10 * SECOND);
        muxer.finalize().unwrap();
        self.path(name)
    }

    /// Duration, and number of frames.
    fn read(&self, name: &str) -> (u64, usize) {
        let mut reader = Reader::new(File::open(self.0.join(name)).unwrap()).unwrap();
        let mut count = 0;
        while reader.next_frame().unwrap().is_some() {
            count += 1;
        }
        (reader.duration_ns().unwrap(), count)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Writes 4 seconds of VP8 and of subtitles that WebM does not allow, with an attached file.
fn write_film(path: &Path) {
    let mut header = SegmentHeader::new("tests");
    header.is_matroska = true;
    let video = header
        .add_track(Track::video(CodecId::Vp8, Dimensions::new(64, 48)))
        .unwrap();
    let text = header.add_track(Track::subtitles("S_TEXT/ASS")).unwrap();
    let mut muxer = Muxer::new_seekable(File::create(path).unwrap(), header).unwrap();
    muxer
        .write_attachments(&[Attachment::new("a.ttf", "font/ttf", 4)], |_, _, buffer| {
            buffer.fill(7);
            Ok(buffer.len())
        })
        .unwrap();
    for index in 0..4 {
        for (track, data) in [(video, &[7; 100][..]), (text, b"0,0,Default,,0,0,0,,text")] {
            let frame = Frame {
                track,
                timestamp_ns: index * SECOND,
                is_keyframe: true,
                discard_padding_ns: None,
                data,
            };
            let mut packet = Packet::new(frame);
            packet.duration_ns = Some(SECOND);
            muxer.write_packet(packet).unwrap();
        }
    }
    muxer.finalize().unwrap();
}

#[test]
fn the_name_of_the_copy_tells_what_it_has() {
    let dir = TempDir::new("matroska");
    write_film(&dir.0.join("film.mkv"));
    let input = dir.path("film.mkv");
    for (name, is_complete) in [("a.mkv", true), ("b.MKA", true), ("c.webm", false), ("mkv", false)] {
        let output = dir.path(name);
        let (input, output) = (input.as_ptr(), output.as_ptr());
        let check = |name: &str| {
            let path = dir.0.join(name);
            let reader = Reader::new_complete(File::open(&path).unwrap()).unwrap();
            let is_matroska = reader.is_matroska();
            let found = (is_matroska, reader.header().tracks.len(), reader.attachments().len());
            let expected = if is_complete { (true, 2, 1) } else { (false, 1, 0) };
            assert_eq!(found, expected, "{name}");
            fs::remove_file(path).unwrap();
        };
        let result = unsafe { XmfWebM_CutFile(input, output, SECOND, 0, ptr::null_mut()) };
        assert_eq!(result, 0);
        check(name);
        let (inputs, starts) = ([input, input], ptr::null_mut());
        let result = unsafe { XmfWebM_JoinFiles(inputs.as_ptr(), 2, output, starts, ptr::null_mut()) };
        assert_eq!(result, 0);
        check(name);
        // With 3, the pictures are left out, since they are not valid.
        for flags in [0, 1] {
            let result = unsafe { XmfWebM_RepairFile(input, output, ptr::null(), flags, ptr::null_mut(), 0) };
            assert!(result >= 0, "{result}");
            check(name);
        }
        let result = unsafe { XmfWebM_ShortenFile(input, output, SECOND, 0, ptr::null_mut(), 0) };
        assert!(result >= 0, "{result}");
        check(name);
        if let Some((start, extension)) = name.split_once('.') {
            let result = unsafe { XmfWebM_SplitFile(input, output, 2 * SECOND, 0) };
            assert_eq!(result, 2);
            check(&format!("{start}-1.{extension}"));
            check(&format!("{start}-2.{extension}"));
        }
        // The function of the muxer does not look at the name.
        for (flags, expected) in [(0, (false, 1, 0)), (2, (false, 1, 0)), (4, (true, 2, 1))] {
            let result = unsafe { XmfWebMMuxer_RemuxEx(ptr::null_mut(), input, output, flags) };
            assert_eq!(result, 0);
            let reader = Reader::new_complete(File::open(dir.0.join(name)).unwrap()).unwrap();
            let found = (
                reader.is_matroska(),
                reader.header().tracks.len(),
                reader.attachments().len(),
            );
            assert_eq!(found, expected, "{name} {flags}");
        }
    }
}

#[test]
fn what_a_copy_leaves_out_is_known_before() {
    const SOUND: u32 = 1;
    const TEXT: u32 = 2;
    const CHAPTERS: u32 = 4;
    const OTHER_VIDEO: u32 = 16;
    const ATTACHMENTS: u32 = 128;

    let dir = TempDir::new("losses");
    let losses = |input: &CString, output: &str| {
        let mut losses = u32::MAX;
        let output = dir.path(output);
        let result = unsafe { XmfWebM_GetLosses(input.as_ptr(), output.as_ptr(), &mut losses) };
        (result, losses)
    };
    write_film(&dir.0.join("film.mkv"));
    let film = dir.path("film.mkv");
    for (output, expected) in [
        ("a.webm", TEXT | ATTACHMENTS),
        ("a", TEXT | ATTACHMENTS),
        ("a.MKV", 0),
        ("a.mka", 0),
    ] {
        assert_eq!(losses(&film, output), (0, expected), "{output}");
        assert!(!dir.0.join(output).exists());
    }
    let webm = dir.write("film.webm", CodecId::Vp8, Some(&[1]));
    assert_eq!(losses(&webm, "a.webm"), (0, 0));

    let mut header = SegmentHeader::new("tests");
    header.is_matroska = true;
    let vp8 = Track::video(CodecId::Vp8, Dimensions::new(64, 48));
    let vp8 = header.add_track(vp8).unwrap();
    for track in [
        Track::video(CodecId::Other(b"V_MPEG2".to_vec()), Dimensions::new(64, 48)),
        Track::audio(CodecId::Other(b"A_AC3".to_vec()), 48_000.0, 2),
    ] {
        header.add_track(track).unwrap();
    }
    let chapters = |names: &[&str]| -> Vec<_> { names.iter().map(|name| Chapter::new(0, name)).collect() };
    header.chapters = chapters(&["a", "b"]);
    header.other_chapters = vec![ChapterList::new(Edition::default(), chapters(&["c"]))];
    let mut muxer = Muxer::new_seekable(File::create(dir.0.join("other.mkv")).unwrap(), header).unwrap();
    muxer
        .write_frame(Frame {
            track: vp8,
            timestamp_ns: 0,
            is_keyframe: true,
            discard_padding_ns: None,
            data: &[7; 100],
        })
        .unwrap();
    muxer.finalize().unwrap();
    let other = dir.path("other.mkv");
    assert_eq!(losses(&other, "a.webm"), (0, SOUND | CHAPTERS | OTHER_VIDEO));
    assert_eq!(losses(&other, "a.mkv"), (0, 0));

    assert_eq!(losses(&dir.path("absent.mkv"), "a.webm"), (ERROR_OPEN, 0));
    assert_eq!(losses(&dir.path("absent.mkv"), "a.mkv"), (ERROR_OPEN, 0));
    fs::write(dir.0.join("text.webm"), b"text").unwrap();
    assert_eq!(losses(&dir.path("text.webm"), "a.webm"), (ERROR_INVALID_FILE, 0));
    let null = ptr::null();
    assert_eq!(
        unsafe { XmfWebM_GetLosses(film.as_ptr(), film.as_ptr(), ptr::null_mut()) },
        0
    );
    assert_eq!(
        unsafe { XmfWebM_GetLosses(null, film.as_ptr(), ptr::null_mut()) },
        ERROR_ARGUMENT
    );
    assert_eq!(
        unsafe { XmfWebM_GetLosses(film.as_ptr(), null, ptr::null_mut()) },
        ERROR_ARGUMENT
    );
}

#[test]
fn files_are_cut() {
    let dir = TempDir::new("cut");
    let input = dir.write("é.webm", CodecId::Vp8, None);
    let output = dir.path("output.webm");
    let cut = |start, end| {
        let mut real_start = u64::MAX;
        let result = unsafe { XmfWebM_CutFile(input.as_ptr(), output.as_ptr(), start, end, &mut real_start) };
        (result, real_start)
    };
    assert_eq!(cut(3 * SECOND + 1, 5 * SECOND), (0, 3 * SECOND));
    assert_eq!(dir.read("output.webm"), (2 * SECOND, 20));
    assert_eq!(cut(8 * SECOND, 0), (0, 8 * SECOND));
    assert_eq!(dir.read("output.webm"), (2 * SECOND, 20));
    assert_eq!(cut(3 * SECOND, 2 * SECOND), (ERROR_NOTHING, u64::MAX));

    let cut =
        |input: *const c_char, output: *const c_char| unsafe { XmfWebM_CutFile(input, output, 0, 0, ptr::null_mut()) };
    assert_eq!(cut(input.as_ptr(), output.as_ptr()), 0);
    assert_eq!(cut(ptr::null(), output.as_ptr()), ERROR_ARGUMENT);
    assert_eq!(cut(input.as_ptr(), ptr::null()), ERROR_ARGUMENT);
    assert_eq!(cut(input.as_ptr(), input.as_ptr()), ERROR_OPEN);
    assert_eq!(cut(dir.path("missing.webm").as_ptr(), output.as_ptr()), ERROR_OPEN);
    fs::write(dir.0.join("invalid.webm"), b"not a WebM file").unwrap();
    assert_eq!(
        cut(dir.path("invalid.webm").as_ptr(), output.as_ptr()),
        ERROR_INVALID_FILE
    );
}

#[test]
fn files_are_joined() {
    let dir = TempDir::new("join");
    let first = dir.write("first.webm", CodecId::Vp8, Some(b"a"));
    let video = dir.write("video.webm", CodecId::Vp9, Some(b"a"));
    let audio = dir.write("audio.webm", CodecId::Vp8, Some(b"b"));
    let missing = dir.path("missing.webm");
    let output = dir.path("output.webm");
    let join = |inputs: &[&CString]| {
        let inputs: Vec<_> = inputs.iter().map(|input| input.as_ptr()).collect();
        let count = u32::try_from(inputs.len()).unwrap();
        let mut starts = vec![u64::MAX; inputs.len()];
        let mut failed = u32::MAX;
        let result = unsafe {
            XmfWebM_JoinFiles(
                inputs.as_ptr(),
                count,
                output.as_ptr(),
                starts.as_mut_ptr(),
                &mut failed,
            )
        };
        (result, starts, failed)
    };
    assert_eq!(join(&[&first, &first]), (0, vec![0, 10 * SECOND], u32::MAX));
    assert_eq!(dir.read("output.webm"), (20 * SECOND, 400));

    let old = vec![u64::MAX; 2];
    assert_eq!(join(&[&first, &video]), (ERROR_DIFFERENT_VIDEO, old.clone(), 1));
    assert_eq!(join(&[&first, &audio]), (ERROR_DIFFERENT_AUDIO, old.clone(), 1));
    assert_eq!(join(&[&missing, &first]), (ERROR_OPEN, old.clone(), 0));
    assert_eq!(join(&[&first, &output]), (ERROR_OPEN, old, 2));
    assert_eq!(join(&[]), (ERROR_ARGUMENT, vec![], 0));

    let join = |inputs: &[*const c_char], output: *const c_char| {
        let count = u32::try_from(inputs.len()).unwrap();
        unsafe { XmfWebM_JoinFiles(inputs.as_ptr(), count, output, ptr::null_mut(), ptr::null_mut()) }
    };
    assert_eq!(join(&[first.as_ptr()], output.as_ptr()), 0);
    assert_eq!(join(&[first.as_ptr(), ptr::null()], output.as_ptr()), ERROR_ARGUMENT);
    assert_eq!(join(&[first.as_ptr()], ptr::null()), ERROR_ARGUMENT);
    let result = unsafe { XmfWebM_JoinFiles(ptr::null(), 1, output.as_ptr(), ptr::null_mut(), ptr::null_mut()) };
    assert_eq!(result, ERROR_ARGUMENT);
}

#[test]
fn files_are_split() {
    let dir = TempDir::new("split");
    let input = dir.write("input.webm", CodecId::Vp8, None);
    let split = |output: &str, max_duration, max_size| unsafe {
        XmfWebM_SplitFile(input.as_ptr(), dir.path(output).as_ptr(), max_duration, max_size)
    };
    assert_eq!(split("a.b.webm", 4 * SECOND, 0), 3);
    let files = ["a.b-1.webm", "a.b-2.webm", "a.b-3.webm"].map(|name| dir.read(name));
    assert_eq!(files, [(4 * SECOND, 40), (4 * SECOND, 40), (2 * SECOND, 20)]);
    assert!(!dir.0.join("a.b-4.webm").exists());

    let count = split("size", 0, 5_000);
    assert!(count > 1);
    for number in 1..=count {
        assert!(fs::metadata(dir.0.join(format!("size-{number}"))).unwrap().len() <= 5_000);
    }

    assert_eq!(split("c.webm", 0, 0), ERROR_ARGUMENT);
    let split = |input: *const c_char, output: *const c_char| unsafe { XmfWebM_SplitFile(input, output, 1, 0) };
    assert_eq!(split(ptr::null(), input.as_ptr()), ERROR_ARGUMENT);
    assert_eq!(split(input.as_ptr(), ptr::null()), ERROR_ARGUMENT);
    assert_eq!(split(input.as_ptr(), dir.path("..").as_ptr()), ERROR_ARGUMENT);
}

/// The real cipher is not needed to copy the frames.
struct TestCipher;

impl FrameCipher for TestCipher {
    fn apply(&mut self, iv: [u8; 8], data: &mut [u8]) {
        for byte in data {
            *byte ^= iv[7] | 0x80;
        }
    }
}

#[test]
fn encrypted_files_are_copied_without_the_key() {
    let dir = TempDir::new("encrypted");
    let clear = dir.write("clear.webm", CodecId::Vp8, None);
    let encrypt = |name: &str, id: &[u8]| {
        remux_file_changed(
            dir.0.join("clear.webm"),
            dir.0.join(name),
            RemuxOptions::default(),
            |recording| {
                recording.encrypt(Encryption::new(id), TestCipher, 0);
                Ok(())
            },
        )
        .unwrap();
        dir.path(name)
    };
    let first = encrypt("first.webm", b"first");
    let second = encrypt("second.webm", b"second");
    let output = dir.path("output.webm");

    let path = output.as_ptr();
    let cut = unsafe { XmfWebM_CutFile(first.as_ptr(), path, SECOND, 3 * SECOND, ptr::null_mut()) };
    assert_eq!(cut, 0);
    let copy = fs::read(dir.0.join("output.webm")).unwrap();
    assert!(!copy.windows(9).any(|data| data == [7; 9]));
    let reader = Reader::new(File::open(dir.0.join("output.webm")).unwrap()).unwrap();
    assert_eq!(reader.header().tracks[0].encryption, Some(Encryption::new(b"first")));
    assert_eq!(unsafe { XmfWebM_SplitFile(first.as_ptr(), path, 4 * SECOND, 0) }, 3);
    assert_eq!(unsafe { XmfWebM_CheckFile(first.as_ptr(), 1, ptr::null_mut(), 0) }, 0);
    let repair = unsafe { XmfWebM_RepairFile(first.as_ptr(), path, ptr::null(), 1, ptr::null_mut(), 0) };
    assert_eq!(repair, 0);

    let join = |inputs: [&CString; 2]| {
        let inputs = inputs.map(|input| input.as_ptr());
        let mut failed = u32::MAX;
        let result = unsafe { XmfWebM_JoinFiles(inputs.as_ptr(), 2, path, ptr::null_mut(), &mut failed) };
        (result, failed)
    };
    assert_eq!(join([&first, &first]), (0, u32::MAX));
    for inputs in [[&first, &second], [&first, &clear], [&clear, &first]] {
        assert_eq!(join(inputs), (ERROR_DIFFERENT_KEY, 1));
    }
    let header =
        |header: &CString| unsafe { XmfWebM_RepairFile(first.as_ptr(), path, header.as_ptr(), 0, ptr::null_mut(), 0) };
    assert_eq!(
        (header(&first), header(&second), header(&clear)),
        (0, ERROR_DIFFERENT_KEY, ERROR_DIFFERENT_KEY)
    );
}

#[test]
fn matroska_files_become_webm() {
    let directory = TempDir::new("convert");
    let other = CodecId::Other(b"V_MPEG4/ISO/AVC".to_vec());
    let h264 = directory.write("h264.mkv", other, Some(b"vorbis"));
    let vp8 = directory.write("vp8.mkv", CodecId::Vp8, Some(b"vorbis"));
    let output = directory.path("copy.webm");
    let convert = |input: *const c_char, container, flags| {
        let mut left_out = 100;
        let result = unsafe { XmfWebM_ConvertContainer(input, output.as_ptr(), container, flags, &mut left_out) };
        (result, left_out)
    };

    assert_eq!(convert(h264.as_ptr(), 1, 0), (ERROR_TRACK, 1));
    assert!(!directory.0.join("copy.webm").exists());
    assert_eq!(convert(h264.as_ptr(), 1, 1), (0, 1));
    let copy = Reader::new(File::open(directory.0.join("copy.webm")).unwrap()).unwrap();
    assert_eq!(copy.header().tracks.len(), 1);
    drop(copy);
    assert_eq!(convert(vp8.as_ptr(), 1, 0), (0, 0));

    assert_eq!(convert(directory.path("missing.mkv").as_ptr(), 1, 0), (ERROR_OPEN, 0));
    assert_eq!(convert(output.as_ptr(), 1, 0), (ERROR_OPEN, 0));
    for (input, container, flags) in [
        (ptr::null(), 1, 0),
        (vp8.as_ptr(), 0, 0),
        (vp8.as_ptr(), 2, 0),
        (vp8.as_ptr(), 1, 2),
    ] {
        assert_eq!(convert(input, container, flags), (ERROR_ARGUMENT, 0));
    }
    let result = unsafe { XmfWebM_ConvertContainer(vp8.as_ptr(), output.as_ptr(), 1, 0, ptr::null_mut()) };
    assert_eq!(result, 0);
}
