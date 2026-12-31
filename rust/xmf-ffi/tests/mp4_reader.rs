//! Reads MP4 files through the C interface, as applications do.

#![allow(unused_crate_dependencies)]
#![allow(clippy::unwrap_used)]
#![allow(clippy::undocumented_unsafe_blocks)] // The pointers all come from live variables of the same test.
#![allow(clippy::multiple_unsafe_ops_per_block)]

use core::ffi::{c_int, CStr};
use core::mem::{self, size_of_val};
use core::{ptr, slice};
use std::ffi::CString;
use std::path::PathBuf;
use std::{env, fs, process};

use xmf_ffi::*;

const MS: u64 = 1_000_000;

const ERROR_OPEN: c_int = -1001;
const ERROR_INVALID_FILE: c_int = -1002;
const ERROR_INCOMPLETE_FILE: c_int = -1004;
const ERROR_ARGUMENT: c_int = -1006;
const ERROR_INTERNAL: c_int = -1007;

struct TempFile(PathBuf);

impl TempFile {
    fn new(name: &str) -> Self {
        Self(env::temp_dir().join(format!("xmf-ffi-mp4-{}-{name}", process::id())))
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

/// Frame, without its data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Entry {
    time: u64,
    is_keyframe: bool,
}

struct Reader(*mut XmfMp4Reader);

impl Reader {
    fn open(path: &TempFile) -> Result<Self, c_int> {
        let mut error = 1;
        let reader = unsafe { XmfMp4Reader_Open(path.text().as_ptr(), &mut error) };
        assert_eq!(reader.is_null(), error != 0);
        if reader.is_null() {
            Err(error)
        } else {
            Ok(Self(reader))
        }
    }

    fn info(&self) -> XmfWebMTrackInfo {
        let mut info: XmfWebMTrackInfo = unsafe { mem::zeroed() };
        info.struct_size = u32::try_from(size_of_val(&info)).unwrap();
        assert_eq!(unsafe { XmfMp4Reader_GetTrack(self.0, 1, &mut info) }, 0);
        info
    }

    /// Returns the next frame, whose data is valid until the next call.
    fn next(&self) -> Result<Option<(Entry, &[u8])>, c_int> {
        let mut frame: XmfWebMFrame = unsafe { mem::zeroed() };
        frame.struct_size = u32::try_from(size_of_val(&frame)).unwrap();
        match unsafe { XmfMp4Reader_NextFrame(self.0, &mut frame) } {
            0 => Ok(None),
            1 => {
                assert_eq!((frame.track, frame.duration, frame.discard_padding), (1, 0, 0));
                let entry = Entry {
                    time: frame.time,
                    is_keyframe: frame.flags == 1,
                };
                Ok(Some((entry, unsafe { slice::from_raw_parts(frame.data, frame.size) })))
            }
            error => Err(error),
        }
    }

    fn seek(&self, time: u64) -> Option<u64> {
        let mut key_time = 7;
        let found = unsafe { XmfMp4Reader_Seek(self.0, time, &mut key_time) };
        assert!(matches!(found, 0 | 1));
        (found == 1).then_some(key_time)
    }

