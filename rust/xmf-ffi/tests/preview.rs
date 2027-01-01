//! Makes pictures of recordings through the C interface, as applications do.

#![allow(unused_crate_dependencies)]
#![allow(clippy::unwrap_used)]
#![allow(clippy::undocumented_unsafe_blocks)] // The pointers all come from live variables of the same test.
#![allow(clippy::multiple_unsafe_ops_per_block)]

use core::ffi::c_int;
use core::mem::{self, size_of_val};
use core::{ptr, slice};
use std::ffi::CString;
use std::path::PathBuf;
use std::{env, fs, process};

use xmf_ffi::*;

const MS: u64 = 1_000_000;

const VP8: u32 = 0;
const VP9: u32 = 1;
const AV1: u32 = 2;
const H264: u32 = 3;

const KEY_FRAME: u32 = 0;
const EXACT: u32 = 1;

const ERROR_OPEN: c_int = -1001;
const ERROR_INVALID_FILE: c_int = -1002;
const ERROR_INCOMPLETE_FILE: c_int = -1004;
const ERROR_WRITE: c_int = -1003;
const ERROR_ARGUMENT: c_int = -1006;
const ERROR_INTERNAL: c_int = -1007;
const ERROR_NO_VIDEO: c_int = -1015;
const ERROR_DECODE_INTERNAL: c_int = -1107;

struct TempFile(PathBuf);

impl TempFile {
    fn new(name: &str) -> Self {
        Self(env::temp_dir().join(format!("xmf-ffi-preview-{}-{name}", process::id())))
    }

    fn for_codec(name: &str, codec: u32) -> Self {
        // The name does not tell the format.
        Self::new(&format!("{name}-{codec}.video"))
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

#[derive(Debug, Clone, PartialEq)]
struct Picture {
    time: u64,
    width: u32,
    height: u32,
    pixels: Vec<u8>,
}

impl Picture {
    fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let at = ((y * self.width + x) * 4) as usize;
        self.pixels[at..at + 4].try_into().unwrap()
    }
}

struct Preview(*mut XmfPreview);

impl Preview {
    fn open(path: &TempFile) -> Result<Self, c_int> {
        let mut error = 1;
        let preview = unsafe { XmfPreview_Open(path.text().as_ptr(), &mut error) };
        assert_eq!(preview.is_null(), error != 0);
        if preview.is_null() {
            Err(error)
        } else {
            Ok(Self(preview))
        }
    }

    fn call(run: impl FnOnce(*mut XmfPreviewPicture) -> c_int) -> Result<Picture, c_int> {
        let mut picture: XmfPreviewPicture = unsafe { mem::zeroed() };
        picture.struct_size = u32::try_from(size_of_val(&picture)).unwrap();
        match run(&mut picture) {
            0 => {
                assert_eq!(picture.step, picture.width * 4);
                assert!(picture.width > 0 && picture.height > 0);
                let len = (picture.height * picture.step) as usize;
                Ok(Picture {
                    time: picture.time,
                    width: picture.width,
                    height: picture.height,
                    pixels: unsafe { slice::from_raw_parts(picture.data, len) }.to_vec(),
                })
            }
            error => {
                assert!(error < 0 && picture.data.is_null());
                Err(error)
            }
        }
    }

    fn get(&self, time: u64, mode: u32, max: (u32, u32)) -> Result<Picture, c_int> {
        Self::call(|picture| unsafe { XmfPreview_GetPicture(self.0, time, mode, max.0, max.1, picture) })
    }

