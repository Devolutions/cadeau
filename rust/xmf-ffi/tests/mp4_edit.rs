//! Copies, cuts, joins and splits MP4 files as C code does.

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
use xmf_mp4::file::Reader;
use xmf_mp4::{AudioTrack, Codec, Frame, MovieHeader, Muxer, VideoTrack};

const SECOND: u64 = 1_000_000_000;

const ERROR_OPEN: i32 = -1001;
const ERROR_INVALID_FILE: i32 = -1002;
const ERROR_ARGUMENT: i32 = -1006;
const ERROR_NOTHING: i32 = -1012;
const ERROR_DIFFERENT_VIDEO: i32 = -1013;
const ERROR_DIFFERENT_AUDIO: i32 = -1014;
const ERROR_TRACK: i32 = -1019;

const OPUS: [u8; 19] = *b"OpusHead\x01\x02\x38\x01\x80\xbb\0\0\0\0\0";
const OTHER_OPUS: [u8; 19] = *b"OpusHead\x01\x01\x38\x01\x80\xbb\0\0\0\0\0";
/// Key frame of 16x16.
const VP8: [u8; 10] = [0x10, 0, 0, 0x9D, 0x01, 0x2A, 16, 0, 16, 0];
/// Key frame of 16x16 in H.264.
const H264: &[u8] = b"\0\0\0\x01\x67\x42\0\x0A\xDD\xE4\0\0\0\x01\x68\xCE\x38\x80\0\0\0\x01\x65\x88\x84\x21\x80";

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let path = env::temp_dir().join(format!("xmf-ffi-mp4-edit-{name}-{}", process::id()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self, name: &str) -> CString {
        CString::new(self.0.join(name).to_str().unwrap()).unwrap()
    }

    /// Writes 10 seconds, with a key frame each second.
    fn write(&self, name: &str, audio: Option<[u8; 19]>) -> CString {
        let mut header = MovieHeader::new(VideoTrack::new(Codec::Vp8));
        header.audio = audio.map(AudioTrack::opus);
        let has_audio = header.audio.is_some();
        let file = File::create(self.0.join(name)).unwrap();
        let mut muxer = Muxer::new_seekable(file, header).unwrap();
        for index in 0..100 {
            let time = index * SECOND / 10;
            let is_keyframe = index % 10 == 0;
            let mut data = VP8;
            data[0] |= u8::from(!is_keyframe);
            muxer.write_frame(Frame::video(time, is_keyframe, &data)).unwrap();
            if has_audio {
                muxer.write_frame(Frame::audio(time, &[0xFC, 1, 2])).unwrap();
            }
        }
        muxer.finalize_at(10 * SECOND).unwrap();
        self.path(name)
    }

    /// Duration in milliseconds, and number of packets of each track, without those that are not played.
    fn read(&self, name: &str) -> (u64, Vec<usize>) {
        let mut reader = Reader::new(File::open(self.0.join(name)).unwrap()).unwrap();
        let mut counts = vec![0; reader.tracks().len()];
        while let Some(packet) = reader.next_packet().unwrap() {
            counts[packet.track] += usize::from(!packet.is_hidden);
        }
        (reader.duration_ns() / 1_000_000, counts)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn files_and_tracks_are_copied() {
    let dir = TempDir::new("copy");
    let input = dir.write("é.mp4", Some(OPUS));
    let output = dir.path("output.mp4");
    let copy = |layout, tracks: &[u32]| {
        let count = u32::try_from(tracks.len()).unwrap();
        unsafe { XmfMp4_CopyFile(input.as_ptr(), output.as_ptr(), layout, SECOND, tracks.as_ptr(), count) }
    };
    let has = |id: &[u8]| {
        let data = fs::read(dir.0.join("output.mp4")).unwrap();
        data.windows(4).position(|bytes| bytes == id)
    };
    assert_eq!(copy(1, &[]), 0);
    assert_eq!(dir.read("output.mp4"), (10_000, vec![100, 100]));
    assert!(has(b"moov") < has(b"mdat"));
    assert_eq!(copy(2, &[]), 0);
    assert_eq!(dir.read("output.mp4"), (10_000, vec![100, 100]));
    assert!(has(b"moov") > has(b"mdat"));
    assert_eq!(copy(3, &[2]), 0);
    assert_eq!(dir.read("output.mp4").1, [100]);
    assert!(has(b"moof").is_some());

    assert_eq!(copy(1, &[7]), ERROR_NOTHING);
    assert_eq!(copy(0, &[]), ERROR_ARGUMENT);
    assert_eq!(copy(4, &[]), ERROR_ARGUMENT);
    let copy = |input: *const c_char, output: *const c_char, tracks: *const u32, count| unsafe {
        XmfMp4_CopyFile(input, output, 1, 0, tracks, count)
    };
    assert_eq!(copy(input.as_ptr(), output.as_ptr(), ptr::null(), 0), 0);
    assert_eq!(copy(input.as_ptr(), output.as_ptr(), ptr::null(), 1), ERROR_ARGUMENT);
    assert_eq!(copy(ptr::null(), output.as_ptr(), ptr::null(), 0), ERROR_ARGUMENT);
    assert_eq!(copy(input.as_ptr(), ptr::null(), ptr::null(), 0), ERROR_ARGUMENT);
    assert_eq!(copy(input.as_ptr(), input.as_ptr(), ptr::null(), 0), ERROR_OPEN);
}

#[test]
fn files_are_cut() {
    let dir = TempDir::new("cut");
    let input = dir.write("input.mp4", None);
    let output = dir.path("output.mp4");
    let cut = |start, end, flags| {
        let mut real_start = u64::MAX;
        let result = unsafe { XmfMp4_CutFile(input.as_ptr(), output.as_ptr(), start, end, flags, &mut real_start) };
        (result, real_start)
    };
    assert_eq!(cut(3_500_000_000, 5 * SECOND, 0), (0, 3 * SECOND));
    assert_eq!(dir.read("output.mp4"), (2_000, vec![20]));
    assert_eq!(cut(3_500_000_000, 5 * SECOND, 1), (0, 3_500_000_000));
    assert_eq!(dir.read("output.mp4"), (1_500, vec![15]));
    assert_eq!(cut(8 * SECOND, 0, 0), (0, 8 * SECOND));
    assert_eq!(dir.read("output.mp4"), (2_000, vec![20]));
    assert_eq!(cut(3 * SECOND, 2 * SECOND, 0), (ERROR_NOTHING, u64::MAX));
    assert_eq!(cut(0, 0, 2), (ERROR_ARGUMENT, u64::MAX));

    let cut = |input: *const c_char, output: *const c_char| unsafe {
        XmfMp4_CutFile(input, output, 0, 0, 0, ptr::null_mut())
    };
    assert_eq!(cut(input.as_ptr(), output.as_ptr()), 0);
    assert_eq!(cut(ptr::null(), output.as_ptr()), ERROR_ARGUMENT);
    assert_eq!(cut(input.as_ptr(), ptr::null()), ERROR_ARGUMENT);
    assert_eq!(cut(input.as_ptr(), input.as_ptr()), ERROR_OPEN);
    assert_eq!(cut(dir.path("missing.mp4").as_ptr(), output.as_ptr()), ERROR_OPEN);
    fs::write(dir.0.join("invalid.mp4"), [0, 0, 0, 2, 1, 1, 1, 1]).unwrap();
    assert_eq!(
        cut(dir.path("invalid.mp4").as_ptr(), output.as_ptr()),
        ERROR_INVALID_FILE
    );
}

#[test]
fn files_are_joined() {
    let dir = TempDir::new("join");
    let first = dir.write("first.mp4", Some(OPUS));
    let audio = dir.write("audio.mp4", Some(OTHER_OPUS));
    let video = dir.path("video.mp4");
    let header = MovieHeader::new(VideoTrack::new(Codec::Vp9));
    let mut muxer = Muxer::new_seekable(File::create(dir.0.join("video.mp4")).unwrap(), header).unwrap();
    // Key frame of 16x16 in 4:2:0.
    let frame = [0x82, 0x49, 0x83, 0x42, 0x00, 0x00, 0xF0, 0x00, 0xF0, 0x00];
    muxer.write_frame(Frame::video(0, true, &frame)).unwrap();
    muxer.finalize_at(SECOND).unwrap();
    let missing = dir.path("missing.mp4");
    let output = dir.path("output.mp4");
    let join = |inputs: &[&CString]| {
        let inputs: Vec<_> = inputs.iter().map(|input| input.as_ptr()).collect();
        let count = u32::try_from(inputs.len()).unwrap();
        let mut starts = vec![u64::MAX; inputs.len()];
        let mut failed = u32::MAX;
        let path = output.as_ptr();
        let result = unsafe { XmfMp4_JoinFiles(inputs.as_ptr(), count, path, starts.as_mut_ptr(), &mut failed) };
        (result, starts, failed)
    };
    assert_eq!(join(&[&first, &first]), (0, vec![0, 10 * SECOND], u32::MAX));
    assert_eq!(dir.read("output.mp4"), (20_000, vec![200, 200]));

    let old = vec![u64::MAX; 2];
    assert_eq!(join(&[&first, &video]), (ERROR_DIFFERENT_VIDEO, old.clone(), 1));
    assert_eq!(join(&[&first, &audio]), (ERROR_DIFFERENT_AUDIO, old.clone(), 1));
    assert_eq!(join(&[&missing, &first]), (ERROR_OPEN, old.clone(), 0));
    assert_eq!(join(&[&first, &output]), (ERROR_OPEN, old, 2));
    assert_eq!(join(&[]), (ERROR_ARGUMENT, vec![], 0));
    let result = unsafe { XmfMp4_JoinFiles(ptr::null(), 1, output.as_ptr(), ptr::null_mut(), ptr::null_mut()) };
    assert_eq!(result, ERROR_ARGUMENT);
}

#[test]
fn files_are_split() {
    let dir = TempDir::new("split");
    let input = dir.write("input.mp4", None);
    let split = |output: &str, max_duration, max_size| unsafe {
        XmfMp4_SplitFile(input.as_ptr(), dir.path(output).as_ptr(), max_duration, max_size)
    };
    assert_eq!(split("a.b.mp4", 4 * SECOND, 0), 3);
    let files = ["a.b-1.mp4", "a.b-2.mp4", "a.b-3.mp4"].map(|name| dir.read(name));
    assert_eq!(files, [(4_000, vec![40]), (4_000, vec![40]), (2_000, vec![20])]);
    assert!(!dir.0.join("a.b-4.mp4").exists());

    let count = split("size", 0, 1_500);
    assert!(count > 1);
    for number in 1..=count {
        assert!(fs::metadata(dir.0.join(format!("size-{number}"))).unwrap().len() <= 1_500);
    }

    assert_eq!(split("c.mp4", 0, 0), ERROR_ARGUMENT);
    let split = |input: *const c_char, output: *const c_char| unsafe { XmfMp4_SplitFile(input, output, 1, 0) };
    assert_eq!(split(ptr::null(), input.as_ptr()), ERROR_ARGUMENT);
    assert_eq!(split(input.as_ptr(), ptr::null()), ERROR_ARGUMENT);
}

#[test]
fn files_change_container() {
    const WEBM: u32 = 1;
    const MATROSKA: u32 = 2;
    const MP4: u32 = 3;
    let dir = TempDir::new("container");
    let input = dir.write("é.mp4", Some(OPUS));
    let convert = |input: &CString, output: &str, container, flags| {
        let mut left_out = u32::MAX;
        let output = dir.path(output);
        let result =
            unsafe { XmfMp4_ConvertContainer(input.as_ptr(), output.as_ptr(), container, flags, &mut left_out) };
        (result, left_out)
    };
    assert_eq!(convert(&input, "a.webm", WEBM, 0), (0, 0));
    assert_eq!(convert(&dir.path("a.webm"), "b.mp4", MP4, 0), (0, 0));
    assert_eq!(dir.read("b.mp4"), (10_000, vec![100, 100]));
    assert_eq!(convert(&input, "c.mkv", MATROSKA, 1), (0, 0));
    assert_eq!(convert(&dir.path("c.mkv"), "b.mp4", MP4, 1), (0, 0));
    assert_eq!(dir.read("b.mp4"), (10_000, vec![100, 100]));

    // H.264 cannot be in a WebM file.
    let mut header = MovieHeader::new(VideoTrack::new(Codec::H264));
    header.audio = Some(AudioTrack::opus(OPUS));
    let mut muxer = Muxer::new_seekable(File::create(dir.0.join("h264.mp4")).unwrap(), header).unwrap();
    muxer.write_frame(Frame::video(0, true, H264)).unwrap();
    muxer.write_frame(Frame::audio(0, &[0xFC, 1, 2])).unwrap();
    muxer.finalize_at(SECOND).unwrap();
    let h264 = dir.path("h264.mp4");
    assert_eq!(convert(&h264, "d.webm", WEBM, 0), (ERROR_TRACK, 1));
    assert!(!dir.0.join("d.webm").exists());
    assert_eq!(convert(&h264, "d.webm", WEBM, 1), (0, 1));
    assert_eq!(convert(&h264, "d.mkv", MATROSKA, 0), (0, 0));

    assert_eq!(convert(&input, "a.mp4", MP4, 0), (ERROR_ARGUMENT, 0));
    assert_eq!(convert(&input, "a.webm", 0, 0), (ERROR_ARGUMENT, 0));
    assert_eq!(convert(&input, "a.webm", 4, 0), (ERROR_ARGUMENT, 0));
    assert_eq!(convert(&input, "a.webm", WEBM, 2), (ERROR_ARGUMENT, 0));
    assert_eq!(convert(&dir.path("missing.mp4"), "a.webm", WEBM, 0), (ERROR_OPEN, 0));
    assert_eq!(convert(&input, "é.mp4", WEBM, 0), (ERROR_OPEN, 0));
    let convert = |input: *const c_char, output: *const c_char| unsafe {
        XmfMp4_ConvertContainer(input, output, WEBM, 0, ptr::null_mut())
    };
    assert_eq!(convert(input.as_ptr(), dir.path("a.webm").as_ptr()), 0);
    assert_eq!(convert(ptr::null(), input.as_ptr()), ERROR_ARGUMENT);
    assert_eq!(convert(input.as_ptr(), ptr::null()), ERROR_ARGUMENT);
}
