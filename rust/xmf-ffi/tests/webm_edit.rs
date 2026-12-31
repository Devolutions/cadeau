//! Cuts, joins and splits WebM files as C code does.

#![allow(unused_crate_dependencies)]
#![allow(clippy::unwrap_used)]
#![allow(clippy::undocumented_unsafe_blocks)] // The pointers all come from live variables of the same test.

use core::ffi::c_char;
use core::ptr;
use std::ffi::CString;
use std::fs::{self, File};
use std::path::PathBuf;
use std::{env, process};

use xmf_ffi::*;
use xmf_webm::{CodecId, Dimensions, Frame, Muxer, Reader, SegmentHeader, Track};

const SECOND: u64 = 1_000_000_000;

const ERROR_OPEN: i32 = -1001;
const ERROR_INVALID_FILE: i32 = -1002;
const ERROR_ARGUMENT: i32 = -1006;
const ERROR_NOTHING: i32 = -1012;
const ERROR_DIFFERENT_VIDEO: i32 = -1013;
const ERROR_DIFFERENT_AUDIO: i32 = -1014;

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