    fn first(&self, max: (u32, u32)) -> Result<Picture, c_int> {
        Self::call(|picture| unsafe { XmfPreview_GetFirstPicture(self.0, max.0, max.1, picture) })
    }
}

impl Drop for Preview {
    fn drop(&mut self) {
        unsafe { XmfPreview_Close(self.0) };
    }
}

/// Screen to record: grey on the left, another grey on the right.
fn halves(width: u32, height: u32, left: u8, right: u8) -> Vec<u8> {
    let row = (0..width).flat_map(|x| [if x < width / 2 { left } else { right }; 4]);
    row.collect::<Vec<_>>().repeat(height as usize)
}

/// Records pictures of any size, every `step` milliseconds, with a key frame at most every `key_interval` seconds.
fn record(path: &TempFile, codec: u32, step: u64, key_interval: u32, pictures: &[(u32, u32, Vec<u8>)]) {
    unsafe {
        let recorder = XmfRecorder_New();
        assert!(XmfRecorder_SetCodec(recorder, codec));
        XmfRecorder_SetKeyFrameInterval(recorder, key_interval * 1000);
        assert!(XmfRecorder_SetResizeMode(recorder, 1)); // Each picture keeps its size.
        XmfRecorder_SetFrameSize(recorder, pictures[0].0, pictures[0].1);
        XmfRecorder_SetFileName(recorder, path.text().as_ptr());
        XmfRecorder_SetCurrentTime(recorder, 1000);
        assert!(XmfRecorder_Init(recorder));
        let mut time = 1000;
        for (width, height, pixels) in pictures {
            XmfRecorder_SetFrameSize(recorder, *width, *height);
            XmfRecorder_SetCurrentTime(recorder, time);
            XmfRecorder_UpdateFrame(recorder, pixels.as_ptr(), 0, 0, *width, *height, width * 4);
            time += step;
        }
        XmfRecorder_SetCurrentTime(recorder, time);
        XmfRecorder_Uninit(recorder);
        XmfRecorder_Free(recorder);
    }
}

fn changing(count: u8) -> Vec<(u32, u32, Vec<u8>)> {
    let picture = |index: u8| (64, 48, halves(64, 48, 20 + index % 16 * 12, 230 - index % 7 * 20));
    (0..count).map(picture).collect()
}

/// Decodes a whole file with the readers and the decoder. Tells which pictures are key frames.
fn decode(path: &TempFile, codec: u32) -> Vec<(bool, Picture)> {
    let mut pictures = Vec::new();
    unsafe {
        let (text, error) = (path.text(), ptr::null_mut());
        let mp4 = if codec == H264 {
            XmfMp4Reader_Open(text.as_ptr(), error)
        } else {
            ptr::null_mut()
        };
        let webm = if codec == H264 {
            ptr::null_mut()
        } else {
            XmfWebMReader_Open(text.as_ptr(), error)
        };
        let decoder = XmfVideoDecoder_New([1, 2, 3, 10][codec as usize], 1);
        if codec == VP8 {
            // Only the file has its colors.
            assert_eq!(XmfVideoDecoder_SetColors(decoder, 1, 2), 0);
        }
        loop {
            let mut packet: XmfWebMFrame = mem::zeroed();
            packet.struct_size = u32::try_from(size_of_val(&packet)).unwrap();
            let result = if codec == H264 {
                XmfMp4Reader_NextFrame(mp4, &mut packet)
            } else {
                XmfWebMReader_NextFrame(webm, &mut packet)
            };
            if result != 1 {
                assert_eq!(result, 0);
                break;
            }
            assert_eq!(
                XmfVideoDecoder_Decode(decoder, packet.data, packet.size, packet.time),
                0
            );
            let mut frame: XmfVideoFrame = mem::zeroed();
            frame.struct_size = u32::try_from(size_of_val(&frame)).unwrap();
            assert_eq!(XmfVideoDecoder_NextFrame(decoder, &mut frame), 1);
            let (width, height) = (frame.width, frame.height);
            let mut pixels = vec![0; (width * height * 4) as usize];
            let result = XmfVideoDecoder_ToBgra(decoder, pixels.as_mut_ptr(), width, height, width * 4);
            assert_eq!(result, 0);
            let picture = Picture {
                time: packet.time,
                width,
                height,
                pixels,
            };
            pictures.push((packet.flags == 1, picture));
        }
        XmfVideoDecoder_Free(decoder);
        XmfMp4Reader_Close(mp4);
        XmfWebMReader_Close(webm);
    }
    pictures
}

/// Numbers that look random, but are always the same with the same seed.
fn numbers(seed: u64) -> impl FnMut(usize) -> usize {
    let mut state = seed;
    move |end| {
        state = state
            .wrapping_mul(0x5851_F42D_4C95_7F2D)
            .wrapping_add(0x1405_7B7E_F767_814F);
        usize::try_from(state >> 33).unwrap() % end
    }
}

#[test]
#[cfg_attr(not(all(feature = "av1", feature = "h264")), ignore = "needs AV1 and H.264")]
fn pictures_are_those_of_the_recording() {
    for codec in [VP8, VP9, AV1, H264] {
        let path = TempFile::for_codec("é", codec);
        record(&path, codec, 100, 1, &changing(35));
        let all = decode(&path, codec);
        assert!(
            all.len() >= 34 && all.iter().filter(|picture| picture.0).count() >= 3,
            "{codec}"
        );
        let expected = |time: u64, mode: u32| {
            let mut found = all.iter().rev().filter(|(is_key, _)| mode == EXACT || *is_key);
            &found.find(|(_, picture)| picture.time <= time).unwrap_or(&all[0]).1
        };

        // In any order, the pictures do not depend on the previous calls.
        let preview = Preview::open(&path).unwrap();
        let end = unsafe { XmfPreview_GetDuration(preview.0) };
        assert!((3400 * MS..=3600 * MS).contains(&end), "{end}");
        let mut random = numbers(5);
        let mixed = (0..120).map(|_| (random(3700) as u64 * MS, u32::from(random(3) > 0)));
        let forward = (0..70).map(|index| (index * 50 * MS, EXACT));
        let same = [
            (700 * MS, EXACT),
            (700 * MS, EXACT),
            (0, KEY_FRAME),
            (u64::MAX, EXACT),
            (u64::MAX, KEY_FRAME),
        ];
        for (time, mode) in mixed.chain(forward).chain(same) {
            let picture = preview.get(time, mode, (0, 0)).unwrap();
            assert!(
                &picture == expected(time, mode),
                "{codec} {time} {mode}: {}",
                picture.time
            );
        }
    }
}

#[test]
fn pictures_fit_in_the_limits() {
    let path = TempFile::new("limits.webm");
    record(&path, VP8, 100, 1, &[(160, 100, halves(160, 100, 40, 200))]);
    let preview = Preview::open(&path).unwrap();
    for (max, expected) in [
        ((0, 0), (160, 100)),
        ((1000, 1000), (160, 100)),
        ((80, 0), (80, 50)),
        ((0, 10), (16, 10)),
        ((40, 40), (40, 25)),
        ((60, 20), (32, 20)),
        ((1, 1), (1, 1)),
    ] {
        let picture = preview.get(0, KEY_FRAME, max).unwrap();
        assert_eq!((picture.width, picture.height), expected, "{max:?}");
        assert_eq!(picture, preview.first(max).unwrap());
        if picture.width > 1 {
            let (left, right) = (
                picture.pixel(0, 0),
                picture.pixel(picture.width - 1, picture.height - 1),
            );
            assert!(
                left[0].abs_diff(40) <= 6 && right[2].abs_diff(200) <= 6,
                "{left:?} {right:?}"
            );
        } else {
            assert!(picture.pixel(0, 0)[1].abs_diff(120) <= 6);
        }
        assert!(picture.pixels.chunks_exact(4).all(|pixel| pixel[3] == 255));
    }
}

#[test]
#[cfg_attr(not(feature = "webp"), ignore = "needs WebP")]
fn pictures_can_be_saved() {
    let path = TempFile::new("saved.webm");
    record(&path, VP8, 100, 1, &changing(3));
    let picture = Preview::open(&path).unwrap().get(0, KEY_FRAME, (32, 32)).unwrap();
    for extension in ["png", "webp", "bmp"] {
        let file = TempFile::new(&format!("saved.{extension}"));
        let (mut data, mut width, mut height, mut step) = (ptr::null_mut(), 0, 0, 0);
        unsafe {
            let (w, h) = (picture.width, picture.height);
            assert!(XmfImage_SaveFile(
                file.text().as_ptr(),
                picture.pixels.as_ptr(),
                w,
                h,
                w * 4
            ));
            assert!(XmfImage_LoadFile(
                file.text().as_ptr(),
                &mut data,
                &mut width,
                &mut height,
                &mut step
            ));
            assert_eq!((width, height), (w, h), "{extension}");
            let loaded = slice::from_raw_parts(data, (height * step) as usize);
            assert!(loaded == picture.pixels, "{extension}");
            XmfImage_FreeData(data);
        }
    }
}

#[test]
#[cfg_attr(not(all(feature = "av1", feature = "h264")), ignore = "needs AV1 and H.264")]
fn sizes_can_change() {
    for codec in [VP8, VP9, AV1, H264] {
        let path = TempFile::for_codec("sizes", codec);
        let sizes = [(64, 48), (96, 32), (32, 80)];
        let pictures: Vec<_> = (0..12u8)
            .map(|index| {
                let (width, height) = sizes[usize::from(index / 4)];
                (width, height, halves(width, height, 20 + index * 10, 200))
            })
            .collect();
        record(&path, codec, 100, 10, &pictures);
        let preview = Preview::open(&path).unwrap();
        for (time, full, small) in [
            (0, 0, (24, 18)),
            (650, 1, (24, 8)),
            (1100, 2, (10, 24)),
            (50, 0, (24, 18)),
        ] {
            let picture = preview.get(time * MS, EXACT, (0, 0)).unwrap();
            assert_eq!((picture.width, picture.height), sizes[full], "{codec} {time}");
            let picture = preview.get(time * MS, EXACT, (24, 24)).unwrap();
            assert_eq!((picture.width, picture.height), small, "{codec} {time}");
        }
    }
}

#[test]
#[cfg_attr(not(all(feature = "av1", feature = "h264")), ignore = "needs AV1 and H.264")]
fn empty_pictures_are_skipped() {
    let plain = |level: u8| (160, 100, halves(160, 100, level, level));
    let mut with_pointer = plain(90);
    for y in 30..40 {
        for x in 50..60 {
            with_pointer.2[(y * 160 + x) * 4..][..3].fill(255);
        }
    }
    let desktop = (160, 100, halves(160, 100, 60, 180));

    // The key frame every second is found first. With a single one, it is the exact picture.
    let mut pictures = vec![plain(0); 25];
    pictures.extend(vec![with_pointer; 10]);
    let start = pictures.len() as u64;
    pictures.extend(vec![desktop; 90]);
    for (codec, step, key_interval, expected) in [
        (VP8, 1000, 1, None),
        (H264, 1000, 1, None),
        (VP8, 100, 1000, Some(start * 100)),
        (AV1, 100, 1000, Some(start * 100)),
    ] {
        let path = TempFile::for_codec("empty", codec + key_interval * 10);
        record(&path, codec, step, key_interval, &pictures);
        let preview = Preview::open(&path).unwrap();
        for max in [(0, 0), (30, 30), (1, 1)] {
            let picture = preview.first(max).unwrap();
            let time = picture.time / MS;
            if let Some(expected) = expected {
                assert!(time.abs_diff(expected) <= 100, "{codec} {time}");
            } else {
                assert!(
                    (start * step - 100..=start * step + 6100).contains(&time),
                    "{codec} {time}"
                );
            }
            if picture.width > 1 {
                assert!(picture.pixel(0, 0)[0].abs_diff(60) <= 6, "{codec}");
            }
        }
        assert!(preview.get(0, KEY_FRAME, (0, 0)).unwrap().pixel(9, 9)[0] <= 4);
    }

    // Without anything to see, it is the first one.
    for key_interval in [1, 1000] {
        let path = TempFile::new(&format!("black-{key_interval}.webm"));
        record(&path, VP8, 300, key_interval, &vec![plain(0); 20]);
        let preview = Preview::open(&path).unwrap();
        assert_eq!(preview.first((20, 20)), preview.get(0, EXACT, (20, 20)));
    }
}

/// Copies the video of a recording, with other settings of the track.
fn rewrite(from: &TempFile, to: &TempFile, change: impl FnOnce(&mut XmfWebMTrackInfo)) {
    unsafe {
        let reader = XmfWebMReader_Open(from.text().as_ptr(), ptr::null_mut());
        let mut info: XmfWebMTrackInfo = mem::zeroed();
        info.struct_size = u32::try_from(size_of_val(&info)).unwrap();
        assert_eq!(XmfWebMReader_GetTrack(reader, 1, &mut info), 0);
        change(&mut info);
        let writer = XmfWebMWriter_New();
        assert_eq!(XmfWebMWriter_SetFileName(writer, to.text().as_ptr()), 0);
        assert_eq!(XmfWebMWriter_AddTrack(writer, &info), 1);
        let mut frame: XmfWebMFrame = mem::zeroed();
        frame.struct_size = u32::try_from(size_of_val(&frame)).unwrap();
        while XmfWebMReader_NextFrame(reader, &mut frame) == 1 {
            assert_eq!(XmfWebMWriter_WriteFrame(writer, &frame), 0);
        }
        assert_eq!(XmfWebMWriter_Finish(writer), 0);
        XmfWebMWriter_Free(writer);
        XmfWebMReader_Close(reader);
    }
}

#[test]
fn display_size_gives_the_shape() {
    let (path, copy) = (TempFile::new("shape.webm"), TempFile::new("shape-copy.webm"));
    record(&path, VP8, 100, 1, &changing(3)); // 64x48
    for (display, max, expected) in [
        ((128, 48), (0, 0), (64, 24)),
        ((32, 48), (0, 0), (32, 48)),
        ((1280, 960), (0, 0), (64, 48)),
        ((160, 90), (32, 32), (32, 18)),
    ] {
        rewrite(&path, &copy, |info| (info.display_width, info.display_height) = display);
        let picture = Preview::open(&copy).unwrap().get(0, KEY_FRAME, max).unwrap();
        assert_eq!((picture.width, picture.height), expected, "{display:?}");
    }
}

#[test]
fn wrong_calls_give_errors() {
    let path = TempFile::new("errors.webm");
    assert_eq!(Preview::open(&path).err(), Some(ERROR_OPEN));
    for (data, expected) in [
        (&b""[..], ERROR_INCOMPLETE_FILE),
        (b"\x1A\x45", ERROR_INCOMPLETE_FILE),
        (b"\x1A\x45\xDF\xA3", ERROR_INCOMPLETE_FILE),
        (b"\0\0\0\x18ftyp", ERROR_INCOMPLETE_FILE),
        (b"This is only text, and nothing else.", ERROR_INVALID_FILE),
    ] {
        fs::write(&path.0, data).unwrap();
        assert_eq!(Preview::open(&path).err(), Some(expected), "{data:?}");
    }

    record(&path, VP8, 100, 1, &changing(3));
    let preview = Preview::open(&path).unwrap();
    assert_eq!(preview.get(0, 2, (0, 0)), Err(ERROR_ARGUMENT));
    let none = ptr::null_mut();
    unsafe {
        let mut error = 0;
        assert!(XmfPreview_Open(ptr::null(), &mut error).is_null());
        assert_eq!(error, ERROR_ARGUMENT);
        assert!(XmfPreview_Open(ptr::null(), ptr::null_mut()).is_null());

        let mut picture: XmfPreviewPicture = mem::zeroed(); // Its size is 0.
        assert_eq!(
            XmfPreview_GetPicture(preview.0, 0, 0, 0, 0, &mut picture),
            ERROR_ARGUMENT
        );
        assert_eq!(
            XmfPreview_GetFirstPicture(preview.0, 0, 0, &mut picture),
            ERROR_ARGUMENT
        );
        assert_eq!(
            XmfPreview_GetPicture(preview.0, 0, 0, 0, 0, ptr::null_mut()),
            ERROR_ARGUMENT
        );
        picture.struct_size = u32::try_from(size_of_val(&picture)).unwrap();
        assert_eq!(XmfPreview_GetPicture(none, 0, 0, 0, 0, &mut picture), ERROR_ARGUMENT);
        assert_eq!(XmfPreview_GetFirstPicture(none, 0, 0, &mut picture), ERROR_ARGUMENT);
        assert_eq!(XmfPreview_GetDuration(none), 0);
        XmfPreview_Close(none);
    }
    assert!(preview.get(0, KEY_FRAME, (0, 0)).is_ok());

    // A file with only text has no video.
    unsafe {
        let writer = XmfWebMWriter_New();
        let mut info: XmfWebMTrackInfo = mem::zeroed();
        info.struct_size = u32::try_from(size_of_val(&info)).unwrap();
        (info.kind, info.codec) = (3, 6);
        assert_eq!(XmfWebMWriter_SetFileName(writer, path.text().as_ptr()), 0);
        assert_eq!(XmfWebMWriter_AddTrack(writer, &info), 1);
        let mut frame: XmfWebMFrame = mem::zeroed();
        frame.struct_size = u32::try_from(size_of_val(&frame)).unwrap();
        (frame.track, frame.flags, frame.duration) = (1, 1, MS);
        (frame.data, frame.size) = (b"\n\ntext".as_ptr(), 6);
        assert_eq!(XmfWebMWriter_WriteFrame(writer, &frame), 0);
        assert_eq!(XmfWebMWriter_Finish(writer), 0);
        XmfWebMWriter_Free(writer);
    }
    assert_eq!(Preview::open(&path).err(), Some(ERROR_NO_VIDEO));
}

#[test]
#[cfg_attr(not(feature = "h264"), ignore = "needs H.264")]
fn recordings_can_be_cut_short() {
    for codec in [VP8, H264] {
        let path = TempFile::for_codec("cut", codec);
        record(&path, codec, 100, 1, &changing(35));
        let all = decode(&path, codec);
        let data = fs::read(&path.0).unwrap();
        let mut seen = 0;
        for tenths in 1..10 {
            fs::write(&path.0, &data[..data.len() * tenths / 10]).unwrap();
            let Ok(preview) = Preview::open(&path) else {
                continue;
            };
            match preview.get(u64::MAX, EXACT, (0, 0)) {
                Ok(last) => {
                    assert!(all.iter().any(|(_, picture)| *picture == last), "{codec} {tenths}");
                    seen += 1;
                }
                Err(error) => assert_eq!(error, ERROR_NO_VIDEO),
            }
        }
        assert!(seen >= 5, "{codec} {seen}");
    }
}

#[test]
fn other_times_work_after_an_error() {
    let path = TempFile::new("after.webm");
    record(&path, VP9, 100, 1, &changing(35));
    let all = decode(&path, VP9);
    let keys: Vec<_> = (0..all.len()).filter(|index| all[*index].0).collect();
    // Makes the packet of the second key frame unusable.
    let mut data = fs::read(&path.0).unwrap();
    let syncs: Vec<_> = data
        .windows(3)
        .enumerate()
        .filter(|(_, bytes)| *bytes == b"\x49\x83\x42")
        .collect();
    let at = syncs[1].0;
    data[at] = 0;
    fs::write(&path.0, &data).unwrap();
    let preview = Preview::open(&path).unwrap();
    let bad = &all[keys[1]].1;
    for _ in 0..2 {
        let error = preview.get(bad.time, KEY_FRAME, (0, 0)).unwrap_err();
        assert!((-1106..=-1101).contains(&error), "{error}");
        assert!(preview.get(bad.time + 200 * MS, EXACT, (0, 0)).is_err());
        assert_eq!(preview.get(0, KEY_FRAME, (0, 0)).as_ref(), Ok(&all[0].1));
        let last = &all.last().unwrap().1;
        assert_eq!(preview.get(last.time, EXACT, (0, 0)).as_ref(), Ok(last));
    }
}

impl Preview {
    fn clip(&self, path: &TempFile, count: u32, duration: u64, max: (u32, u32)) -> c_int {
        unsafe { XmfPreview_SaveClip(self.0, path.text().as_ptr(), count, duration, max.0, max.1) }
    }
}

/// Largest difference of the first pixel on the left, and of the one on the right.
fn difference(a: &Picture, b: &Picture) -> u8 {
    let (x, y) = (a.width - 2, a.height / 2);
    let pairs = [(a.pixel(1, y), b.pixel(1, y)), (a.pixel(x, y), b.pixel(x, y))];
    pairs.iter().map(|(a, b)| a[1].abs_diff(b[1])).max().unwrap()
}

#[test]
#[cfg_attr(not(all(feature = "av1", feature = "h264")), ignore = "needs AV1 and H.264")]
fn clips_have_pictures_of_the_whole_recording() {
    // With one key frame, the pictures are those of the exact times.
    for (codec, key_interval) in [(VP8, 1000), (H264, 1000), (AV1, 1)] {
        let path = TempFile::for_codec("clip", codec);
        record(&path, codec, 100, key_interval, &changing(60));
        let preview = Preview::open(&path).unwrap();
        let clip = TempFile::new(&format!("clip-{codec}.webm"));
        fs::write(&clip.0, vec![1; 1_000_000]).unwrap(); // It is replaced.
        assert_eq!(preview.clip(&clip, 10, 250 * MS, (48, 48)), 0);

        let result = Preview::open(&clip).unwrap();
        let end = unsafe { XmfPreview_GetDuration(result.0) };
        assert_eq!(end, 2500 * MS);
        let mut pictures = decode(&clip, VP9);
        let end = pictures.pop().unwrap().1; // The last one again.
        assert!(end.time == 2500 * MS && difference(&end, &pictures[9].1) <= 8);
        assert_eq!(pictures.len(), 10);
        let (start, end) = (preview.first((0, 0)).unwrap().time, unsafe {
            XmfPreview_GetDuration(preview.0)
        });
        for (index, (_, picture)) in (0..).zip(&pictures) {
            assert_eq!((picture.width, picture.height), (48, 36));
            assert_eq!(picture.time, index * 250 * MS);
            if key_interval == 1000 {
                let time = start + (end - start) * index / 10;
                let expected = preview.get(time, EXACT, (48, 48)).unwrap();
                assert!(difference(picture, &expected) <= 8, "{codec} {index}");
            }
        }
        let first = preview.first((48, 48)).unwrap();
        assert!(difference(&pictures[0].1, &first) <= 8, "{codec}");
        assert!(
            pictures
                .windows(2)
                .filter(|pair| difference(&pair[0].1, &pair[1].1) > 8)
                .count()
                >= 4
        );
    }
}

#[test]
fn clips_have_one_size() {
    let path = TempFile::new("clip-sizes.video");
    let mut pictures = vec![(98, 42, halves(98, 42, 90, 210)); 10];
    pictures.extend(vec![(40, 80, halves(40, 80, 90, 210)); 10]);
    record(&path, VP8, 100, 1, &pictures);
    let clip = TempFile::new("clip-sizes.webm");
    assert_eq!(Preview::open(&path).unwrap().clip(&clip, 4, 100 * MS, (97, 41)), 0);
    let result = decode(&clip, VP9);
    let sizes: Vec<_> = result
        .iter()
        .map(|(_, picture)| (picture.width, picture.height))
        .collect();
    assert_eq!(sizes, [(96, 40); 5]);
    let last = &result.last().unwrap().1; // 20x40, in the middle.
    let greys = [10, 41, 54, 85].map(|x| last.pixel(x, 20)[0]);
    for (grey, expected) in greys.iter().zip([0, 90, 210, 0]) {
        assert!(grey.abs_diff(expected) <= 12, "{greys:?}");
    }
}

/// VP8 can have packets without a picture. When they are the last ones, the picture before them stays.
#[test]
fn clips_can_end_without_a_picture() {
    let path = TempFile::new("clip-hidden.webm");
    record(&path, VP8, 1000, 1, &changing(6));
    let all = decode(&path, VP8);
    assert!(all.iter().all(|picture| picture.0), "each packet is a key frame");
    let mut data = fs::read(&path.0).unwrap();
    let keys: Vec<_> = (3..data.len() - 3)
        .filter(|at| data[*at..].starts_with(b"\x9D\x01\x2A"))
        .collect();
    assert_eq!(keys.len(), all.len());
    let (shown, hidden) = keys.split_at(keys.len() - 2);
    for at in hidden {
        data[at - 3] &= !0x10; // The bit that says that the frame is shown.
    }
    fs::write(&path.0, &data).unwrap();

    let preview = Preview::open(&path).unwrap();
    assert_eq!(preview.get(u64::MAX, KEY_FRAME, (0, 0)).err(), Some(ERROR_NO_VIDEO));
    let clip = TempFile::new("clip-hidden-out.webm");
    assert_eq!(preview.clip(&clip, 12, 100 * MS, (0, 0)), 0);
    let pictures = decode(&clip, VP9);
    assert_eq!(pictures.len(), 13);
    let expected = &all[shown.len() - 1].1;
    assert!(difference(&pictures[11].1, expected) <= 8);
    assert!(difference(&pictures[12].1, expected) <= 8);
}

#[test]
fn wrong_clips_give_errors() {
    let path = TempFile::new("clip-errors.webm");
    record(&path, VP8, 100, 1, &changing(5));
    let before = fs::read(&path.0).unwrap();
    let preview = Preview::open(&path).unwrap();
    let clip = TempFile::new("clip-errors-out.webm");
    fs::write(&clip.0, b"old").unwrap();
    for (count, duration) in [(0, 100 * MS), (1001, 100 * MS), (1, 0), (1, 19 * MS), (1, u64::MAX)] {
        assert_eq!(preview.clip(&clip, count, duration, (0, 0)), ERROR_ARGUMENT);
    }
    assert_eq!(fs::read(&clip.0).unwrap(), b"old");
    // The recording, with its path or with another one.
    assert_eq!(preview.clip(&path, 2, 100 * MS, (0, 0)), ERROR_OPEN);
    let link = TempFile::new("clip-errors-link.webm");
    fs::hard_link(&path.0, &link.0).unwrap();
    assert_eq!(preview.clip(&link, 2, 100 * MS, (0, 0)), ERROR_OPEN);
    assert!(fs::read(&path.0).unwrap() == before);
    let nowhere = TempFile(env::temp_dir().join("xmf-ffi-no-such-folder").join("clip.webm"));
    assert_eq!(preview.clip(&nowhere, 2, 100 * MS, (0, 0)), ERROR_WRITE);
    unsafe {
        let text = clip.text();
        assert_eq!(
            XmfPreview_SaveClip(ptr::null_mut(), text.as_ptr(), 2, 100 * MS, 0, 0),
            ERROR_ARGUMENT
        );
        assert_eq!(
            XmfPreview_SaveClip(preview.0, ptr::null(), 2, 100 * MS, 0, 0),
            ERROR_ARGUMENT
        );
    }
    assert_eq!(preview.clip(&clip, 2, 100 * MS, (0, 0)), 0);
}

/// Changes files in many ways. The preview must give errors or wrong pictures, and nothing else.
#[test]
#[cfg_attr(not(all(feature = "av1", feature = "h264")), ignore = "needs AV1 and H.264")]
fn damaged_files_are_harmless() {
    let count: u32 = env::var("XMF_FUZZ_COUNT").map_or(200, |count| count.parse().unwrap());
    let mut random = numbers(env::var("XMF_FUZZ_SEED").map_or(1, |seed| seed.parse().unwrap()));
    let copy = TempFile::new("damaged-copy");
    let clip = TempFile::new("damaged-clip.webm");
    let files = [VP8, VP9, AV1, H264].map(|codec| {
        let path = TempFile::for_codec("damaged", codec);
        let mut pictures = changing(16);
        pictures.extend((0..8).map(|_| (48, 32, halves(48, 32, 0, 0))));
        record(&path, codec, 100, 1, &pictures);
        fs::read(&path.0).unwrap()
    });
    let mut results = [0; 3];
    for round in 0..count {
        let mut data = files[round as usize % files.len()].clone();
        for _ in 0..=random(4) {
            let at = random(data.len());
            data[at] = match random(3) {
                0 => 0,
                1 => 255,
                _ => random(256).to_le_bytes()[0],
            };
        }
        if random(8) == 0 {
            data.truncate(random(data.len()));
        }
        fs::write(&copy.0, &data).unwrap();
        let mut check = |result: Result<Picture, c_int>| match result {
            Ok(_) => results[2] += 1,
            Err(error) => {
                assert!(error != ERROR_INTERNAL && error != ERROR_DECODE_INTERNAL, "{round}");
                results[1] += 1;
            }
        };
        match Preview::open(&copy) {
            Ok(preview) => {
                check(preview.first((30, 0)));
                for _ in 0..4 {
                    check(preview.get(random(2600) as u64 * MS, u32::from(random(3) > 0), (30, 30)));
                }
                check(preview.first((0, 0)));
                if random(4) == 0 {
                    let error = preview.clip(&clip, 5, 100 * MS, (30, 30));
                    assert!(error != ERROR_INTERNAL && error != ERROR_DECODE_INTERNAL, "{round}");
                    assert_eq!(clip.0.exists(), error == 0, "{round}");
                    let _ = fs::remove_file(&clip.0);
                }
            }
            Err(error) => {
                assert_ne!(error, ERROR_INTERNAL, "{round}");
                results[0] += 1;
            }
        }
    }
    assert!(results.iter().all(|count| *count > 0), "{results:?}");
}
