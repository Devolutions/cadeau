//! Checks and repairs damaged recordings as C code does.

#![allow(unused_crate_dependencies)]
#![allow(clippy::unwrap_used)]
#![allow(clippy::cast_possible_truncation)]
#![allow(clippy::multiple_unsafe_ops_per_block)]
#![allow(clippy::undocumented_unsafe_blocks)] // The pointers all come from live variables of the same test.

use core::ptr;
use std::ffi::{CStr, CString};
use std::fs::{self, File};
use std::path::PathBuf;
use std::{env, process};

use xmf_ffi::*;
use xmf_webm::Reader;

const ERROR_OPEN: i32 = -1001;
const ERROR_INVALID_FILE: i32 = -1002;
const ERROR_ARGUMENT: i32 = -1006;
const ERROR_NOTHING: i32 = -1012;
const ERROR_DIFFERENT_VIDEO: i32 = -1013;

const DAMAGED_HEADER: u32 = 5;
const DAMAGED_DATA: u32 = 6;
const INVALID_PICTURE: u32 = 11;

const CHECK_PICTURES: u32 = 1;
const LEAVE_OUT_DAMAGED_PICTURES: u32 = 2;

const EMPTY: XmfWebMProblem = XmfWebMProblem {
    kind: 0,
    reserved: 0,
    offset: 0,
    size: 0,
    time: 0,
    duration: 0,
};

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let path = env::temp_dir().join(format!("xmf-ffi-repair-{name}-{}", process::id()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self, name: &str) -> CString {
        CString::new(self.0.join(name).to_str().unwrap()).unwrap()
    }

    fn write(&self, name: &str, data: &[u8]) -> CString {
        fs::write(self.0.join(name), data).unwrap();
        self.path(name)
    }

    /// Records 6 seconds with a key frame each second, and returns the file.
    fn record(&self, name: &str, codec: u32, width: u32) -> Vec<u8> {
        let path = self.path(name);
        unsafe {
            let recorder = XmfRecorder_New();
            XmfRecorder_SetFrameSize(recorder, width, 48);
            XmfRecorder_SetFrameRate(recorder, 10);
            assert!(XmfRecorder_SetCodec(recorder, codec));
            XmfRecorder_SetCurrentTime(recorder, 0);
            XmfRecorder_SetKeyFrameInterval(recorder, 1000);
            XmfRecorder_SetFileName(recorder, path.as_ptr());
            assert!(XmfRecorder_Init(recorder));
            for index in 0..60u32 {
                XmfRecorder_SetCurrentTime(recorder, u64::from(index) * 100);
                let pixels: Vec<u8> = (0..width * 48 * 4)
                    .map(|position| (position.wrapping_mul(index + 7) >> 3) as u8)
                    .collect();
                XmfRecorder_UpdateFrame(recorder, pixels.as_ptr(), 0, 0, width, 48, width * 4);
            }
            XmfRecorder_Uninit(recorder);
            XmfRecorder_Free(recorder);
        }
        fs::read(self.0.join(name)).unwrap()
    }

    fn count_frames(&self, name: &str) -> usize {
        let mut reader = Reader::new(File::open(self.0.join(name)).unwrap()).unwrap();
        let mut count = 0;
        while reader.next_frame().unwrap().is_some() {
            count += 1;
        }
        count
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn check(path: &CStr, flags: u32) -> (i32, Vec<XmfWebMProblem>) {
    let mut problems = [EMPTY; 20];
    let result = unsafe { XmfWebM_CheckFile(path.as_ptr(), flags, problems.as_mut_ptr(), 20) };
    let count = usize::try_from(result).unwrap_or(0).min(20);
    assert!(problems[count..].iter().all(|problem| *problem == EMPTY));
    (result, problems[..count].to_vec())
}

fn repair(input: &CStr, output: &CStr, header: Option<&CStr>, flags: u32) -> (i32, Vec<XmfWebMProblem>) {
    let mut problems = [EMPTY; 20];
    let header = header.map_or(ptr::null(), CStr::as_ptr);
    let result = unsafe {
        XmfWebM_RepairFile(
            input.as_ptr(),
            output.as_ptr(),
            header,
            flags,
            problems.as_mut_ptr(),
            20,
        )
    };
    let count = usize::try_from(result).unwrap_or(0).min(20);
    (result, problems[..count].to_vec())
}

/// Position and size of the frame at `index`.
fn frame_place(file: &[u8], index: usize) -> (usize, usize) {
    let mut reader = Reader::new(std::io::Cursor::new(file)).unwrap();
    for _ in 0..index {
        reader.next_frame().unwrap().unwrap();
    }
    let data = reader.next_frame().unwrap().unwrap().frame.data;
    let position = file.windows(data.len()).position(|window| window == data).unwrap();
    (position, data.len())
}

#[test]
#[cfg_attr(not(feature = "av1"), ignore = "needs AV1")]
fn damaged_recordings_are_repaired() {
    let dir = TempDir::new("damaged");
    for codec in 0..3 {
        let mut file = dir.record("good.webm", codec, 64);
        assert_eq!(
            check(&dir.path("good.webm"), CHECK_PICTURES),
            (0, Vec::new()),
            "codec {codec}"
        );

        let (start, _) = frame_place(&file, 25);
        file[start - 6..start + 10].fill(0xFF);
        let input = dir.write("é.webm", &file);
        let output = dir.path("output.webm");
        let (count, found) = check(&input, 0);
        assert!(count > 0, "codec {codec}");
        assert!(found.iter().any(|problem| problem.kind == DAMAGED_DATA), "{found:?}");
        assert_eq!(repair(&input, &output, None, 0), (count, found));

        let saved = dir.count_frames("output.webm");
        assert!((45..60).contains(&saved), "codec {codec}: {saved}");
        assert_eq!(check(&output, CHECK_PICTURES), (0, Vec::new()), "codec {codec}");
        assert_eq!(
            fs::read(dir.0.join("é.webm")).unwrap(),
            file,
            "the input must not change"
        );
    }
}

#[test]
#[cfg_attr(not(feature = "av1"), ignore = "needs AV1")]
fn pictures_are_checked() {
    let dir = TempDir::new("pictures");
    for codec in [1, 2] {
        let mut file = dir.record("good.webm", codec, 64);
        let (start, size) = frame_place(&file, 20);
        for byte in &mut file[start + size / 2..start + size] {
            *byte ^= 0x5A;
        }
        let input = dir.write("input.webm", &file);
        assert_eq!(check(&input, 0).0, 0, "codec {codec}");
        let (count, found) = check(&input, CHECK_PICTURES);
        assert_eq!((count, found[0].kind), (1, INVALID_PICTURE), "codec {codec}: {found:?}");
        let end = found[0].offset + found[0].size;
        let start = u64::try_from(start).unwrap();
        assert!((found[0].offset..end).contains(&start), "codec {codec}: {found:?}");
        assert!(start - found[0].offset < 20, "codec {codec}: {found:?}");

        let output = dir.path("output.webm");
        assert_eq!(repair(&input, &output, None, CHECK_PICTURES), (count, found.clone()));
        assert_eq!(dir.count_frames("output.webm"), 60);

        let mut reader = Reader::new(std::io::Cursor::new(&file)).unwrap();
        let mut frames = Vec::new();
        while let Some(packet) = reader.next_frame().unwrap() {
            frames.push((packet.frame.timestamp_ns, packet.frame.is_keyframe));
        }
        let next = (21..60).find(|index| frames[*index].1).unwrap();
        assert!((22..=30).contains(&next));
        let (count, left_out) = repair(&input, &output, None, CHECK_PICTURES | LEAVE_OUT_DAMAGED_PICTURES);
        assert_eq!((count, left_out[0].kind), (1, INVALID_PICTURE), "codec {codec}");
        assert_eq!((left_out[0].offset, left_out[0].time), (found[0].offset, found[0].time));
        assert_eq!(
            left_out[0].duration,
            frames[next].0 - frames[20].0,
            "codec {codec}: {left_out:?}"
        );
        assert_eq!(dir.count_frames("output.webm"), 60 - (next - 20), "codec {codec}");
        assert_eq!(check(&output, CHECK_PICTURES), (0, Vec::new()), "codec {codec}");
        assert_eq!(
            check(&input, CHECK_PICTURES | LEAVE_OUT_DAMAGED_PICTURES).0,
            ERROR_ARGUMENT
        );
        assert_eq!(
            repair(&input, &output, None, LEAVE_OUT_DAMAGED_PICTURES).0,
            ERROR_ARGUMENT
        );
    }
}

#[test]
fn header_comes_from_another_recording() {
    let dir = TempDir::new("header");
    let mut file = dir.record("good.webm", 0, 64);
    dir.record("other.webm", 0, 64);
    dir.record("wide.webm", 0, 96);
    dir.record("vp9.webm", 1, 64);
    let first_frame = frame_place(&file, 0).0;
    let mut ids = file[..first_frame].windows(4);
    let cluster = ids.rposition(|id| id == [0x1F, 0x43, 0xB6, 0x75]).unwrap();
    file[..cluster].fill(0);
    let input = dir.write("input.webm", &file);
    let output = dir.path("output.webm");

    let (count, found) = check(&input, 0);
    assert!(count > 0 && found[0].kind == DAMAGED_HEADER, "{found:?}");
    assert_eq!(repair(&input, &output, None, 0).0, ERROR_INVALID_FILE);
    for name in ["wide.webm", "vp9.webm"] {
        assert_eq!(
            repair(&input, &output, Some(&dir.path(name)), 0).0,
            ERROR_DIFFERENT_VIDEO,
            "{name}"
        );
    }
    assert!(repair(&input, &output, Some(&dir.path("other.webm")), 0).0 > 0);
    assert_eq!(dir.count_frames("output.webm"), 60);
    assert_eq!(check(&output, CHECK_PICTURES).0, 0);
}

#[test]
fn problems_can_be_only_counted() {
    let dir = TempDir::new("count");
    let mut file = dir.record("good.webm", 0, 64);
    for (start, _) in [15, 35].map(|index| frame_place(&file, index)) {
        file[start - 6..start + 10].fill(0xFF);
    }
    let input = dir.write("input.webm", &file);
    let (count, found) = check(&input, 0);
    assert!(count >= 2, "{found:?}");
    unsafe {
        assert_eq!(XmfWebM_CheckFile(input.as_ptr(), 0, ptr::null_mut(), 0), count);
        let mut problems = [EMPTY; 2];
        assert_eq!(XmfWebM_CheckFile(input.as_ptr(), 0, problems.as_mut_ptr(), 1), count);
        assert_eq!(problems, [found[0], EMPTY]);
    }
}

#[test]
fn errors_are_negative() {
    let dir = TempDir::new("errors");
    let mut file = dir.record("good.webm", 0, 64);
    file.truncate(frame_place(&file, 0).0);
    let empty = dir.write("empty.webm", &file);
    let good = dir.path("good.webm");
    let output = dir.path("output.webm");
    let missing = dir.path("missing.webm");
    let noise = dir.write("noise.webm", &[7; 5000]);
    assert_eq!(check(&missing, 0).0, ERROR_OPEN);
    assert_eq!(check(&noise, 0).0, ERROR_INVALID_FILE);
    assert_eq!(check(&good, 2).0, ERROR_ARGUMENT);
    assert_eq!(repair(&missing, &output, None, 0).0, ERROR_OPEN);
    assert_eq!(repair(&good, &output, Some(&missing), 0).0, ERROR_OPEN);
    assert_eq!(repair(&noise, &output, None, 0).0, ERROR_INVALID_FILE);
    assert_eq!(repair(&noise, &output, Some(&good), 0).0, ERROR_INVALID_FILE);
    assert_eq!(repair(&empty, &output, None, 0).0, ERROR_NOTHING);
    unsafe {
        let null = ptr::null_mut();
        assert_eq!(XmfWebM_CheckFile(ptr::null(), 0, null, 0), ERROR_ARGUMENT);
        assert_eq!(XmfWebM_CheckFile(good.as_ptr(), 0, null, 1), ERROR_ARGUMENT);
        let call = |input, output| XmfWebM_RepairFile(input, output, ptr::null(), 0, null, 0);
        assert_eq!(call(ptr::null(), output.as_ptr()), ERROR_ARGUMENT);
        assert_eq!(call(good.as_ptr(), ptr::null()), ERROR_ARGUMENT);
    }
}