    /// Decodes the frames that follow, and returns the size and the pixels of each picture.
    fn decode(&self) -> Vec<(Entry, u32, u32, Vec<u8>)> {
        let mut pictures = Vec::new();
        unsafe {
            // The codecs have the same values, and no private data is needed.
            let decoder = XmfVideoDecoder_New(self.info().codec, 1);
            while let Some((entry, data)) = self.next().unwrap() {
                assert_eq!(
                    XmfVideoDecoder_Decode(decoder, data.as_ptr(), data.len(), entry.time),
                    0
                );
                let mut frame: XmfVideoFrame = mem::zeroed();
                frame.struct_size = u32::try_from(size_of_val(&frame)).unwrap();
                assert_eq!(XmfVideoDecoder_NextFrame(decoder, &mut frame), 1);
                assert_eq!(frame.time, entry.time);
                let (width, height) = (frame.width, frame.height);
                let mut pixels = vec![0; (width * height * 4) as usize];
                let result = XmfVideoDecoder_ToBgra(decoder, pixels.as_mut_ptr(), width, height, width * 4);
                assert_eq!(result, 0);
                pictures.push((entry, width, height, pixels));
            }
            XmfVideoDecoder_Free(decoder);
        }
        pictures
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        unsafe { XmfMp4Reader_Close(self.0) };
    }
}

fn level(index: u8) -> u8 {
    20 + index * 12
}

/// Records grey pictures every 100 ms, with a key frame at most every second.
fn record(path: &TempFile, sizes: &[(u32, u32)], pictures: u8) {
    unsafe {
        let recorder = XmfRecorder_New();
        assert!(XmfRecorder_SetCodec(recorder, 3));
        XmfRecorder_SetKeyFrameInterval(recorder, 1);
        assert!(XmfRecorder_SetResizeMode(recorder, 1)); // Each picture keeps its size.
        XmfRecorder_SetFrameSize(recorder, sizes[0].0, sizes[0].1);
        XmfRecorder_SetFileName(recorder, path.text().as_ptr());
        XmfRecorder_SetCurrentTime(recorder, 1000);
        assert!(XmfRecorder_Init(recorder));
        for index in 0..pictures {
            let (width, height) = sizes[usize::from(index) * sizes.len() / usize::from(pictures)];
            XmfRecorder_SetFrameSize(recorder, width, height);
            XmfRecorder_SetCurrentTime(recorder, 1000 + u64::from(index) * 100);
            let pixels = vec![level(index % 16); (width * height * 4) as usize];
            XmfRecorder_UpdateFrame(recorder, pixels.as_ptr(), 0, 0, width, height, width * 4);
        }
        XmfRecorder_SetCurrentTime(recorder, 1000 + u64::from(pictures) * 100);
        XmfRecorder_Uninit(recorder);
        XmfRecorder_Free(recorder);
    }
}

#[test]
fn recordings_are_read_and_decoded() {
    let path = TempFile::new("é.mp4");
    record(&path, &[(64, 48)], 35);
    let reader = Reader::open(&path).unwrap();
    assert_eq!(unsafe { XmfMp4Reader_GetTrackCount(reader.0) }, 1);
    let info = reader.info();
    assert_eq!((info.kind, info.codec, info.encoding), (1, 10, 0));
    assert_eq!((info.width, info.height), (64, 48));
    let colors = (
        info.color_primaries,
        info.color_transfer,
        info.color_matrix,
        info.color_range,
    );
    assert_eq!(colors, (1, 13, 1, 2));
    assert!(info.codec_private.is_null() && info.codec_private_size == 0 && info.name.is_null());
    assert_eq!(unsafe { CStr::from_ptr(info.codec_id) }, c"avc1");

    let all = reader.decode();
    assert_eq!(all.len(), 35);
    for (index, (entry, width, height, pixels)) in (0u8..).zip(&all) {
        let time = u64::from(index) * 100 * MS;
        assert!(entry.time.abs_diff(time) <= 100 * MS, "{index} {entry:?}");
        assert_eq!((*width, *height), (64, 48));
        assert!(pixels[0].abs_diff(level(index % 16)) <= 4, "{index} {}", pixels[0]);
    }
    let end = unsafe { XmfMp4Reader_GetDuration(reader.0) };
    assert!((3400 * MS..=3600 * MS).contains(&end), "{end}");
    assert_eq!(reader.next(), Ok(None));

    // From any time, the pictures are the same as from the start.
    let keys: Vec<_> = all
        .iter()
        .map(|picture| picture.0)
        .filter(|entry| entry.is_keyframe)
        .collect();
    assert!(keys.len() >= 3, "{keys:?}");
    for time in (0..40).map(|index| index * 90 * MS).chain([u64::MAX]) {
        let expected = keys
            .iter()
            .rev()
            .find(|entry| entry.time <= time)
            .unwrap_or(&keys[0])
            .time;
        assert_eq!(reader.seek(time), Some(expected), "{time}");
        let first = all.iter().position(|picture| picture.0.time == expected).unwrap();
        assert!(reader.decode() == all[first..], "{time}");
    }
}

#[test]
fn sizes_can_change() {
    let path = TempFile::new("sizes.mp4");
    let sizes = [(64, 48), (96, 32), (32, 80)];
    record(&path, &sizes, 12);
    let reader = Reader::open(&path).unwrap();
    let all = reader.decode();
    let seen: Vec<_> = all.iter().map(|picture| (picture.1, picture.2)).collect();
    assert_eq!(seen, sizes.map(|size| [size; 4]).concat());
    let info = reader.info();
    assert_eq!((info.width, info.height), sizes[0]);
    let last = all.iter().rposition(|picture| picture.0.is_keyframe).unwrap();
    assert_eq!(reader.seek(u64::MAX), Some(all[last].0.time));
    assert!(reader.decode() == all[last..]);
}

#[test]
fn recordings_can_be_cut_short() {
    let path = TempFile::new("cut.mp4");
    record(&path, &[(64, 48)], 35);
    let whole = Reader::open(&path).unwrap().decode();
    let data = fs::read(&path.0).unwrap();
    let mut counts = Vec::new();
    for tenths in 0..10 {
        fs::write(&path.0, &data[..data.len() * tenths / 10]).unwrap();
        match Reader::open(&path) {
            Ok(reader) => {
                let pictures = reader.decode();
                assert!(pictures == whole[..pictures.len()], "{tenths}");
                counts.push(pictures.len());
            }
            Err(error) => assert!(matches!(error, ERROR_INCOMPLETE_FILE | ERROR_INVALID_FILE), "{error}"),
        }
    }
    assert!(
        counts.is_sorted() && counts.last().is_some_and(|count| *count > 0),
        "{counts:?}"
    );
}

#[test]
fn wrong_calls_give_errors() {
    let path = TempFile::new("errors.mp4");
    assert_eq!(Reader::open(&path).err(), Some(ERROR_OPEN));
    fs::write(&path.0, []).unwrap();
    assert!(matches!(
        Reader::open(&path).err(),
        Some(ERROR_INCOMPLETE_FILE | ERROR_INVALID_FILE)
    ));
    // The start of a WebM file.
    fs::write(&path.0, [b"\x1A\x45\xDF\xA3".as_slice(), &[0x55; 500]].concat()).unwrap();
    assert!(matches!(
        Reader::open(&path).err(),
        Some(ERROR_INCOMPLETE_FILE | ERROR_INVALID_FILE)
    ));

    record(&path, &[(32, 32)], 2);
    let reader = Reader::open(&path).unwrap();
    let mut info = reader.info();
    let mut frame: XmfWebMFrame = unsafe { mem::zeroed() };
    let none = ptr::null_mut();
    unsafe {
        let mut error = 0;
        assert!(XmfMp4Reader_Open(ptr::null(), &mut error).is_null());
        assert_eq!(error, ERROR_ARGUMENT);
        assert!(XmfMp4Reader_Open(ptr::null(), ptr::null_mut()).is_null());

        for track in [0, 2, u32::MAX] {
            assert_eq!(XmfMp4Reader_GetTrack(reader.0, track, &mut info), ERROR_ARGUMENT);
        }
        assert_eq!(XmfMp4Reader_GetTrack(none, 1, &mut info), ERROR_ARGUMENT);
        assert_eq!(XmfMp4Reader_GetTrack(reader.0, 1, ptr::null_mut()), ERROR_ARGUMENT);
        info.struct_size -= 1;
        assert_eq!(XmfMp4Reader_GetTrack(reader.0, 1, &mut info), ERROR_ARGUMENT);
        assert_eq!(XmfMp4Reader_NextFrame(reader.0, &mut frame), ERROR_ARGUMENT); // Its size is 0.
        frame.struct_size = u32::try_from(size_of_val(&frame)).unwrap();
        assert_eq!(XmfMp4Reader_NextFrame(none, &mut frame), ERROR_ARGUMENT);
        assert_eq!(XmfMp4Reader_NextFrame(reader.0, ptr::null_mut()), ERROR_ARGUMENT);
        assert_eq!(XmfMp4Reader_Seek(none, 0, ptr::null_mut()), ERROR_ARGUMENT);
        assert_eq!(XmfMp4Reader_Seek(reader.0, 0, ptr::null_mut()), 1);
        assert_eq!(
            (XmfMp4Reader_GetTrackCount(none), XmfMp4Reader_GetDuration(none)),
            (0, 0)
        );
        XmfMp4Reader_Close(none);
    }
    assert_eq!(reader.decode().len(), 2);
}

/// Changes files in many ways. The reader must give errors or wrong frames, and nothing else.
#[test]
fn damaged_files_are_harmless() {
    let count: u32 = env::var("XMF_FUZZ_COUNT").map_or(300, |count| count.parse().unwrap());
    let mut state = env::var("XMF_FUZZ_SEED").map_or(1u64, |seed| seed.parse().unwrap());
    let mut random = move |end: usize| {
        state = state
            .wrapping_mul(0x5851_F42D_4C95_7F2D)
            .wrapping_add(0x1405_7B7E_F767_814F);
        usize::try_from(state >> 33).unwrap() % end
    };
    let path = TempFile::new("damaged.mp4");
    let copy = TempFile::new("damaged-copy.mp4");
    record(&path, &[(32, 32), (48, 32)], 25);
    let finished = fs::read(&path.0).unwrap();
    // A plain file has its index at the start.
    assert_eq!(unsafe { XmfMp4_Remux(path.text().as_ptr(), copy.text().as_ptr()) }, 0);
    let plain = fs::read(&copy.0).unwrap();
    let mut results = [0; 2];
    for round in 0..count {
        let mut data = if round % 2 == 0 {
            finished.clone()
        } else {
            plain.clone()
        };
        // Most changes are near a box, where they matter more.
        let boxes: Vec<_> = data
            .windows(4)
            .enumerate()
            .filter(|(_, name)| name.iter().all(u8::is_ascii_alphanumeric))
            .map(|(at, _)| at)
            .collect();
        for _ in 0..=random(4) {
            let near = boxes[random(boxes.len())].saturating_sub(4) + random(40);
            let at = if random(4) == 0 {
                random(data.len())
            } else {
                near.min(data.len() - 1)
            };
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
        let reader = match Reader::open(&copy) {
            Ok(reader) => reader,
            Err(error) => {
                assert_ne!(error, ERROR_INTERNAL, "{round}");
                results[0] += 1;
                continue;
            }
        };
        results[1] += 1;
        let _ = reader.info();
        for time in [u64::MAX, random(3000) as u64 * MS, 0] {
            reader.seek(time);
            for _ in 0..40 {
                match reader.next() {
                    Ok(Some(_)) => {}
                    Ok(None) => break,
                    Err(error) => assert_ne!(error, ERROR_INTERNAL, "{round}"),
                }
            }
        }
    }
    assert!(results.iter().all(|count| *count > 0), "{results:?}");
}
